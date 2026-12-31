use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use axum::middleware;
use axum::Router;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::auth::{require_bearer, BearerToken};
use crate::bridge::Bridge;
use crate::config::Config;
use crate::studio::UpstreamClient;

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
    upstream: Arc<UpstreamClient>,
    token: Arc<BearerToken>,
) -> anyhow::Result<()> {
    // One tool call at a time, across all HTTP requests. Created here so
    // every per-request Bridge shares the same gate.
    let call_gate = Arc::new(Semaphore::new(1));
    let factory_upstream = upstream.clone();
    let factory_gate = call_gate.clone();
    let service = StreamableHttpService::new(
        move || Ok(Bridge::new(factory_upstream.clone(), factory_gate.clone())),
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
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .context("HTTP server failed")?;
    Ok(())
}
