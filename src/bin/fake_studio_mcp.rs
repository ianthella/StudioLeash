//! Fake Studio MCP server for tests and manual trials without Roblox Studio.
//! Speaks MCP over stdio like the real Studio MCP server. Not shipped.

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt};
use serde_json::{json, Value};

struct FakeStudio;

fn tool(name: &'static str, description: &'static str, schema: Value) -> Tool {
    let object = schema.as_object().cloned().unwrap_or_default();
    Tool::new(name, description, Arc::new(object))
}

fn text_argument(request: &CallToolRequestParams, key: &str) -> Option<String> {
    request
        .arguments
        .as_ref()
        .and_then(|args| args.get(key))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

impl ServerHandler for FakeStudio {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("fake-studio-mcp", "0.1.0"))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult {
            tools: vec![
                tool(
                    "echo",
                    "Echo the text argument back",
                    json!({
                        "type": "object",
                        "properties": {"text": {"type": "string"}},
                        "required": ["text"]
                    }),
                ),
                tool(
                    "fail",
                    "Always return a tool-level error",
                    json!({"type": "object", "properties": {}}),
                ),
                tool(
                    "sleep",
                    "Sleep for the given milliseconds, then report it",
                    json!({
                        "type": "object",
                        "properties": {"ms": {"type": "integer"}},
                        "required": ["ms"]
                    }),
                ),
            ],
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        match request.name.as_ref() {
            "echo" => {
                let text = text_argument(&request, "text").unwrap_or_default();
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]).into())
            }
            "fail" => Ok(CallToolResult::error(vec![ContentBlock::text("fake failure")]).into()),
            "sleep" => {
                let ms = request
                    .arguments
                    .as_ref()
                    .and_then(|args| args.get("ms"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                Ok(
                    CallToolResult::success(vec![ContentBlock::text(format!("slept {ms}ms"))])
                        .into(),
                )
            }
            other => Err(McpError::invalid_params(
                format!("unknown tool: {other}"),
                None,
            )),
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let server = FakeStudio.serve(stdio()).await?;
    let _ = server.waiting().await;
    Ok(())
}
