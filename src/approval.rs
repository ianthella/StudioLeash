//! Approval waits for tool calls the permission rules mark Ask.
//!
//! An Ask rule holds a tool call until the user decides, then runs that
//! exact call, or never runs it at all. The wait shares one deadline
//! with the Studio call that follows it: the user decides, then Studio
//! runs with whatever is left of the budget. Both fit inside the
//! Cloudflare quick tunnel request limit, so an approved call is never
//! cut by the tunnel with its outcome unknown to the agent.
//!
//! The request shown in the popup is the request that runs. It is
//! never re-read from the agent, and a waiting approval ends, without
//! running anything, when the user kicks the agent or the request
//! itself goes away.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock};
use rmcp::ErrorData as McpError;
use tokio::sync::oneshot;

use crate::markup;

/// Cloudflare's request limit for a proxied request is about 100
/// seconds. Everything one call does, the approval wait plus the Studio
/// call, stays under this one shared deadline.
pub const TUNNEL_REQUEST_BUDGET: Duration = Duration::from_secs(90);

/// Longest the user gets to answer an approval popup, whatever the Ask
/// Timeout setting says.
pub const ASK_TIMEOUT_CAP: Duration = Duration::from_secs(60);

/// The popup ignores input for this long after it opens, so a keypress
/// meant for something else cannot approve a tool call.
pub const APPROVAL_INPUT_GRACE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Allow,
    Deny,
}

/// What was sent back to a waiting approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Allowed,
    Denied,
    /// The wait is over without a decision: the agent was kicked, or
    /// the request went away. Nothing runs.
    Cancelled,
    /// The user did not decide in time.
    TimedOut,
}

impl ApprovalOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalOutcome::Allowed => "allowed",
            ApprovalOutcome::Denied => "denied",
            ApprovalOutcome::Cancelled => "cancelled",
            ApprovalOutcome::TimedOut => "timed out",
        }
    }
}

/// The request that is waiting for a decision, as the UI shows it. The
/// text is already terminal-safe: it came from the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub id: u64,
    pub tool: String,
    /// Arguments as sent, one display line each, safe to show. A string
    /// value is expanded to real lines so Luau can be highlighted, and
    /// the whole text is kept: what an approval shows is never
    /// truncated. Empty when the call had no arguments.
    pub arguments: Vec<String>,
    /// Index of each argument line in `arguments` that carries Luau
    /// worth highlighting.
    pub luau_lines: Vec<usize>,
    /// Seconds shown in the countdown when the wait started.
    pub timeout_secs: u64,
}

/// Result of trying to ask the user.
pub enum AskOutcome {
    /// The request is waiting. The receiver resolves on a decision, a
    /// kick, a cancellation, or the deadline.
    Pending {
        id: u64,
        receiver: oneshot::Receiver<ApprovalOutcome>,
    },
    /// Another approval is already waiting. Only one may wait.
    Busy,
}

struct Pending {
    id: u64,
    request: PendingApproval,
    sender: oneshot::Sender<ApprovalOutcome>,
    /// When the wait began. Input before the grace period is ignored,
    /// so no decision can be taken in the first half second.
    opened_at: Instant,
    deadline: Instant,
}

struct Inner {
    pending: Option<Pending>,
    next_id: u64,
}

pub struct ApprovalQueue {
    inner: Mutex<Inner>,
}

impl fmt::Debug for ApprovalQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalQueue")
            .field("waiting", &self.is_waiting())
            .finish_non_exhaustive()
    }
}

impl Default for ApprovalQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalQueue {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                pending: None,
                next_id: 1,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("approval lock")
    }

    /// Drop a waiting request whose deadline has passed. Called with the
    /// lock held so an abandoned approval ends at its deadline even when
    /// nobody is polling it.
    fn expire_overdue(inner: &mut Inner) {
        let overdue = matches!(&inner.pending, Some(pending) if pending.deadline <= Instant::now());
        if overdue {
            if let Some(pending) = inner.pending.take() {
                let _ = pending.sender.send(ApprovalOutcome::TimedOut);
            }
        }
    }

    /// The approval waiting for a decision, and the time it has left.
    pub fn snapshot(&self) -> Option<(PendingApproval, Duration)> {
        let mut inner = self.lock();
        Self::expire_overdue(&mut inner);
        let pending = inner.pending.as_ref()?;
        Some((
            pending.request.clone(),
            pending.deadline.saturating_duration_since(Instant::now()),
        ))
    }

    /// Start waiting for a decision on one request. Only one approval
    /// waits at a time; the bridge holds the single tool call slot, so
    /// a second Ask call is refused before it gets here.
    pub fn begin(&self, request: PendingApproval, timeout: Duration) -> AskOutcome {
        let mut inner = self.lock();
        Self::expire_overdue(&mut inner);
        if inner.pending.is_some() {
            return AskOutcome::Busy;
        }
        let id = inner.next_id;
        inner.next_id = inner.next_id.saturating_add(1).max(1);
        let (sender, receiver) = oneshot::channel();
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        inner.pending = Some(Pending {
            id,
            request: PendingApproval { id, ..request },
            sender,
            opened_at: Instant::now(),
            deadline,
        });
        AskOutcome::Pending { id, receiver }
    }

    /// Answer the waiting approval. Nothing pending, an already
    /// answered request, or input inside the grace period does nothing.
    pub fn decide(&self, decision: ApprovalDecision) -> Option<(PendingApproval, ApprovalOutcome)> {
        self.decide_at(decision, Instant::now())
    }

    /// Answer the waiting approval with an explicit clock, so the grace
    /// period is testable without sleeping.
    pub fn decide_at(
        &self,
        decision: ApprovalDecision,
        now: Instant,
    ) -> Option<(PendingApproval, ApprovalOutcome)> {
        let mut inner = self.lock();
        Self::expire_overdue(&mut inner);
        // The first half second of a wait ignores input, whatever UI
        // the decision came from.
        if matches!(&inner.pending, Some(pending) if input_ignored(pending.opened_at, now)) {
            return None;
        }
        let pending = inner.pending.take()?;
        let outcome = match decision {
            ApprovalDecision::Allow => ApprovalOutcome::Allowed,
            ApprovalDecision::Deny => ApprovalOutcome::Denied,
        };
        // Send while holding the lock: whoever takes the pending entry
        // first wins, so a decision and a cancel cannot both land.
        let _ = pending.sender.send(outcome);
        Some((pending.request, outcome))
    }

    /// When the waiting approval began, for the input grace period.
    pub fn pending_opened_at(&self) -> Option<Instant> {
        self.lock()
            .pending
            .as_ref()
            .map(|pending| pending.opened_at)
    }

    /// End a waiting approval without a decision. Used by kick and by a
    /// request whose connection went away. Nothing runs afterwards, and
    /// no later decision can reach it.
    pub fn cancel(&self) -> Option<PendingApproval> {
        let mut inner = self.lock();
        let pending = inner.pending.take()?;
        let _ = pending.sender.send(ApprovalOutcome::Cancelled);
        Some(pending.request)
    }

    /// Cancel the waiting approval only when it still has this id. Used
    /// by the guard a dropped request carries, so a call whose
    /// connection went away frees the slot at once and a later decision
    /// cannot reach it.
    pub fn cancel_if(&self, id: u64) -> Option<PendingApproval> {
        let mut inner = self.lock();
        let matches_id = matches!(&inner.pending, Some(pending) if pending.id == id);
        if !matches_id {
            return None;
        }
        let pending = inner.pending.take()?;
        let _ = pending.sender.send(ApprovalOutcome::Cancelled);
        Some(pending.request)
    }

    /// Remove a waiting approval that reached its deadline. True only
    /// when that exact request was still waiting.
    pub fn expire(&self, id: u64) -> bool {
        let mut inner = self.lock();
        let waiting = matches!(&inner.pending, Some(pending) if pending.id == id);
        if waiting {
            if let Some(pending) = inner.pending.take() {
                let _ = pending.sender.send(ApprovalOutcome::TimedOut);
            }
        }
        waiting
    }

    /// True while an approval is waiting.
    pub fn is_waiting(&self) -> bool {
        self.lock().pending.is_some()
    }
}

/// The wait the user actually gets: the Ask Timeout setting, capped so
/// the countdown can never eat the whole request budget.
pub fn planned_ask(ask_timeout: Duration) -> Duration {
    ask_timeout.min(ASK_TIMEOUT_CAP)
}

/// The one deadline a call shares between the approval wait and the
/// Studio call. Both must finish inside the tunnel request budget.
pub fn request_deadline(start: Instant) -> Instant {
    start
        .checked_add(TUNNEL_REQUEST_BUDGET)
        .unwrap_or_else(|| start + Duration::from_secs(3600))
}

/// How long Studio may run after an Allow, given what is left of the
/// shared deadline.
pub fn call_window(deadline: Instant, now: Instant, tool_timeout: Duration) -> Duration {
    deadline.saturating_duration_since(now).min(tool_timeout)
}

/// The error result for a call the rules refuse, so the agent sees a
/// plain reason. A denied call is not retried or worked around.
pub fn denied_result(tool: &str, reason: &str) -> CallToolResponse {
    CallToolResult::error(vec![ContentBlock::text(format!(
        "StudioLeash denied tool \"{}\": {reason} The call was not sent to Studio.",
        markup::escape_display_name(tool)
    ))])
    .into()
}

/// The error returned when the whole budget was spent before Studio
/// could finish. Studio may still be running the call, so the message
/// says so, as the plain call timeout does.
pub fn budget_spent_error() -> McpError {
    McpError::internal_error(
        "StudioLeash ran out of time for this call before Studio finished. \
         The call was already sent, so it may still take effect. Check in \
         Studio whether it happened before retrying.",
        None,
    )
}

/// The request as the popup and the log show it: the exact name and
/// arguments, terminal-safe.
pub fn describe_request(request: &CallToolRequestParams, timeout: Duration) -> PendingApproval {
    // The approval shows the whole request, never a capped copy, so the
    // person deciding sees every line that will run.
    let lines = match &request.arguments {
        Some(value) => crate::log_view::arguments_detail_lines(value),
        None => Vec::new(),
    };
    let luau_lines: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.luau)
        .map(|(index, _)| index)
        .collect();
    let arguments = lines.into_iter().map(|line| line.text).collect();
    PendingApproval {
        // Filled in by `begin`, when the request gets its id.
        id: 0,
        // The name shown is the name that runs, encoded faithfully
        // (RT-03): unsafe characters become `\u{hex}` instead of
        // `?`, so the popup cannot show one tool while another runs.
        tool: markup::escape_display_name(&request.name),
        arguments,
        luau_lines,
        timeout_secs: timeout.as_secs(),
    }
}

/// Countdown text for the popup, rounded up so a partly spent second
/// still shows.
pub fn countdown_text(remaining: Duration) -> String {
    let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
    format!("{secs}s")
}

/// True while the popup is still ignoring input. `opened_at` is when
/// the popup appeared, `now` is the current time.
pub fn input_ignored(opened_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(opened_at) < APPROVAL_INPUT_GRACE
}

/// Shared handle used by the bridge and the UI.
pub type ApprovalHandle = Arc<ApprovalQueue>;

/// Cancels the approval it belongs to when it drops, so a request whose
/// connection went away can never run later and never holds the
/// approval slot until its deadline.
pub struct ApprovalWaitGuard {
    queue: ApprovalHandle,
    id: u64,
}

impl ApprovalWaitGuard {
    pub fn new(queue: ApprovalHandle, id: u64) -> Self {
        Self { queue, id }
    }
}

impl Drop for ApprovalWaitGuard {
    fn drop(&mut self) {
        let _ = self.queue.cancel_if(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> CallToolRequestParams {
        let mut params = CallToolRequestParams::new("execute_luau");
        params.arguments = Some(
            json!({"code": "print('hi')"})
                .as_object()
                .cloned()
                .expect("object"),
        );
        params
    }

    #[test]
    fn the_ask_timeout_is_capped_at_sixty_seconds() {
        assert_eq!(ASK_TIMEOUT_CAP, Duration::from_secs(60));
        assert_eq!(
            planned_ask(Duration::from_secs(60)),
            Duration::from_secs(60)
        );
        assert_eq!(
            planned_ask(Duration::from_secs(600)),
            Duration::from_secs(60)
        );
        assert_eq!(planned_ask(Duration::from_secs(5)), Duration::from_secs(5));
        assert!(planned_ask(Duration::from_secs(999)) <= ASK_TIMEOUT_CAP);
    }

    #[test]
    fn wait_and_call_share_one_deadline_under_the_tunnel_limit() {
        let start = Instant::now();
        let deadline = request_deadline(start);
        assert_eq!(deadline - start, TUNNEL_REQUEST_BUDGET);
        assert!(TUNNEL_REQUEST_BUDGET < Duration::from_secs(100));

        // The user takes the whole capped wait; Studio gets the rest.
        let answered = start + planned_ask(Duration::from_secs(60));
        let window = call_window(deadline, answered, Duration::from_secs(90));
        assert_eq!(window, Duration::from_secs(30));
        assert!(planned_ask(Duration::from_secs(60)) + window <= TUNNEL_REQUEST_BUDGET);

        // A quick answer leaves more room, up to the tool call timeout.
        let answered = start + Duration::from_secs(5);
        let window = call_window(deadline, answered, Duration::from_secs(90));
        assert_eq!(window, Duration::from_secs(85));
        assert!(Duration::from_secs(5) + window <= TUNNEL_REQUEST_BUDGET);

        // A short tool timeout still wins when it is the smaller number.
        let window = call_window(deadline, answered, Duration::from_secs(1));
        assert_eq!(window, Duration::from_secs(1));

        // Answering at the deadline leaves nothing, and never panics.
        let window = call_window(deadline, deadline, Duration::from_secs(90));
        assert_eq!(window, Duration::ZERO);
        let window = call_window(
            deadline,
            deadline + Duration::from_secs(5),
            Duration::from_secs(90),
        );
        assert_eq!(window, Duration::ZERO);
    }

    #[test]
    fn snapshot_reports_the_waiting_request_and_its_time() {
        let queue = ApprovalQueue::new();
        assert!(queue.snapshot().is_none());
        let described = describe_request(&request(), Duration::from_secs(60));
        let AskOutcome::Pending { receiver, .. } =
            queue.begin(described.clone(), Duration::from_secs(60))
        else {
            panic!("must be pending");
        };
        let (shown, remaining) = queue.snapshot().expect("pending snapshot");
        assert_eq!(shown.tool, "execute_luau");
        assert!(shown
            .arguments
            .iter()
            .any(|line| line.contains("print('hi')")));
        assert!(remaining <= Duration::from_secs(60));
        assert!(remaining > Duration::from_secs(55));
        drop(receiver);
    }

    #[test]
    fn only_one_approval_waits_at_a_time() {
        let queue = ApprovalQueue::new();
        let described = describe_request(&request(), Duration::from_secs(60));
        let AskOutcome::Pending { id, receiver } = queue.begin(described, Duration::from_secs(60))
        else {
            panic!("must be pending");
        };
        assert_eq!(id, 1);
        let second = describe_request(&request(), Duration::from_secs(60));
        assert!(matches!(
            queue.begin(second, Duration::from_secs(60)),
            AskOutcome::Busy
        ));
        drop(receiver);
    }

    #[test]
    fn allow_and_deny_resolve_the_waiting_request() {
        for (decision, expected) in [
            (ApprovalDecision::Allow, ApprovalOutcome::Allowed),
            (ApprovalDecision::Deny, ApprovalOutcome::Denied),
        ] {
            let queue = ApprovalQueue::new();
            let described = describe_request(&request(), Duration::from_secs(60));
            let AskOutcome::Pending { mut receiver, .. } =
                queue.begin(described, Duration::from_secs(60))
            else {
                panic!("must be pending");
            };
            // Decisions arrive after the popup's half second of ignored
            // input.
            let later = queue.pending_opened_at().expect("opened at") + APPROVAL_INPUT_GRACE;
            let (shown, outcome) = queue.decide_at(decision, later).expect("decision");
            assert_eq!(shown.tool, "execute_luau");
            assert_eq!(outcome, expected);
            assert_eq!(receiver.try_recv().expect("outcome"), expected);
            assert!(!queue.is_waiting());
            // A second decision has nothing to answer.
            assert!(queue
                .decide_at(decision, later + Duration::from_secs(1))
                .is_none());
        }
    }

    #[test]
    fn cancel_ends_the_wait_without_allowing_anything() {
        let queue = ApprovalQueue::new();
        let described = describe_request(&request(), Duration::from_secs(60));
        let AskOutcome::Pending { mut receiver, .. } =
            queue.begin(described, Duration::from_secs(60))
        else {
            panic!("must be pending");
        };
        let cancelled = queue.cancel().expect("cancelled");
        assert_eq!(cancelled.tool, "execute_luau");
        assert_eq!(
            receiver.try_recv().expect("outcome"),
            ApprovalOutcome::Cancelled
        );
        assert!(!queue.is_waiting());
        // Nothing is left for a late Allow to approve, however long the
        // user takes to press it.
        assert!(queue
            .decide_at(
                ApprovalDecision::Allow,
                Instant::now() + Duration::from_secs(5)
            )
            .is_none());
    }

    #[test]
    fn a_dropped_request_cancels_the_wait_and_frees_the_slot() {
        let queue: ApprovalHandle = Arc::new(ApprovalQueue::new());
        let described = describe_request(&request(), Duration::from_secs(60));
        let AskOutcome::Pending {
            id, mut receiver, ..
        } = queue.begin(described, Duration::from_secs(60))
        else {
            panic!("must be pending");
        };
        let guard = ApprovalWaitGuard::new(queue.clone(), id);
        assert!(queue.is_waiting());
        drop(guard);
        // The wait is over at once, and the outcome is cancelled.
        assert!(!queue.is_waiting());
        assert_eq!(
            receiver.try_recv().expect("outcome"),
            ApprovalOutcome::Cancelled
        );
        // Nothing is left for a late Allow, however long after.
        assert!(queue
            .decide_at(
                ApprovalDecision::Allow,
                Instant::now() + Duration::from_secs(5)
            )
            .is_none());

        // A guard for an older request does not cancel a newer one.
        let described = describe_request(&request(), Duration::from_secs(60));
        let AskOutcome::Pending { id: second, .. } =
            queue.begin(described, Duration::from_secs(60))
        else {
            panic!("must be pending");
        };
        let stale = ApprovalWaitGuard::new(queue.clone(), id);
        drop(stale);
        assert!(queue.is_waiting());
        assert!(queue.cancel_if(second).is_some());
        assert!(!queue.is_waiting());
    }

    #[test]
    fn expiry_times_the_wait_out_and_frees_the_slot() {
        let queue = ApprovalQueue::new();
        let described = describe_request(&request(), Duration::from_millis(10));
        let AskOutcome::Pending {
            id, mut receiver, ..
        } = queue.begin(described, Duration::from_millis(10))
        else {
            panic!("must be pending");
        };
        std::thread::sleep(Duration::from_millis(30));
        // A snapshot sweep notices the deadline even before anyone polls
        // the waiting request.
        assert!(queue.snapshot().is_none());
        assert_eq!(
            receiver.try_recv().expect("outcome"),
            ApprovalOutcome::TimedOut
        );
        assert!(!queue.expire(id));
        assert!(!queue.is_waiting());
    }

    #[test]
    fn the_popup_ignores_input_for_its_first_half_second() {
        let queue = ApprovalQueue::new();
        let described = describe_request(&request(), Duration::from_secs(60));
        let AskOutcome::Pending { mut receiver, .. } =
            queue.begin(described, Duration::from_secs(60))
        else {
            panic!("must be pending");
        };
        let opened_at = queue.pending_opened_at().expect("opened at");
        assert!(input_ignored(opened_at, opened_at));
        assert!(input_ignored(
            opened_at,
            opened_at + Duration::from_millis(250)
        ));
        assert!(input_ignored(
            opened_at,
            opened_at + Duration::from_millis(499)
        ));

        // A stray keypress inside the grace period decides nothing.
        assert!(queue
            .decide_at(
                ApprovalDecision::Allow,
                opened_at + Duration::from_millis(200)
            )
            .is_none());
        assert!(receiver.try_recv().is_err());
        assert!(queue.is_waiting());

        // After the grace period the same key works.
        let decided = queue
            .decide_at(ApprovalDecision::Allow, opened_at + APPROVAL_INPUT_GRACE)
            .expect("decided after grace");
        assert_eq!(decided.1, ApprovalOutcome::Allowed);
        assert_eq!(
            receiver.try_recv().expect("outcome"),
            ApprovalOutcome::Allowed
        );

        // No waiting approval means no decision either.
        assert!(queue
            .decide_at(ApprovalDecision::Allow, opened_at + Duration::from_secs(5))
            .is_none());
    }

    #[test]
    fn request_text_is_sanitized_before_it_is_shown() {
        let mut params = CallToolRequestParams::new("execute_luau");
        params.arguments = Some(
            json!({"code": "print(\"\u{1b}[31mred\u{202e}\")"})
                .as_object()
                .cloned()
                .expect("object"),
        );
        let described = describe_request(&params, Duration::from_secs(60));
        let joined = described.arguments.join("\n");
        assert!(!joined.contains('\u{1b}'), "{joined:?}");
        assert!(!joined.contains('\u{202e}'), "{joined:?}");
        assert!(joined.contains("print"), "{joined:?}");

        let params = CallToolRequestParams::new("bad\u{7}name");
        let described = describe_request(&params, Duration::from_secs(60));
        // RT-03: the shown name encodes the raw name faithfully
        // instead of replacing the BEL with `?`.
        assert_eq!(described.tool, "bad\\u{7}name");
        assert!(described.arguments.is_empty());
    }

    #[test]
    fn countdown_rounds_up() {
        assert_eq!(countdown_text(Duration::from_secs(60)), "60s");
        assert_eq!(countdown_text(Duration::from_millis(59_500)), "60s");
        assert_eq!(countdown_text(Duration::from_millis(1_500)), "2s");
        assert_eq!(countdown_text(Duration::ZERO), "0s");
    }

    #[test]
    fn denied_results_say_the_call_was_not_sent() {
        let response = denied_result("execute_luau", "the rule for this tool is Deny.");
        let text = format!("{response:?}");
        assert!(text.contains("execute_luau"), "{text}");
        assert!(text.contains("not sent to Studio"), "{text}");
    }
}
