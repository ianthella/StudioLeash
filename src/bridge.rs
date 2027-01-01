//! The downstream MCP server: a passthrough to Studio MCP behind the
//! permission rules.
//!
//! Every tool call is Allowed, Asked about, or Denied by the per tool
//! rules. Tool definitions still come from Studio at runtime and are
//! never hardcoded here.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceError};
use tokio::sync::{mpsc, RwLock, Semaphore};

use crate::approval::{
    self, ApprovalHandle, ApprovalOutcome, ApprovalWaitGuard, AskOutcome, ASK_TIMEOUT_CAP,
};
use crate::log_view::{arguments_detail_lines, cap_result_lines, response_lines, CallRecord};
use crate::markup;
use crate::permissions::{Rule, RuleStore};
use crate::studio::{UpstreamClient, ENABLE_HINT};

/// How long a Studio call may run before it times out. A hung call must
/// not hold the one-call gate forever.
pub const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(90);

/// Shared handle to the current Studio connection. None means Studio is
/// down. The supervisor swaps in a new connection on retry.
pub type StudioHandle = Arc<RwLock<Option<Arc<UpstreamClient>>>>;

/// Shared handle to the permission rules. Held in a lock so the UI can
/// change rules while calls come in.
pub type RulesHandle = Arc<std::sync::Mutex<RuleStore>>;

pub fn new_studio_handle() -> StudioHandle {
    Arc::new(RwLock::new(None))
}

/// Everything one bridge needs, shared by every per request handler.
#[derive(Clone)]
pub struct BridgeConfig {
    pub upstream: StudioHandle,
    pub call_gate: Arc<Semaphore>,
    pub rules: RulesHandle,
    pub approvals: ApprovalHandle,
    /// Tool call timeout for calls that do not wait for approval.
    pub tool_timeout: Duration,
    /// The wait the user gets for an Ask rule call. Capped at
    /// `ASK_TIMEOUT_CAP` when the bridge is built, so a longer setting
    /// can never eat the shared request budget.
    pub ask_timeout: Duration,
    /// Where call records go for the log detail view. None in tests
    /// that do not care.
    pub records: Option<mpsc::UnboundedSender<CallRecord>>,
}

impl BridgeConfig {
    pub fn new(
        upstream: StudioHandle,
        call_gate: Arc<Semaphore>,
        rules: RulesHandle,
        approvals: ApprovalHandle,
    ) -> Self {
        Self {
            upstream,
            call_gate,
            rules,
            approvals,
            tool_timeout: TOOL_CALL_TIMEOUT,
            ask_timeout: ASK_TIMEOUT_CAP,
            records: None,
        }
    }

    pub fn with_timeouts(mut self, tool_timeout: Duration, ask_timeout: Duration) -> Self {
        self.tool_timeout = tool_timeout;
        self.ask_timeout = approval::planned_ask(ask_timeout);
        self
    }

    pub fn with_records(mut self, records: mpsc::UnboundedSender<CallRecord>) -> Self {
        self.records = Some(records);
        self
    }

    fn emit(&self, record: CallRecord) {
        if let Some(records) = &self.records {
            let _ = records.send(record);
        }
    }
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
/// connection.
pub struct Bridge {
    config: BridgeConfig,
}

impl Bridge {
    pub fn new(config: BridgeConfig) -> Self {
        Self { config }
    }

    async fn current_upstream(&self) -> Option<Arc<UpstreamClient>> {
        let guard = self.config.upstream.read().await;
        guard.clone().filter(|client| !client.is_closed())
    }

    /// The rule that applies to a tool right now. A broken rules file
    /// reads as Ask, never Allow.
    fn rule_for(&self, tool: &str) -> Rule {
        match self.config.rules.lock() {
            Ok(store) => store.effective(tool),
            // A poisoned lock means a panic elsewhere. Refuse to guess
            // in the agent's favour.
            Err(_) => Rule::Ask,
        }
    }

    /// Record the tools Studio sent so they appear on the Permissions
    /// tab. New tools arrive as Ask.
    fn register_tools(&self, tools: &[rmcp::model::Tool]) {
        let mut names: Vec<String> = tools
            .iter()
            .map(|tool| markup::sanitize(&tool.name))
            .collect();
        names.sort();
        names.dedup();
        if let Ok(mut store) = self.config.rules.lock() {
            for name in names {
                store.register_tool(&name);
            }
        }
    }

    /// Build the record for a call so the log and the detail view show
    /// the same arguments and result the agent saw. The stored result
    /// is capped here, at the one place a record is made, so a huge
    /// result cannot grow the record store. The agent still gets the
    /// full result: only the stored copy is cut, and the cut says so.
    fn record(
        &self,
        summary: String,
        request: &CallToolRequestParams,
        outcome: String,
        result: Vec<String>,
        is_error: bool,
        not_sent: bool,
    ) -> CallRecord {
        let arguments = request
            .arguments
            .as_ref()
            .map(arguments_detail_lines)
            .unwrap_or_default();
        CallRecord {
            summary: markup::sanitize(&summary),
            tool: markup::sanitize(&request.name),
            arguments,
            result: cap_result_lines(result),
            is_error,
            not_sent,
            outcome,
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

fn log_safe(value: &str) -> String {
    markup::sanitize(value)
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
        match tokio::time::timeout(self.config.tool_timeout, upstream.list_tools(request)).await {
            Ok(Ok(result)) => {
                self.register_tools(&result.tools);
                Ok(result)
            }
            Ok(Err(err)) => Err(map_service_error(err)),
            Err(_elapsed) => Err(McpError::internal_error(
                timeout_message(self.config.tool_timeout),
                None,
            )),
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let tool_name = log_safe(&request.name);
        let Ok(_permit) = self.config.call_gate.clone().try_acquire_owned() else {
            tracing::warn!(tool = %tool_name, "rejected overlapping tool call");
            let summary = format!("{tool_name} rejected: StudioLeash is busy");
            let reason = "StudioLeash is busy with another tool call. \
                          This call was not sent to Studio.";
            self.config.emit(self.record(
                summary,
                &request,
                "rejected, busy".to_owned(),
                vec![reason.to_owned()],
                true,
                true,
            ));
            return Ok(CallToolResult::error(vec![ContentBlock::text(reason)]).into());
        };

        match self.rule_for(&request.name) {
            Rule::Deny => {
                tracing::info!(tool = %tool_name, "tool call denied by rule");
                let reason = "The rule for this tool is Deny. The call was not sent to Studio.";
                self.config.emit(self.record(
                    format!("{tool_name} denied by rule"),
                    &request,
                    "denied by rule".to_owned(),
                    vec![reason.to_owned()],
                    true,
                    true,
                ));
                return Ok(approval::denied_result(
                    &request.name,
                    "the rule for this tool is Deny.",
                ));
            }
            Rule::Allow => {}
            Rule::Ask => {
                return self.ask_then_call(request, context).await;
            }
        }

        let Some(upstream) = self.current_upstream().await else {
            tracing::warn!(tool = %tool_name, "tool call while Studio is down");
            let message = studio_down_message();
            self.config.emit(self.record(
                format!("{tool_name} not sent: Studio is down"),
                &request,
                "not sent, Studio is down".to_owned(),
                vec![message.clone()],
                true,
                true,
            ));
            return Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into());
        };
        tracing::info!(tool = %tool_name, "tool call");
        // The permit is held across the timeout. On timeout the future is
        // dropped and the permit drops with it, so the gate is freed and
        // the next call can proceed.
        match tokio::time::timeout(
            self.config.tool_timeout,
            upstream.call_tool_once(request.clone()),
        )
        .await
        {
            Ok(Ok(response)) => {
                let (lines, is_error) = response_lines(&response);
                self.config.emit(self.record(
                    format!("{tool_name} allowed"),
                    &request,
                    "allowed by rule, agent to Studio, ok".to_owned(),
                    lines,
                    is_error,
                    false,
                ));
                Ok(response)
            }
            Ok(Err(err)) => {
                tracing::warn!(tool = %tool_name, "tool call failed: {err}");
                let mapped = map_service_error(err);
                self.config.emit(self.record(
                    format!("{tool_name} failed"),
                    &request,
                    "allowed by rule, Studio returned an error".to_owned(),
                    vec![format!("{mapped}")],
                    true,
                    false,
                ));
                Err(mapped)
            }
            Err(_elapsed) => {
                tracing::warn!(tool = %tool_name, "tool call timed out");
                let message = timeout_message(self.config.tool_timeout);
                self.config.emit(self.record(
                    format!("{tool_name} timed out"),
                    &request,
                    "allowed by rule, Studio did not answer in time".to_owned(),
                    vec![message.clone()],
                    true,
                    false,
                ));
                Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into())
            }
        }
    }
}

impl Bridge {
    /// Hold an Ask rule call until the user decides. The request that
    /// was shown is the request that runs: the popup gets a copy of the
    /// text, and the original request stays here untouched.
    ///
    /// The approval wait and the Studio call share one deadline under
    /// the tunnel limit, so an approved call still has time to finish
    /// before the tunnel cuts the connection.
    async fn ask_then_call(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let tool_name = log_safe(&request.name);
        let started = Instant::now();
        // One deadline for the whole request: the approval wait and the
        // Studio call together stay inside the tunnel request budget.
        let deadline = approval::request_deadline(started);
        let ask_timeout = self.config.ask_timeout;
        // The wait itself ends at the ask timeout, which is capped low
        // enough to leave the call time to run.
        let ask_deadline = started
            .checked_add(ask_timeout)
            .map(|at| at.min(deadline))
            .unwrap_or(deadline);
        let described = approval::describe_request(&request, ask_timeout);
        let AskOutcome::Pending { id, mut receiver } =
            self.config.approvals.begin(described, ask_timeout)
        else {
            tracing::warn!(tool = %tool_name, "rejected second approval request");
            let reason = "StudioLeash is already waiting for an approval. \
                          This call was not sent to Studio.";
            self.config.emit(self.record(
                format!("{tool_name} rejected: an approval is already waiting"),
                &request,
                "rejected, approval already waiting".to_owned(),
                vec![reason.to_owned()],
                true,
                true,
            ));
            return Ok(CallToolResult::error(vec![ContentBlock::text(reason)]).into());
        };
        // If this request is dropped, the wait ends at once: the guard
        // cancels the approval, so nothing runs later for an agent that
        // is already gone and the slot is free for the next call.
        let _wait_guard = ApprovalWaitGuard::new(self.config.approvals.clone(), id);
        tracing::info!(tool = %tool_name, "tool call waiting for approval");

        // A cancelled call ends the wait at once, so nothing runs later
        // for an agent that is already gone.
        let outcome = tokio::select! {
            biased;
            _ = context.ct.cancelled() => {
                self.config.approvals.cancel_if(id);
                ApprovalOutcome::Cancelled
            }
            received = &mut receiver => match received {
                Ok(outcome) => outcome,
                // The sender was dropped without a decision.
                Err(_) => ApprovalOutcome::Cancelled,
            },
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(ask_deadline)) => {
                // Whoever takes the pending entry first wins. Losing the
                // race means a decision or a cancel already landed, and
                // the buffered outcome says which.
                if self.config.approvals.expire(id) {
                    ApprovalOutcome::TimedOut
                } else {
                    match receiver.try_recv() {
                        Ok(outcome) => outcome,
                        Err(_) => ApprovalOutcome::Cancelled,
                    }
                }
            }
        };

        match outcome {
            ApprovalOutcome::Allowed => {}
            ApprovalOutcome::Denied => {
                tracing::info!(tool = %tool_name, "tool call denied by user");
                let reason = "The user denied this call. It was not sent to Studio.";
                self.config.emit(self.record(
                    format!("{tool_name} denied by the user"),
                    &request,
                    "denied by the user".to_owned(),
                    vec![reason.to_owned()],
                    true,
                    true,
                ));
                return Ok(approval::denied_result(
                    &request.name,
                    "the user denied this call.",
                ));
            }
            ApprovalOutcome::TimedOut => {
                tracing::info!(tool = %tool_name, "approval timed out");
                let message = format!(
                    "StudioLeash timed out waiting for approval after {} seconds. \
                     The call was not sent to Studio and will not run later.",
                    ask_timeout.as_secs()
                );
                self.config.emit(self.record(
                    format!("{tool_name} approval timed out"),
                    &request,
                    "approval timed out, not sent".to_owned(),
                    vec![message.clone()],
                    true,
                    true,
                ));
                return Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into());
            }
            ApprovalOutcome::Cancelled => {
                tracing::info!(tool = %tool_name, "approval cancelled");
                let message = "StudioLeash cancelled this call before it was approved. \
                               The call was not sent to Studio and will not run later.";
                self.config.emit(self.record(
                    format!("{tool_name} approval cancelled"),
                    &request,
                    "approval cancelled, not sent".to_owned(),
                    vec![message.to_owned()],
                    true,
                    true,
                ));
                return Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into());
            }
        }

        let Some(upstream) = self.current_upstream().await else {
            tracing::warn!(tool = %tool_name, "approved call while Studio is down");
            let message = studio_down_message();
            self.config.emit(self.record(
                format!("{tool_name} approved, not sent: Studio is down"),
                &request,
                "approved, not sent, Studio is down".to_owned(),
                vec![message.clone()],
                true,
                true,
            ));
            return Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into());
        };
        let window = approval::call_window(deadline, Instant::now(), self.config.tool_timeout);
        if window.is_zero() {
            tracing::warn!(tool = %tool_name, "no budget left after approval");
            let error = approval::budget_spent_error();
            self.config.emit(self.record(
                format!("{tool_name} approved, no time left"),
                &request,
                "approved, no time left in the request budget".to_owned(),
                vec![format!("{error}")],
                true,
                true,
            ));
            return Err(error);
        }
        tracing::info!(tool = %tool_name, "approved tool call");
        match tokio::time::timeout(window, upstream.call_tool_once(request.clone())).await {
            Ok(Ok(response)) => {
                let (lines, is_error) = response_lines(&response);
                self.config.emit(self.record(
                    format!("{tool_name} approved"),
                    &request,
                    "approved by the user, agent to Studio, ok".to_owned(),
                    lines,
                    is_error,
                    false,
                ));
                Ok(response)
            }
            Ok(Err(err)) => {
                tracing::warn!(tool = %tool_name, "approved tool call failed: {err}");
                let mapped = map_service_error(err);
                self.config.emit(self.record(
                    format!("{tool_name} approved, failed"),
                    &request,
                    "approved by the user, Studio returned an error".to_owned(),
                    vec![format!("{mapped}")],
                    true,
                    false,
                ));
                Err(mapped)
            }
            Err(_elapsed) => {
                tracing::warn!(tool = %tool_name, "approved tool call timed out");
                let error = approval::budget_spent_error();
                self.config.emit(
                    self.record(
                        format!("{tool_name} approved, ran out of time"),
                        &request,
                        "approved by the user, Studio did not answer before the budget ran out"
                            .to_owned(),
                        vec![format!("{error}")],
                        true,
                        false,
                    ),
                );
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval::ApprovalQueue;
    use crate::permissions::RuleStore;

    fn rules_with(tool: &str, rule: Rule) -> RulesHandle {
        let path = std::env::temp_dir().join(format!(
            "studioleash-bridge-rules-{}-{tool}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut store = RuleStore::load(path);
        let _ = store.set_rule(tool, rule);
        Arc::new(std::sync::Mutex::new(store))
    }

    /// A store backed by a fresh path, for tests that must not collide
    /// with another test's file.
    fn isolated_rules(tag: &str) -> (RulesHandle, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "studioleash-bridge-{tag}-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let store = RuleStore::load(path.clone());
        (Arc::new(std::sync::Mutex::new(store)), path)
    }

    fn bridge(rules: RulesHandle) -> Bridge {
        Bridge::new(BridgeConfig::new(
            new_studio_handle(),
            Arc::new(Semaphore::new(1)),
            rules,
            Arc::new(ApprovalQueue::new()),
        ))
    }

    #[test]
    fn log_safe_replaces_control_characters() {
        assert_eq!(log_safe("echo\nrm -rf"), "echo?rm -rf");
        assert_eq!(log_safe("plain_name"), "plain_name");
        assert_eq!(log_safe("echo\u{202e}"), "echo?");
    }

    #[test]
    fn timeout_is_90_seconds() {
        assert_eq!(TOOL_CALL_TIMEOUT, Duration::from_secs(90));
    }

    #[test]
    fn rules_decide_which_calls_are_allowed_denied_or_asked() {
        let allow_bridge = bridge(rules_with("echo", Rule::Allow));
        assert_eq!(allow_bridge.rule_for("echo"), Rule::Allow);
        // A tool the rules have never seen asks.
        assert_eq!(allow_bridge.rule_for("execute_luau"), Rule::Ask);

        let deny_bridge = bridge(rules_with("execute_luau", Rule::Deny));
        assert_eq!(deny_bridge.rule_for("execute_luau"), Rule::Deny);
    }

    #[test]
    fn stored_results_are_capped_but_an_approval_text_is_not() {
        // A huge result does not grow the record store: the stored copy
        // is cut with a note, at the one place a record is made.
        let request = CallToolRequestParams::new("echo");
        let huge: Vec<String> = (0..6000)
            .map(|i| format!("{i} {}", "x".repeat(120)))
            .collect();
        let bridge = bridge(rules_with("echo", Rule::Allow));
        let record = bridge.record(
            "echo".to_owned(),
            &request,
            "agent to Studio, ok".to_owned(),
            huge.clone(),
            false,
            false,
        );
        let stored: usize = record.result.iter().map(|line| line.chars().count()).sum();
        assert!(record.result.len() < huge.len(), "{}", record.result.len());
        assert!(stored <= crate::log_view::MAX_RESULT_CHARS, "{stored}");
        assert!(record
            .result
            .last()
            .expect("last")
            .contains("result too long to show here"));

        // What an approval shows is the whole request, never a capped
        // copy: a long script is described line for line.
        let script: String = (0..4000)
            .map(|i| format!("local v{i} = {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut params = CallToolRequestParams::new("execute_luau");
        params.arguments = Some(
            serde_json::json!({"code": script})
                .as_object()
                .cloned()
                .expect("object"),
        );
        let described = approval::describe_request(&params, Duration::from_secs(60));
        assert_eq!(
            described.arguments.len(),
            4003,
            "{}",
            described.arguments.len()
        );
        assert_eq!(described.arguments[2].trim(), "local v0 = 0");
        assert_eq!(described.arguments[4001].trim(), "local v3999 = 3999");
        assert!(
            described.luau_lines.contains(&2),
            "{:?}",
            described.luau_lines
        );
        let joined = described.arguments.join("\n");
        assert!(!joined.contains("result too long"), "{joined}");
        assert!(!joined.contains("truncated"), "{joined}");
    }

    #[test]
    fn a_broken_rules_file_asks_and_never_allows() {
        // A file that grants Allow but does not parse must not grant it.
        let path = std::env::temp_dir().join(format!(
            "studioleash-bridge-corrupt-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "{\"rules\": {\"echo\": \"allow\"}, trailing garbage")
            .expect("write corrupt");
        let store = RuleStore::load(path.clone());
        assert!(matches!(
            store.file_state(),
            crate::permissions::FileState::Corrupt(_)
        ));
        let corrupt_bridge = bridge(Arc::new(std::sync::Mutex::new(store)));
        assert_eq!(corrupt_bridge.rule_for("echo"), Rule::Ask);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn tools_from_studio_register_as_ask() {
        let (rules, path) = isolated_rules("register");
        let register_bridge = bridge(rules.clone());
        let tool = rmcp::model::Tool::new(
            "execute_luau",
            "Runs Luau",
            Arc::new(serde_json::Map::new()),
        );
        register_bridge.register_tools(&[tool]);
        let store = rules.lock().expect("rules lock");
        assert_eq!(store.effective("execute_luau"), Rule::Ask);
        assert_eq!(store.tools().len(), 1);
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_ask_timeout_is_capped_when_the_bridge_is_built() {
        let config = BridgeConfig::new(
            new_studio_handle(),
            Arc::new(Semaphore::new(1)),
            rules_with("echo", Rule::Ask),
            Arc::new(ApprovalQueue::new()),
        )
        .with_timeouts(Duration::from_secs(90), Duration::from_secs(600));
        assert_eq!(config.ask_timeout, ASK_TIMEOUT_CAP);
        assert!(config.ask_timeout <= Duration::from_secs(60));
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
        // agent to check before retrying.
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
