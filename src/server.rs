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
use crate::bridge::{Bridge, StudioHandle};
use crate::config::Config;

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
    let (parts, body) = request.into_parts();
    let presented = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| bearer_token(Some(value)))
        .map(ToOwned::to_owned);
    let bytes = match axum::body::to_bytes(body, MAX_REGISTER_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                json!({"status": "invalid", "error": "request body is unreadable or too large"}),
            );
        }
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

    let wait_started = std::time::Instant::now();
    let (id, mut receiver) = match admission.begin_register(&name, presented.as_deref()) {
        BeginOutcome::Pending { id, receiver } => (id, receiver),
        BeginOutcome::BadJoinKey => {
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
    };

    let timeout = admission.register_timeout();
    match tokio::time::timeout(timeout, &mut receiver).await {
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

pub async fn serve(
    listener: TcpListener,
    upstream: StudioHandle,
    admission: Arc<Admission>,
    tool_timeout: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // One tool call at a time, across all HTTP requests. Created here so
    // every per-request Bridge shares the same gate.
    let call_gate = Arc::new(Semaphore::new(1));
    let factory_upstream = upstream.clone();
    let factory_gate = call_gate.clone();
    let service = StreamableHttpService::new(
        move || {
            Ok(Bridge::with_timeout(
                factory_upstream.clone(),
                factory_gate.clone(),
                tool_timeout,
            ))
        },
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
