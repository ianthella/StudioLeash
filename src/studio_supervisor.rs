//! Studio supervisor. Keeps the shared Studio handle up to date and
//! marks Studio down when it closes, including mid-session. Reconnect
//! is manual: the user turns on Enable Studio as MCP server, then
//! presses Reconnect Studio. The app and tunnel keep running while
//! Studio is down.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch, RwLock};

use crate::bridge::StudioHandle;
use crate::studio::{spawn, StudioCommand, ENABLE_HINT};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StudioPhase {
    Starting,
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioStatus {
    pub phase: StudioPhase,
    pub detail: String,
}

impl StudioStatus {
    pub fn starting() -> Self {
        Self {
            phase: StudioPhase::Starting,
            detail: "Studio starting.".to_owned(),
        }
    }

    pub fn down(detail: String) -> Self {
        Self {
            phase: StudioPhase::Down,
            detail,
        }
    }
}

pub type StudioStatusHandle = Arc<RwLock<StudioStatus>>;

pub fn new_status_handle() -> StudioStatusHandle {
    Arc::new(RwLock::new(StudioStatus::starting()))
}

pub async fn run_studio_supervisor(
    command: StudioCommand,
    handle: StudioHandle,
    status: StudioStatusHandle,
    log: mpsc::Sender<String>,
    mut retry_rx: mpsc::Receiver<()>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        {
            let mut current = status.write().await;
            *current = StudioStatus::starting();
        }
        let _ = log.send("Studio starting.".to_owned()).await;
        match spawn(command.clone(), log.clone()).await {
            Ok(client) => {
                let client = Arc::new(client);
                if let Some(info) = client.peer_info() {
                    // Studio supplies these strings; keep them out of
                    // the console and the saved log raw (RT-06).
                    let name = info
                        .server_info
                        .as_ref()
                        .map_or("unknown", |s| s.name.as_ref());
                    let protocol = info.protocol_version.as_str();
                    let _ = log
                        .send(format!(
                            "Studio connected ({}, {}).",
                            crate::markup::sanitize(name),
                            crate::markup::sanitize(protocol)
                        ))
                        .await;
                } else {
                    let _ = log.send("Studio connected.".to_owned()).await;
                }
                {
                    let mut guard = handle.write().await;
                    *guard = Some(client.clone());
                }
                {
                    let mut current = status.write().await;
                    current.phase = StudioPhase::Up;
                    current.detail = "Studio up.".to_owned();
                }
                // Poll for close. rmcp does not expose a cancelled future
                // on the client token, so is_closed is the signal. A
                // retry message while Studio is up is an explicit
                // Reconnect Studio press: close this connection at
                // once and respawn, which is also how the user
                // releases the one-call gate of a call Studio is still
                // running after a timeout (RT-04).
                let mut reconnect_now = false;
                loop {
                    if *shutdown.borrow() {
                        client.cancellation_token().cancel();
                        break;
                    }
                    if client.is_closed() {
                        break;
                    }
                    tokio::select! {
                        changed = shutdown.changed() => {
                            if changed.is_ok() && *shutdown.borrow() {
                                client.cancellation_token().cancel();
                                break;
                            }
                        }
                        received = retry_rx.recv() => {
                            if received.is_some() {
                                reconnect_now = true;
                                client.cancellation_token().cancel();
                                break;
                            }
                            break;
                        }
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    }
                }
                {
                    let mut guard = handle.write().await;
                    *guard = None;
                }
                if *shutdown.borrow() {
                    return;
                }
                let detail = format!("Studio closed. {ENABLE_HINT}");
                {
                    let mut current = status.write().await;
                    *current = StudioStatus::down(detail.clone());
                }
                let _ = log.send(detail).await;
                if reconnect_now {
                    continue;
                }
            }
            Err(err) => {
                let detail = crate::markup::sanitize(&format!("{err}"));
                {
                    let mut current = status.write().await;
                    *current = StudioStatus::down(detail.clone());
                }
                let _ = log.send(detail).await;
            }
        }
        // Wait for a manual retry or shutdown. No auto-retry: the user
        // must turn on the MCP server first.
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_ok() && *shutdown.borrow() {
                    return;
                }
            }
            received = retry_rx.recv() => {
                if received.is_none() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn down_detail_says_retry() {
        let status = StudioStatus::down(format!("Studio closed. {ENABLE_HINT}"));
        assert!(status.detail.contains("Reconnect Studio"));
        assert!(!status.detail.to_lowercase().contains("restart"));
    }
}
