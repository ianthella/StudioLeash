use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceError};
use tokio::sync::{RwLock, Semaphore};

use crate::studio::{UpstreamClient, ENABLE_HINT};

/// How long a Studio call may run before it times out. A hung call must
/// not hold the one-call gate forever.
pub const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(90);

/// Shared handle to the current Studio connection. None means Studio is
/// down. The supervisor swaps in a new connection on retry.
pub type StudioHandle = Arc<RwLock<Option<Arc<UpstreamClient>>>>;

pub fn new_studio_handle() -> StudioHandle {
    Arc::new(RwLock::new(None))
}

fn studio_down_message() -> String {
    format!("Studio is not connected. {ENABLE_HINT}")
}

fn timeout_message(tool_timeout: Duration) -> String {
    // Timing out only stops us waiting. Studio may still run the
    // call to completion, so never claim it did not happen: tell
    // the agent to check the result in Studio before retrying.
    format!(
        "Studio did not answer within {} seconds. The call may still be \
         running in Studio, so it may already take effect or may still \
         take effect. Check in Studio whether it happened before \
         retrying. If Studio closed, reopen it, turn on Enable Studio \
         as MCP server, then press Retry in StudioLeash.",
        tool_timeout.as_secs()
    )
}

/// The downstream MCP server. One instance serves one HTTP request.
/// It forwards tools/list and tools/call to the single upstream Studio
/// connection. Tool definitions are never hardcoded here.
pub struct Bridge {
    upstream: StudioHandle,
    call_gate: Arc<Semaphore>,
    tool_timeout: Duration,
}

impl Bridge {
    pub fn new(upstream: StudioHandle, call_gate: Arc<Semaphore>) -> Self {
        Self::with_timeout(upstream, call_gate, TOOL_CALL_TIMEOUT)
    }

    pub fn with_timeout(
        upstream: StudioHandle,
        call_gate: Arc<Semaphore>,
        tool_timeout: Duration,
    ) -> Self {
        Self {
            upstream,
            call_gate,
            tool_timeout,
        }
    }

    async fn current_upstream(&self) -> Option<Arc<UpstreamClient>> {
        let guard = self.upstream.read().await;
        guard.clone().filter(|client| !client.is_closed())
    }
}

fn map_service_error(err: ServiceError) -> McpError {
    match err {
        // Keep Studio protocol errors intact: code and message pass through.
        ServiceError::McpError(mcp_error) => mcp_error,
        other => McpError::internal_error(format!("Studio MCP call failed: {other}"), None),
    }
}

/// Tool names come from the downstream client in a call request. Keep log
/// lines single-line and terminal-safe until the phase 4 log view replaces
/// this helper.
fn log_safe(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(crate::NAME, crate::VERSION.to_owned()))
            .with_instructions("Tools come from Roblox Studio. Use tools/list, then tools/call.")
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let Some(upstream) = self.current_upstream().await else {
            return Err(McpError::internal_error(studio_down_message(), None));
        };
        match tokio::time::timeout(self.tool_timeout, upstream.list_tools(request)).await {
            Ok(result) => result.map_err(map_service_error),
            Err(_elapsed) => Err(McpError::internal_error(
                timeout_message(self.tool_timeout),
                None,
            )),
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let tool_name = log_safe(&request.name);
        let Ok(_permit) = self.call_gate.clone().try_acquire_owned() else {
            tracing::warn!(tool = %tool_name, "rejected overlapping tool call");
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "StudioLeash is busy with another tool call. \
                 This call was not sent to Studio.",
            )])
            .into());
        };
        let Some(upstream) = self.current_upstream().await else {
            tracing::warn!(tool = %tool_name, "tool call while Studio is down");
            return Ok(
                CallToolResult::error(vec![ContentBlock::text(studio_down_message())]).into(),
            );
        };
        tracing::info!(tool = %tool_name, "tool call");
        // The permit is held across the timeout. On timeout the future is
        // dropped and the permit drops with it, so the gate is freed and
        // the next call can proceed.
        match tokio::time::timeout(self.tool_timeout, upstream.call_tool_once(request)).await {
            Ok(result) => result.map_err(|err| {
                tracing::warn!(tool = %tool_name, "tool call failed: {err}");
                map_service_error(err)
            }),
            Err(_elapsed) => {
                tracing::warn!(tool = %tool_name, "tool call timed out");
                Ok(
                    CallToolResult::error(vec![ContentBlock::text(timeout_message(
                        self.tool_timeout,
                    ))])
                    .into(),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_safe_replaces_control_characters() {
        assert_eq!(log_safe("echo\nrm -rf"), "echo?rm -rf");
        assert_eq!(log_safe("plain_name"), "plain_name");
    }

    #[test]
    fn timeout_is_90_seconds() {
        assert_eq!(TOOL_CALL_TIMEOUT, Duration::from_secs(90));
    }

    #[test]
    fn down_and_timeout_messages_say_retry_not_restart() {
        let down = studio_down_message();
        let timeout = timeout_message(TOOL_CALL_TIMEOUT);
        let short_timeout = timeout_message(Duration::from_secs(1));
        assert!(
            short_timeout.contains("within 1 seconds"),
            "{short_timeout}"
        );
        for message in [&down, &timeout] {
            assert!(message.contains("Enable Studio as MCP server"), "{message}");
            assert!(message.contains("Retry"), "{message}");
            assert!(!message.to_lowercase().contains("restart"), "{message}");
        }
        assert!(timeout.contains("90 seconds"), "{timeout}");
        // A timed-out call is not known to be unfinished. Studio may
        // still run it, so the message must say so and must tell the
        // agent to check before retrying, never that the call was
        // not completed.
        assert!(
            timeout.contains("may still be running in Studio"),
            "{timeout}"
        );
        assert!(timeout.contains("Check in Studio"), "{timeout}");
        assert!(timeout.contains("before retrying"), "{timeout}");
        assert!(!timeout.contains("was not completed"), "{timeout}");
        assert!(
            !short_timeout.contains("was not completed"),
            "{short_timeout}"
        );
    }
}
