use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceError};
use tokio::sync::Semaphore;

use crate::studio::UpstreamClient;

/// The downstream MCP server. One instance serves one HTTP request.
/// It forwards tools/list and tools/call to the single upstream Studio
/// connection. Tool definitions are never hardcoded here.
pub struct Bridge {
    upstream: Arc<UpstreamClient>,
    call_gate: Arc<Semaphore>,
}

impl Bridge {
    pub fn new(upstream: Arc<UpstreamClient>, call_gate: Arc<Semaphore>) -> Self {
        Self {
            upstream,
            call_gate,
        }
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
        self.upstream
            .list_tools(request)
            .await
            .map_err(map_service_error)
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
        tracing::info!(tool = %tool_name, "tool call");
        self.upstream.call_tool_once(request).await.map_err(|err| {
            tracing::warn!(tool = %tool_name, "tool call failed: {err}");
            map_service_error(err)
        })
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
}
