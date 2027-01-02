//! The downstream MCP server: a passthrough to Studio MCP behind the
//! permission rules.
//!
//! Every tool call is Allowed, Asked about, or Denied by the per tool
//! rules. Tool definitions still come from Studio at runtime and are
//! never hardcoded here.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceError};
use tokio::sync::{mpsc, OwnedSemaphorePermit, RwLock, Semaphore};

use crate::admission::Admission;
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

/// What the one-call gate is currently held by, for the Session tab.
/// A call registers here when it is sent to Studio and clears itself
/// when Studio answers, however the wait in front of it ended. That
/// is what lets a timed-out or kicked call stay visible as still
/// running (RT-04, RT-05) instead of vanishing from the screen while
/// Studio does the work.
#[derive(Debug, Default)]
struct CallActivityInner {
    id: u64,
    text: String,
    timed_out: bool,
    kicked: bool,
}

/// Flags a finished background call reports to its late record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallFlags {
    pub timed_out: bool,
    pub kicked: bool,
}

#[derive(Debug)]
pub struct CallActivity {
    inner: std::sync::Mutex<Option<CallActivityInner>>,
    next_id: AtomicU64,
}

impl Default for CallActivity {
    fn default() -> Self {
        Self::new()
    }
}

impl CallActivity {
    pub fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    /// Start tracking a call. Returns its activity id.
    pub fn begin(&self, text: String) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst).max(1);
        *self.inner.lock().expect("call activity lock") = Some(CallActivityInner {
            id,
            text,
            timed_out: false,
            kicked: false,
        });
        id
    }

    pub fn mark_timed_out(&self, id: u64, text: String) {
        let mut guard = self.inner.lock().expect("call activity lock");
        if let Some(inner) = guard.as_mut().filter(|inner| inner.id == id) {
            inner.text = text;
            inner.timed_out = true;
        }
    }

    pub fn mark_kicked(&self, id: u64, text: String) {
        let mut guard = self.inner.lock().expect("call activity lock");
        if let Some(inner) = guard.as_mut().filter(|inner| inner.id == id) {
            inner.text = text;
            inner.kicked = true;
        }
    }

    /// Finish tracking `id`, returning how the wait in front of the
    /// call ended. Another call's entry is never cleared.
    pub fn finish(&self, id: u64) -> CallFlags {
        let mut guard = self.inner.lock().expect("call activity lock");
        let taken = guard.take();
        match taken {
            Some(inner) if inner.id == id => CallFlags {
                timed_out: inner.timed_out,
                kicked: inner.kicked,
            },
            other => {
                *guard = other;
                CallFlags::default()
            }
        }
    }

    /// The status line text, for example a call still running after
    /// its wait timed out.
    pub fn snapshot_text(&self) -> Option<String> {
        let guard = self.inner.lock().expect("call activity lock");
        guard.as_ref().map(|inner| inner.text.clone())
    }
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
    /// The live Ask Timeout in seconds, shared with the Settings tab
    /// so a change there applies to the next call at once instead of
    /// at the next start. Read through `effective_ask_timeout`.
    pub ask_timeout_handle: Arc<AtomicU64>,
    /// Admission, when there is one to watch: a kick during a running
    /// call ends its answer without its result (RT-05).
    pub admission: Option<Arc<Admission>>,
    /// The running-call status the Session tab shows (RT-04, RT-05).
    pub activity: Arc<CallActivity>,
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
            ask_timeout_handle: Arc::new(AtomicU64::new(ASK_TIMEOUT_CAP.as_secs())),
            admission: None,
            activity: Arc::new(CallActivity::new()),
            records: None,
        }
    }

    pub fn with_timeouts(mut self, tool_timeout: Duration, ask_timeout: Duration) -> Self {
        self.tool_timeout = tool_timeout;
        self.ask_timeout = approval::planned_ask(ask_timeout);
        self.ask_timeout_handle
            .store(self.ask_timeout.as_secs(), Ordering::SeqCst);
        self
    }

    /// Share a live Ask Timeout handle with the caller (the Settings
    /// tab in the TUI), so a change applies at once.
    pub fn with_ask_timeout_handle(mut self, handle: Arc<AtomicU64>) -> Self {
        self.ask_timeout =
            approval::planned_ask(Duration::from_secs(handle.load(Ordering::SeqCst)));
        self.ask_timeout_handle = handle;
        self
    }

    pub fn with_admission(mut self, admission: Arc<Admission>) -> Self {
        self.admission = Some(admission);
        self
    }

    pub fn with_activity(mut self, activity: Arc<CallActivity>) -> Self {
        self.activity = activity;
        self
    }

    pub fn with_records(mut self, records: mpsc::UnboundedSender<CallRecord>) -> Self {
        self.records = Some(records);
        self
    }

    /// The Ask wait for a call starting now: the live setting,
    /// capped. A Settings change therefore applies to the next call
    /// immediately, without a restart.
    pub fn effective_ask_timeout(&self) -> Duration {
        approval::planned_ask(Duration::from_secs(
            self.ask_timeout_handle.load(Ordering::SeqCst),
        ))
    }

    /// Set the live Ask Timeout. The caller that owns the handle
    /// (the TUI settings path) can also store into it directly.
    pub fn set_ask_timeout_secs(&self, secs: u64) {
        self.ask_timeout_handle.store(secs, Ordering::SeqCst);
    }

    fn emit(&self, record: CallRecord) {
        if let Some(records) = &self.records {
            let _ = records.send(record);
        }
    }

    /// Build a call record. This is the one place a record is made,
    /// so the stored result cap and the terminal-safety of result
    /// lines hold for every path, including a background call whose
    /// agent is already gone (RT-04, RT-06).
    fn make_record(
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
        let result: Vec<String> = result
            .into_iter()
            .map(|line| markup::sanitize(&line))
            .collect();
        CallRecord {
            summary: markup::sanitize(&summary),
            // The detail view names the tool that ran. Unsafe
            // characters are encoded, not replaced with `?`, so the
            // name shown stays the name that ran (RT-03).
            tool: markup::escape_display_name(&request.name),
            arguments,
            result: cap_result_lines(result),
            is_error,
            not_sent,
            outcome,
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
         retrying. StudioLeash keeps its one-call gate held until \
         Studio answers, so no other call runs beside it. If Studio \
         closed, reopen it, turn on Enable Studio as MCP server, \
         then press Reconnect Studio in StudioLeash. To release the gate at \
         once, press Reconnect Studio in StudioLeash.",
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
    /// tab. New tools arrive as Ask. Names are stored exactly as
    /// Studio sent them (RT-11): call-time lookup uses the raw name,
    /// so a sanitized key would never match a tool whose name carries
    /// an unsafe character, and its Deny would stop working.
    fn register_tools(&self, tools: &[rmcp::model::Tool]) {
        let mut names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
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
        self.config
            .make_record(summary, request, outcome, result, is_error, not_sent)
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

/// An upstream error as a log line. Debug formatting escapes control
/// characters, so Studio error text can never write raw terminal
/// sequences into the console (RT-06).
fn service_error_log_text(err: &ServiceError) -> String {
    format!("{err:?}")
}

/// The answer a kicked agent gets for a call that Studio is still
/// running. It carries no Studio result (RT-05).
fn kicked_message(tool_display: &str) -> String {
    format!(
        "StudioLeash kicked this agent while \"{tool_display}\" was running in Studio. \
         The call may still take effect in Studio, but its result will not be sent to \
         the kicked agent."
    )
}

/// How a call reached Studio, for its record lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallOrigin {
    /// The rule for the tool is Allow.
    AllowedByRule,
    /// The user approved this Ask call.
    ApprovedByUser,
}

impl CallOrigin {
    fn label(self) -> &'static str {
        match self {
            CallOrigin::AllowedByRule => "allowed by rule",
            CallOrigin::ApprovedByUser => "approved by the user",
        }
    }
}

/// What sending one call to Studio came to, from the waiting
/// handler's side. The background task behind `TimedOut` and
/// `Kicked` keeps the gate until Studio answers (RT-04).
enum CallWaitOutcome {
    Finished(Result<CallToolResponse, McpError>),
    TimedOut,
    Kicked,
    /// Kicked before the call was sent at all: nothing is running.
    KickedBeforeSend,
}

/// The session epoch a call started in. A kick moves admission's
/// generation on, which is how a running call knows its agent is
/// gone (RT-05).
#[derive(Debug, Clone, Copy)]
struct KickWatch {
    generation: u64,
}

impl Bridge {
    fn kick_watch(&self) -> Option<KickWatch> {
        self.config.admission.as_ref().map(|admission| KickWatch {
            generation: admission.session_generation(),
        })
    }

    fn kicked_since(&self, watch: Option<KickWatch>) -> bool {
        match (&self.config.admission, watch) {
            (Some(admission), Some(watch)) => admission.session_generation() != watch.generation,
            _ => false,
        }
    }

    /// Send one call to Studio and wait for it, with the one-call
    /// gate permit moved into a background task (RT-04).
    ///
    /// The background task owns the permit and the upstream call. It
    /// releases the gate only when Studio answers, even if this wait
    /// ends first: on timeout the agent is answered at once and the
    /// gate stays held until Studio replies, so no later call can
    /// overlap this one inside Studio. Reconnecting Studio closes
    /// the old connection, the background call fails, and the gate
    /// frees: that is the force release in the Session tab.
    ///
    /// A kick during the wait ends the answer at once with no Studio
    /// result (RT-05). The call still runs to its end in Studio,
    /// still holds the gate, and its late record says so.
    async fn run_studio_call(
        &self,
        upstream: Arc<UpstreamClient>,
        request: CallToolRequestParams,
        window: Duration,
        permit: OwnedSemaphorePermit,
        origin: CallOrigin,
        kick_watch: Option<KickWatch>,
    ) -> CallWaitOutcome {
        let tool_name = log_safe(&request.name);
        let shown_tool = markup::escape_display_name(&request.name);
        if self.kicked_since(kick_watch) {
            let message = kicked_message(&shown_tool);
            self.config.emit(self.record(
                format!("{tool_name} kicked before sending"),
                &request,
                "kicked before the call was sent, not sent".to_owned(),
                vec![message],
                true,
                true,
            ));
            return CallWaitOutcome::KickedBeforeSend;
        }

        let activity_id = self.config.activity.begin(format!(
            "{} running in Studio",
            markup::escape_display_name(&request.name)
        ));
        let (tx, mut rx) = tokio::sync::oneshot::channel::<Result<CallToolResponse, McpError>>();
        {
            let bg_config = self.config.clone();
            let bg_request = request.clone();
            let bg_tool = tool_name.clone();
            let bg_origin = origin;
            tokio::spawn(async move {
                // The permit lives here, not in the waiting handler,
                // so the gate is held until Studio answers even
                // after the handler has given its timeout answer.
                let _permit = permit;
                let outcome = match upstream.call_tool_once(bg_request.clone()).await {
                    Ok(response) => Ok(response),
                    Err(err) => {
                        tracing::warn!(
                            tool = %bg_tool,
                            "tool call failed: {}",
                            service_error_log_text(&err)
                        );
                        Err(map_service_error(err))
                    }
                };
                let flags = bg_config.activity.finish(activity_id);
                // Lines for the late record, computed before the
                // outcome moves into the channel.
                let (late_result, late_is_error) = match &outcome {
                    Ok(response) => response_lines(response),
                    Err(mapped) => (vec![format!("{mapped}")], true),
                };
                if tx.send(outcome).is_err() {
                    // Nobody is waiting for this any more: the wait
                    // timed out, the agent was kicked, or its
                    // connection went away. Studio did the work;
                    // record what came of it for the operator.
                    let (result, is_error) = (late_result, late_is_error);
                    let (summary, outcome_text) = if flags.kicked {
                        (
                            format!("{bg_tool} kicked call finished in Studio (not sent)"),
                            "kicked agent's call finished in Studio; its result was not sent"
                                .to_owned(),
                        )
                    } else if flags.timed_out {
                        (
                            format!("{bg_tool} timed-out call finished in Studio"),
                            format!(
                                "{} call finished in Studio after the timeout; \
                                 the one-call gate is released",
                                bg_origin.label()
                            ),
                        )
                    } else {
                        (
                            format!("{bg_tool} finished in Studio (agent did not receive it)"),
                            "call finished in Studio; the agent had gone, so its result was \
                             not sent"
                                .to_owned(),
                        )
                    };
                    bg_config.emit(bg_config.make_record(
                        summary,
                        &bg_request,
                        outcome_text,
                        result,
                        is_error,
                        false,
                    ));
                }
            });
        }

        let deadline = Instant::now()
            .checked_add(window)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        loop {
            tokio::select! {
                biased;
                received = &mut rx => {
                    let outcome = match received {
                        Ok(outcome) => outcome,
                        Err(_) => Err(McpError::internal_error(
                            "StudioLeash stopped waiting for Studio before it answered.",
                            None,
                        )),
                    };
                    match &outcome {
                        Ok(response) => {
                            let (lines, is_error) = response_lines(response);
                            let summary = match origin {
                                CallOrigin::AllowedByRule => format!("{tool_name} allowed"),
                                CallOrigin::ApprovedByUser => format!("{tool_name} approved"),
                            };
                            self.config.emit(self.record(
                                summary,
                                &request,
                                format!("{}, agent to Studio, ok", origin.label()),
                                lines,
                                is_error,
                                false,
                            ));
                        }
                        Err(mapped) => {
                            let (summary, outcome_text) = match origin {
                                CallOrigin::AllowedByRule => (
                                    format!("{tool_name} failed"),
                                    "allowed by rule, Studio returned an error".to_owned(),
                                ),
                                CallOrigin::ApprovedByUser => (
                                    format!("{tool_name} approved, failed"),
                                    "approved by the user, Studio returned an error".to_owned(),
                                ),
                            };
                            self.config.emit(self.record(
                                summary,
                                &request,
                                outcome_text,
                                vec![format!("{mapped}")],
                                true,
                                false,
                            ));
                        }
                    }
                    return CallWaitOutcome::Finished(outcome);
                }
                _ = tick.tick() => {
                    if self.kicked_since(kick_watch) {
                        let message = kicked_message(&shown_tool);
                        self.config.activity.mark_kicked(
                            activity_id,
                            format!(
                                "{} still running in Studio after kick; \
                                 its result will not be sent",
                                markup::escape_display_name(&request.name)
                            ),
                        );
                        tracing::warn!(tool = %tool_name, "agent kicked during a running call");
                        self.config.emit(self.record(
                            format!("{tool_name} kicked while running"),
                            &request,
                            "kicked while running in Studio, result will not be sent"
                                .to_owned(),
                            vec![message],
                            true,
                            false,
                        ));
                        return CallWaitOutcome::Kicked;
                    }
                    if Instant::now() >= deadline {
                        self.config.activity.mark_timed_out(
                            activity_id,
                            format!(
                                "{} timed out, still running in Studio \
                                 (Reconnect Studio releases the gate)",
                                markup::escape_display_name(&request.name)
                            ),
                        );
                        match origin {
                            CallOrigin::AllowedByRule => {
                                tracing::warn!(tool = %tool_name, "tool call timed out");
                                let message = timeout_message(self.config.tool_timeout);
                                self.config.emit(self.record(
                                    format!("{tool_name} timed out"),
                                    &request,
                                    "allowed by rule, Studio did not answer in time".to_owned(),
                                    vec![message],
                                    true,
                                    false,
                                ));
                            }
                            CallOrigin::ApprovedByUser => {
                                tracing::warn!(tool = %tool_name, "approved tool call timed out");
                                let error = approval::budget_spent_error();
                                self.config.emit(self.record(
                                    format!("{tool_name} approved, ran out of time"),
                                    &request,
                                    "approved by the user, Studio did not answer before the \
                                     budget ran out"
                                        .to_owned(),
                                    vec![format!("{error}")],
                                    true,
                                    false,
                                ));
                            }
                        }
                        return CallWaitOutcome::TimedOut;
                    }
                }
            }
        }
    }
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
                return self.ask_then_call(request, context, _permit).await;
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
        // The permit is moved into the background task (RT-04): a
        // timeout answers at once while the gate stays held until
        // Studio actually answers. Reconnecting Studio is how the
        // user releases a gate held that way.
        let watched = self.kick_watch();
        match self
            .run_studio_call(
                upstream,
                request.clone(),
                self.config.tool_timeout,
                _permit,
                CallOrigin::AllowedByRule,
                watched,
            )
            .await
        {
            CallWaitOutcome::Finished(Ok(response)) => Ok(response),
            CallWaitOutcome::Finished(Err(mapped)) => Err(mapped),
            CallWaitOutcome::TimedOut => Ok(CallToolResult::error(vec![ContentBlock::text(
                timeout_message(self.config.tool_timeout),
            )])
            .into()),
            CallWaitOutcome::Kicked | CallWaitOutcome::KickedBeforeSend => Ok(
                CallToolResult::error(vec![ContentBlock::text(kicked_message(
                    &markup::escape_display_name(&request.name),
                ))])
                .into(),
            ),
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
        permit: OwnedSemaphorePermit,
    ) -> Result<CallToolResponse, McpError> {
        let tool_name = log_safe(&request.name);
        let started = Instant::now();
        // One deadline for the whole request: the approval wait and the
        // Studio call together stay inside the tunnel request budget.
        let deadline = approval::request_deadline(started);
        // The live Ask Timeout, so a change in Settings applies to
        // the next call without a restart.
        let ask_timeout = self.config.effective_ask_timeout();
        // The wait itself ends at the ask timeout, which is capped low
        // enough to leave the call time to run.
        let ask_deadline = started
            .checked_add(ask_timeout)
            .map(|at| at.min(deadline))
            .unwrap_or(deadline);
        let watched = self.kick_watch();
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

        // A cancelled call or a kick ends the wait at once, so nothing
        // runs later for an agent that is already gone (RT-05).
        let outcome = tokio::select! {
            biased;
            _ = async {
                loop {
                    if self.kicked_since(watched) { break; }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => {
                self.config.approvals.cancel_if(id);
                ApprovalOutcome::Cancelled
            }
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
        if self.kicked_since(watched) {
            tracing::warn!(tool = %tool_name, "agent kicked before an approved call was sent");
            let message = kicked_message(&markup::escape_display_name(&request.name));
            self.config.emit(self.record(
                format!("{tool_name} kicked before sending"),
                &request,
                "approved by the user, kicked before the call was sent, not sent".to_owned(),
                vec![message.clone()],
                true,
                true,
            ));
            return Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into());
        }
        tracing::info!(tool = %tool_name, "approved tool call");
        // The permit moves into the background task (RT-04), so the
        // one-call gate is held until Studio answers even when the
        // request budget runs out mid-call.
        match self
            .run_studio_call(
                upstream,
                request.clone(),
                window,
                permit,
                CallOrigin::ApprovedByUser,
                watched,
            )
            .await
        {
            CallWaitOutcome::Finished(Ok(response)) => Ok(response),
            CallWaitOutcome::Finished(Err(mapped)) => Err(mapped),
            CallWaitOutcome::TimedOut => Err(approval::budget_spent_error()),
            CallWaitOutcome::Kicked | CallWaitOutcome::KickedBeforeSend => Ok(
                CallToolResult::error(vec![ContentBlock::text(kicked_message(
                    &markup::escape_display_name(&request.name),
                ))])
                .into(),
            ),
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
        // Multi-line values are framed with a gutter (RT-03), so a
        // value line can never read as a field of its own.
        assert_eq!(described.arguments[2].trim(), "| local v0 = 0");
        assert_eq!(described.arguments[4001].trim(), "| local v3999 = 3999");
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
            assert!(message.contains("Reconnect Studio"), "{message}");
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

    #[test]
    fn call_activity_tracks_one_call_at_a_time() {
        // RT-04, RT-05.
        let activity = CallActivity::new();
        let first = activity.begin("echo running in Studio".to_owned());
        activity.mark_timed_out(first, "echo timed out, still running".to_owned());
        assert_eq!(
            activity.snapshot_text().as_deref(),
            Some("echo timed out, still running")
        );
        let flags = activity.finish(first);
        assert!(flags.timed_out && !flags.kicked);
        assert_eq!(activity.snapshot_text(), None);
        // Finishing somebody else's call never clears the current one.
        let second = activity.begin("sleep running".to_owned());
        activity.mark_kicked(second, "sleep still running after kick".to_owned());
        let stray = activity.finish(first);
        assert_eq!(stray, CallFlags::default());
        assert_eq!(
            activity.snapshot_text().as_deref(),
            Some("sleep still running after kick")
        );
        let flags = activity.finish(second);
        assert!(flags.kicked && !flags.timed_out);
    }

    #[test]
    fn a_live_ask_timeout_change_applies_at_once() {
        // Ask Timeout changes apply immediately, no restart.
        let config = BridgeConfig::new(
            new_studio_handle(),
            Arc::new(Semaphore::new(1)),
            rules_with("echo", Rule::Allow),
            Arc::new(ApprovalQueue::new()),
        )
        .with_timeouts(Duration::from_secs(90), Duration::from_secs(60));
        assert_eq!(config.effective_ask_timeout(), Duration::from_secs(60));
        config.set_ask_timeout_secs(5);
        assert_eq!(config.effective_ask_timeout(), Duration::from_secs(5));
        // The cap still holds over whatever the setting says.
        config.set_ask_timeout_secs(10_000);
        assert_eq!(
            config.effective_ask_timeout(),
            approval::planned_ask(Duration::from_secs(10_000))
        );
    }

    #[test]
    fn timeout_message_names_the_force_release() {
        let message = timeout_message(Duration::from_secs(90));
        assert!(
            message.contains("keeps its one-call gate held"),
            "{message}"
        );
        assert!(message.contains("Reconnect Studio"), "{message}");
    }

    #[test]
    fn kicked_message_sends_no_result_and_says_the_call_may_run() {
        let message = kicked_message("echo");
        assert!(message.contains("kicked"), "{message}");
        assert!(message.contains("may still take effect"), "{message}");
        assert!(message.contains("will not be sent"), "{message}");
    }
}
