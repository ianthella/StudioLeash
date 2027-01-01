use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::middleware;
use axum::Router;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;
use tokio::sync::{watch, Semaphore};

use crate::auth::{require_bearer, BearerToken};
use crate::bridge::{Bridge, StudioHandle};
use crate::config::Config;

pub async fn bind(config: &Config) -> anyhow::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind((config.bind, config.port))
        .await
        .with_context(|| format!("could not bind {}:{}", config.bind, config.port))?;
    let addr = listener
        .local_addr()
        .context("could not read local bind address")?;
    Ok((listener, addr))
}

pub async fn serve(
    listener: TcpListener,
    upstream: StudioHandle,
    token: Arc<BearerToken>,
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
            // the bearer token checked in front of this service.
            .disable_allowed_hosts(),
    );
    let router = Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn_with_state(token, require_bearer));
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
