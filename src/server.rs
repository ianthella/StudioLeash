use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, Response, StatusCode};
use axum::middleware;
use axum::routing::post;
use axum::Router;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{watch, Semaphore};

use crate::admission::{
    bearer_token, require_session, validate_agent_name, Admission, BeginOutcome, RegisterDecision,
};
use crate::approval::ApprovalHandle;
use crate::bridge::{Bridge, BridgeConfig, CallActivity, RulesHandle, StudioHandle};
use crate::config::Config;
use crate::log_view::CallRecord;
use crate::markup::sanitize as studioleash_sanitize;
use tokio::sync::mpsc;

/// A register body is a name only. Anything larger is not a register
/// request this server needs to read.
const MAX_REGISTER_BODY_BYTES: usize = 64 * 1024;

pub async fn bind(config: &Config) -> anyhow::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind((config.bind, config.port))
        .await
        .with_context(|| format!("could not bind {}:{}", config.bind, config.port))?;
    let addr = listener
        .local_addr()
        .context("could not read local bind address")?;
    Ok((listener, addr))
}

fn json_response(status: StatusCode, value: Value) -> Response<Body> {
    let mut response = Response::new(Body::from(value.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

fn accepted_response(name: &str, session_key: &str) -> Response<Body> {
    json_response(
        StatusCode::OK,
        json!({"status": "accepted", "name": name, "session_key": session_key}),
    )
}

fn denied_response(error: &str) -> Response<Body> {
    json_response(
        StatusCode::FORBIDDEN,
        json!({"status": "denied", "error": error}),
    )
}

fn timeout_denied_response(timeout: Duration) -> Response<Body> {
    denied_response(&format!(
        "Timed out after {} seconds waiting for accept or deny. Registration denied.",
        timeout.as_secs()
    ))
}

/// POST /register. The join key in the Authorization header only
/// registers: a valid request becomes the one pending registration
/// and waits for the user to accept or deny. The wait denies itself
/// after the configured timeout (60 seconds by default). Accept
/// answers with the new session key here, once, in this response.
async fn register(
    State(admission): State<Arc<Admission>>,
    request: Request<Body>,
) -> Response<Body> {
    // The registration deadline runs from the request start, body
    // included (RT-12): a body dripped in slowly cannot stretch the
    // wait past the timeout.
    let wait_started = std::time::Instant::now();
    let timeout = admission.register_timeout();
    let (parts, body) = request.into_parts();
    let presented = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| bearer_token(Some(value)))
        .map(ToOwned::to_owned);
    let remaining = timeout.saturating_sub(wait_started.elapsed());
    let bytes = match tokio::time::timeout(
        remaining,
        axum::body::to_bytes(body, MAX_REGISTER_BODY_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({"status": "invalid", "error": "request body is unreadable or too large"}),
            );
        }
        Err(_elapsed) => return timeout_denied_response(timeout),
    };
    let payload: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({"status": "invalid", "error": "request body must be JSON"}),
            );
        }
    };
    let Some(raw_name) = payload.get("name").and_then(Value::as_str) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"status": "invalid", "error": "name is required"}),
        );
    };
    let name = match validate_agent_name(raw_name) {
        Ok(name) => name,
        Err(error) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({"status": "invalid", "error": error}),
            );
        }
    };
    // A name that is the join key itself only puts the key on the
    // operator's screen (RT-12).
    if admission.name_is_join_key(&name) {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"status": "invalid", "error": "agent name must not be the join key"}),
        );
    }

    let (id, mut receiver) = match admission.begin_register_at(
        &name,
        presented.as_deref(),
        wait_started,
    ) {
        BeginOutcome::Pending { id, receiver } => {
            tracing::info!(agent = %studioleash_sanitize(&name), "registration waiting for a decision");
            (id, receiver)
        }
        BeginOutcome::BadJoinKey => {
            // Repeated wrong keys slow down (RT-12). The delay
            // is held here, before the same 401 goes out.
            let delay = admission.register_failure_delay();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            return json_response(
                StatusCode::UNAUTHORIZED,
                json!({"status": "unauthorized", "error": "Unauthorized"}),
            );
        }
        BeginOutcome::Closed => {
            return json_response(
                StatusCode::FORBIDDEN,
                json!({
                    "status": "closed",
                    "error": "Registration is closed. An agent is already admitted."
                }),
            );
        }
        BeginOutcome::AlreadyPending => {
            return json_response(
                StatusCode::CONFLICT,
                json!({
                    "status": "pending",
                    "error": "Another registration is already waiting for the user to accept or deny."
                }),
            );
        }
        BeginOutcome::Expired => return timeout_denied_response(timeout),
        BeginOutcome::Cooldown(remaining) => {
            return json_response(
                StatusCode::TOO_MANY_REQUESTS,
                json!({
                    "status": "cooldown",
                    "error": format!(
                        "Registration is paused after repeated denials. Try again in {} seconds.",
                        remaining.as_secs().max(1)
                    )
                }),
            );
        }
    };

    // Whatever of the deadline the body used up is not waited twice.
    let remaining = timeout.saturating_sub(wait_started.elapsed());
    match tokio::time::timeout(remaining, &mut receiver).await {
        Ok(Ok(RegisterDecision::Accepted(session_key))) => accepted_response(&name, &session_key),
        Ok(Ok(RegisterDecision::Denied)) => denied_response("Denied by the user."),
        Ok(Err(_closed)) => {
            // Closed without a decision: a kick cancels, but the
            // admission deadline expiring the pending entry (for
            // example from a UI poll) is a timeout denial.
            if wait_started.elapsed() >= timeout {
                timeout_denied_response(timeout)
            } else {
                denied_response("Registration was cancelled.")
            }
        }
        Err(_elapsed) => {
            if admission.expire_pending(id) {
                timeout_denied_response(timeout)
            } else {
                // A decision raced the timeout and won: decide()
                // sends while holding the admission lock, so the
                // outcome is already buffered for this receiver.
                match receiver.try_recv() {
                    Ok(RegisterDecision::Accepted(session_key)) => {
                        accepted_response(&name, &session_key)
                    }
                    Ok(RegisterDecision::Denied) => denied_response("Denied by the user."),
                    Err(_) => denied_response("Registration was cancelled."),
                }
            }
        }
    }
}

/// Everything the HTTP server needs besides the listener.
pub struct ServeOptions {
    pub upstream: StudioHandle,
    pub admission: Arc<Admission>,
    pub rules: RulesHandle,
    pub approvals: ApprovalHandle,
    /// Where tool call records go for the log detail view.
    pub records: Option<mpsc::UnboundedSender<CallRecord>>,
    pub tool_timeout: Duration,
    /// The Ask wait. Capped inside the bridge, so a long value here can
    /// never eat the request budget.
    pub ask_timeout: Duration,
    /// Running-call status shared with the Session tab, so a call
    /// still running after a timeout or a kick stays visible.
    pub activity: Arc<CallActivity>,
    /// Live Ask Timeout in seconds, shared with the bridge so a
    /// Settings change applies to the next call at once.
    pub ask_timeout_handle: Arc<std::sync::atomic::AtomicU64>,
}

pub async fn serve(
    listener: TcpListener,
    options: ServeOptions,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let ServeOptions {
        upstream,
        admission,
        rules,
        approvals,
        records,
        tool_timeout,
        ask_timeout,
        activity,
        ask_timeout_handle,
    } = options;
    // One tool call at a time, across all HTTP requests. Created here so
    // every per-request Bridge shares the same gate.
    let call_gate = Arc::new(Semaphore::new(1));
    let mut config = BridgeConfig::new(upstream, call_gate, rules, approvals)
        .with_timeouts(tool_timeout, ask_timeout)
        .with_admission(admission.clone())
        .with_activity(activity)
        .with_ask_timeout_handle(ask_timeout_handle);
    if let Some(records) = records {
        config = config.with_records(records);
    }
    let factory_config = config;
    let service = StreamableHttpService::new(
        move || Ok(Bridge::new(factory_config.clone())),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            // Stateless for legacy protocol versions too, not only 2026-07-28.
            .with_legacy_session_mode(false)
            // Plain JSON responses for simple tools, no SSE stream.
            .with_json_response(true)
            // A Cloudflare quick tunnel sends its own Host header, which
            // changes per tunnel. Host allowlisting would reject the
            // tunnel. The security boundary is the loopback bind plus
            // the session key checked in front of this service. The
            // join key reaches /register only, never /mcp.
            .disable_allowed_hosts(),
    );
    // /mcp sits behind the session key. Unauthenticated /mcp answers
    // keep the exact 401 fingerprint the tunnel probe checks.
    let mcp_router = Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn_with_state(
            admission.clone(),
            require_session,
        ))
        .with_state(admission.clone());
    let router = Router::new()
        .merge(mcp_router)
        .route("/register", post(register))
        .with_state(admission);
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                changed = shutdown.changed() => {
                    let _ = changed;
                }
            }
        })
        .await
        .context("HTTP server failed")?;
    Ok(())
}
