//! Admission: one admitted agent at a time.
//!
//! The join key only registers. Accepting a registration issues a
//! separate session key for `/mcp` and closes registration. Denying
//! leaves the seat free. Kicking voids both keys and makes a fresh
//! join key. Key values are never logged.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, Response, StatusCode};
use axum::middleware::Next;
use thiserror::Error;
use tokio::sync::{oneshot, watch};

/// Longest agent name accepted at registration, in characters.
pub const MAX_AGENT_NAME_CHARS: usize = 64;

/// Recent denials needed before a new registration is cooled down
/// (RT-12). One denial stays free to retry at once, so an honest
/// mistake costs nothing; repeated denials in the window below put
/// a pause between attempts.
pub const DENIES_BEFORE_COOLDOWN: usize = 2;
/// How long denials stay in the window counted above.
pub const DENY_WINDOW: Duration = Duration::from_secs(10);
/// How long registration pauses once the window fills.
pub const DENY_COOLDOWN: Duration = Duration::from_secs(3);
/// Consecutive failed join-key attempts before replies start to
/// slow down (RT-12).
pub const FAILURES_BEFORE_DELAY: u32 = 3;
/// Longest delay a failed registration reply is held for.
pub const MAX_FAILURE_DELAY: Duration = Duration::from_secs(2);

/// A key generated at launch or on kick. The inner value is never logged.
#[derive(Clone)]
pub struct Key(String);

impl Key {
    pub fn generate() -> Result<Self, AdmissionError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|err| AdmissionError::Generation(err.to_string()))?;
        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            hex.push_str(&format!("{byte:02x}"));
        }
        Ok(Self(hex))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(***)")
    }
}

#[derive(Debug, Error)]
pub enum AdmissionError {
    #[error("could not generate key: {0}")]
    Generation(String),
}

/// True when the Authorization header is `Bearer <expected>`.
/// The scheme is case-insensitive. The token is compared in constant time.
pub fn token_matches(authorization: Option<&str>, expected: &str) -> bool {
    let Some(token) = bearer_token(authorization) else {
        return false;
    };
    constant_time_eq(token.as_bytes(), expected.as_bytes())
}

/// The token part of an Authorization header, when the scheme is
/// `Bearer` (case-insensitive).
pub fn bearer_token(authorization: Option<&str>) -> Option<&str> {
    let authorization = authorization?;
    authorization
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, token)| token.trim())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff: u8 = if a.len() == b.len() { 0 } else { 1 };
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// Validate an agent name from a registration request. The name is
/// hostile input: it must be non-empty after trimming, at most
/// `MAX_AGENT_NAME_CHARS` characters, and contain no control
/// characters, no invisible characters, and no bidirectional formatting
/// characters anywhere. Returns the trimmed name.
pub fn validate_agent_name(raw: &str) -> Result<String, String> {
    if crate::markup::contains_unsafe(raw) {
        return Err("agent name must not contain control or invisible characters".to_owned());
    }
    let name = raw.trim();
    if name.is_empty() {
        return Err("agent name must not be empty".to_owned());
    }
    if name.chars().count() > MAX_AGENT_NAME_CHARS {
        return Err(format!(
            "agent name must be at most {MAX_AGENT_NAME_CHARS} characters"
        ));
    }
    Ok(name.to_owned())
}

/// Who holds the seat, as shown in the UI. Names here have already
/// passed `validate_agent_name`; the UI still sanitizes before it
/// renders them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSeat {
    Waiting,
    Pending(String),
    Admitted(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionSnapshot {
    pub seat: AgentSeat,
}

/// A decision sent back to a waiting register request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterDecision {
    Accepted(String),
    Denied,
}

/// What `begin_register` found, under one lock acquisition so two
/// register requests cannot both become pending.
pub enum BeginOutcome {
    /// Registration is pending. The receiver resolves on accept,
    /// deny, kick, or expiry.
    Pending {
        id: u64,
        receiver: oneshot::Receiver<RegisterDecision>,
    },
    BadJoinKey,
    /// An agent is already admitted, or no join key is available.
    Closed,
    /// Another registration is already waiting. Only one may pend.
    AlreadyPending,
    /// The request started so long ago (a slow-dripped body) that its
    /// registration deadline already passed before it could pend.
    Expired,
    /// Repeated recent denials put new registrations on a short
    /// cooldown, so a denied agent cannot spam the popup (RT-12).
    /// Carries the time left.
    Cooldown(Duration),
}

/// Result of an accept or deny decision, for the caller's log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionOutcome {
    Accepted(String),
    Denied(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KickOutcome {
    pub previous_agent: Option<String>,
    pub had_session: bool,
    pub was_pending: bool,
}

struct Pending {
    id: u64,
    name: String,
    sender: oneshot::Sender<RegisterDecision>,
    deadline: Instant,
}

/// Drop a pending registration whose deadline has passed. Called
/// with the lock held at the top of snapshot, begin_register,
/// decide, and kick, so a request that waits past its deadline is
/// denied at the deadline even if its handler connection is gone
/// (for example the tunnel dropped it). Dropping the sender closes
/// the waiting receiver, which answers denied.
fn expire_overdue(inner: &mut Inner) {
    let overdue = matches!(&inner.pending, Some(pending) if pending.deadline <= Instant::now());
    if overdue {
        let _ = inner.pending.take();
        record_denial(inner, Instant::now());
    }
}

/// Note a denial or a timed-out registration for the cooldown
/// window (RT-12). Old denials outside the window drop off.
fn record_denial(inner: &mut Inner, at: Instant) {
    let cutoff = at.checked_sub(DENY_WINDOW);
    inner
        .denials
        .retain(|denied_at| cutoff.is_none_or(|cutoff| *denied_at >= cutoff));
    inner.denials.push_back(at);
    if inner.denials.len() > 16 {
        inner.denials.pop_front();
    }
}

/// How long begin_register must wait out a cooldown, if one applies
/// at `now`.
fn cooldown_remaining(inner: &Inner, now: Instant) -> Duration {
    if inner.denials.len() < DENIES_BEFORE_COOLDOWN {
        return Duration::ZERO;
    }
    let Some(last) = inner.denials.back() else {
        return Duration::ZERO;
    };
    DENY_COOLDOWN.saturating_sub(now.saturating_duration_since(*last))
}

struct Inner {
    join_key: Option<Key>,
    session_key: Option<Key>,
    agent_name: Option<String>,
    pending: Option<Pending>,
    next_pending_id: u64,
    /// Session epoch. Bumped by every kick, so a call that started
    /// under an earlier epoch belongs to a kicked agent (RT-05).
    generation: u64,
    /// Consecutive attempts with a wrong join key (RT-12).
    failed_attempts: u32,
    /// Recent denials and timed-out registrations, oldest first.
    denials: std::collections::VecDeque<Instant>,
}

pub struct Admission {
    inner: Mutex<Inner>,
    register_timeout: Duration,
    /// Sent on every kick, with the new generation. A running call
    /// watches this so a kick ends its answer at once (RT-05).
    kick_tx: watch::Sender<u64>,
}

impl Admission {
    pub fn new(register_timeout: Duration) -> Result<Self, AdmissionError> {
        let (kick_tx, _kick_rx) = watch::channel(0);
        Ok(Self {
            inner: Mutex::new(Inner {
                join_key: Some(Key::generate()?),
                session_key: None,
                agent_name: None,
                pending: None,
                next_pending_id: 1,
                generation: 0,
                failed_attempts: 0,
                denials: std::collections::VecDeque::new(),
            }),
            register_timeout,
            kick_tx,
        })
    }

    pub fn register_timeout(&self) -> Duration {
        self.register_timeout
    }

    /// The current join key, for building an invite or the console
    /// startup lines. None only if generating a replacement key
    /// failed during a kick, which closes registration.
    pub fn join_key_str(&self) -> Option<String> {
        let inner = self.lock();
        inner.join_key.as_ref().map(|key| key.as_str().to_owned())
    }

    /// The current session key, for the saved log redactor only
    /// (RT-02). It is handed to the redactor as an exact secret to
    /// hide; it is never logged or shown anywhere else.
    pub fn session_key_str(&self) -> Option<String> {
        let inner = self.lock();
        inner
            .session_key
            .as_ref()
            .map(|key| key.as_str().to_owned())
    }

    /// The current session epoch. A tool call captures it when it
    /// starts; a kick moves it on (RT-05).
    pub fn session_generation(&self) -> u64 {
        self.lock().generation
    }

    /// A receiver for kick events, for a running call that must not
    /// deliver its result to a kicked agent (RT-05).
    pub fn kick_events(&self) -> watch::Receiver<u64> {
        self.kick_tx.subscribe()
    }

    /// True when `name` is the join key itself. A registration with
    /// that name only puts the key on the operator's screen (RT-12).
    pub fn name_is_join_key(&self, name: &str) -> bool {
        let inner = self.lock();
        inner
            .join_key
            .as_ref()
            .is_some_and(|key| constant_time_eq(name.as_bytes(), key.as_str().as_bytes()))
    }

    /// How long a failed registration reply should be held, based
    /// on consecutive wrong join keys (RT-12). The first few
    /// failures answer at once; after that the delay doubles up to
    /// `MAX_FAILURE_DELAY`. A correct key resets the count.
    pub fn register_failure_delay(&self) -> Duration {
        let inner = self.lock();
        let failures = inner.failed_attempts;
        if failures <= FAILURES_BEFORE_DELAY {
            return Duration::ZERO;
        }
        let steps = failures - FAILURES_BEFORE_DELAY - 1;
        let millis = 250u64
            .checked_shl(steps)
            .unwrap_or(u64::MAX)
            .min(MAX_FAILURE_DELAY.as_millis() as u64);
        Duration::from_millis(millis)
    }

    pub fn snapshot(&self) -> AdmissionSnapshot {
        let mut inner = self.lock();
        expire_overdue(&mut inner);
        let seat = if let Some(name) = &inner.agent_name {
            AgentSeat::Admitted(name.clone())
        } else if let Some(pending) = &inner.pending {
            AgentSeat::Pending(pending.name.clone())
        } else {
            AgentSeat::Waiting
        };
        AdmissionSnapshot { seat }
    }

    /// Start a pending registration. The presented token is compared
    /// with the join key in constant time, then the seat state is
    /// checked, all under the same lock.
    pub fn begin_register(&self, name: &str, presented: Option<&str>) -> BeginOutcome {
        self.begin_register_at(name, presented, Instant::now())
    }

    /// Start a pending registration for a request that began at
    /// `started`. The deadline runs from the request start, not from
    /// when its body finished arriving, so a slow-dripped body
    /// cannot stretch the wait (RT-12). A request whose deadline
    /// already passed gets `BeginOutcome::Expired` and never pends.
    pub fn begin_register_at(
        &self,
        name: &str,
        presented: Option<&str>,
        started: Instant,
    ) -> BeginOutcome {
        let mut inner = self.lock();
        expire_overdue(&mut inner);
        let Some(join_key) = &inner.join_key else {
            return BeginOutcome::Closed;
        };
        let key_ok = presented
            .map(|token| constant_time_eq(token.as_bytes(), join_key.as_str().as_bytes()))
            .unwrap_or(false);
        if !key_ok {
            inner.failed_attempts = inner.failed_attempts.saturating_add(1);
            return BeginOutcome::BadJoinKey;
        }
        inner.failed_attempts = 0;
        if inner.session_key.is_some() {
            return BeginOutcome::Closed;
        }
        if inner.pending.is_some() {
            return BeginOutcome::AlreadyPending;
        }
        let now = Instant::now();
        let remaining = cooldown_remaining(&inner, now);
        if !remaining.is_zero() {
            return BeginOutcome::Cooldown(remaining);
        }
        let deadline = started
            .checked_add(self.register_timeout)
            .unwrap_or_else(|| now + Duration::from_secs(60 * 60));
        if deadline <= now {
            record_denial(&mut inner, now);
            return BeginOutcome::Expired;
        }
        let (sender, receiver) = oneshot::channel();
        let id = inner.next_pending_id;
        inner.next_pending_id = inner.next_pending_id.saturating_add(1).max(1);
        inner.pending = Some(Pending {
            id,
            name: name.to_owned(),
            sender,
            deadline,
        });
        BeginOutcome::Pending { id, receiver }
    }

    /// Accept or deny the pending registration, if there is one.
    /// The decision is sent while holding the lock, so a racing
    /// expiry either happens first (and this finds nothing pending)
    /// or sees the buffered decision afterwards.
    pub fn decide(&self, accept: bool) -> Option<DecisionOutcome> {
        let mut inner = self.lock();
        expire_overdue(&mut inner);
        let pending = inner.pending.take()?;
        let name = pending.name.clone();
        if accept {
            match Key::generate() {
                Ok(session_key) => {
                    let sent = pending
                        .sender
                        .send(RegisterDecision::Accepted(session_key.as_str().to_owned()));
                    if sent.is_ok() {
                        inner.session_key = Some(session_key);
                        inner.agent_name = Some(name.clone());
                        Some(DecisionOutcome::Accepted(name))
                    } else {
                        // The requester is gone (its receiver was
                        // dropped with the connection). Nobody can
                        // receive a session key, so do not admit.
                        Some(DecisionOutcome::Denied(name))
                    }
                }
                Err(_) => {
                    let _ = pending.sender.send(RegisterDecision::Denied);
                    Some(DecisionOutcome::Denied(name))
                }
            }
        } else {
            let _ = pending.sender.send(RegisterDecision::Denied);
            // A user denial counts toward the cooldown (RT-12). The
            // accept-to-a-gone-request path above also answers
            // Denied, but that is not a denial anyone chose, so it
            // does not count.
            record_denial(&mut inner, Instant::now());
            Some(DecisionOutcome::Denied(name))
        }
    }

    /// Remove a pending registration whose wait timed out. Returns
    /// true only when that exact pending request was still waiting.
    /// False means a decision or a kick already took it, in which
    /// case the waiting handler reads the buffered outcome.
    pub fn expire_pending(&self, id: u64) -> bool {
        let mut inner = self.lock();
        let still_waiting = matches!(&inner.pending, Some(pending) if pending.id == id);
        if still_waiting {
            let _ = inner.pending.take();
            record_denial(&mut inner, Instant::now());
        }
        still_waiting
    }

    /// Void both keys and clear the seat. A pending registration is
    /// cancelled: its sender is dropped, so the waiting handler
    /// answers denied. A fresh join key replaces the old one.
    pub fn kick(&self) -> KickOutcome {
        let mut inner = self.lock();
        expire_overdue(&mut inner);
        let previous_agent = inner.agent_name.take();
        let had_session = inner.session_key.take().is_some();
        let was_pending = inner.pending.take().is_some();
        inner.join_key = Key::generate().ok();
        inner.failed_attempts = 0;
        // A fresh join key is a fresh seat: a cooldown earned under
        // the old key must not follow the operator's new invite.
        inner.denials.clear();
        inner.generation = inner.generation.saturating_add(1);
        let generation = inner.generation;
        drop(inner);
        let _ = self.kick_tx.send(generation);
        KickOutcome {
            previous_agent,
            had_session,
            was_pending,
        }
    }

    /// True when the Authorization header carries the session key.
    /// The join key never matches here.
    pub fn session_matches(&self, authorization: Option<&str>) -> bool {
        let inner = self.lock();
        let Some(session_key) = &inner.session_key else {
            return false;
        };
        token_matches(authorization, session_key.as_str())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("admission lock")
    }
}

impl fmt::Debug for Admission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Admission")
            .field("register_timeout", &self.register_timeout)
            .field("seat", &self.snapshot().seat)
            .finish_non_exhaustive()
    }
}

/// The unauthenticated response at `/mcp`: 401, a `Bearer` challenge,
/// and body `Unauthorized`. The tunnel probe recognizes our server
/// by this exact fingerprint, so it must not change when auth does.
pub fn unauthorized_response() -> Response<Body> {
    let mut response = Response::new(Body::from("Unauthorized\n"));
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        header::HeaderValue::from_static("Bearer"),
    );
    response
}

/// Middleware for `/mcp`: only the admitted session key passes.
/// Every other request, including one carrying the join key, gets
/// the probe fingerprint above.
pub async fn require_session(
    State(admission): State<Arc<Admission>>,
    request: Request<Body>,
    next: Next,
) -> Response<Body> {
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if admission.session_matches(authorization) {
        return next.run(request).await;
    }
    unauthorized_response()
}

/// The `/mcp` endpoint URL for a base URL, with any trailing slash
/// on the base removed first.
pub fn endpoint_url(base_url: &str) -> String {
    format!("{}/mcp", base_url.trim_end_matches('/'))
}

/// Build the invite text copied to the clipboard and printed by
/// console mode for a local URL. The curl examples are single lines
/// so an agent can run them as written. The session key is not in
/// the invite: it does not exist until registration is accepted.
pub fn invite_text(base_url: &str, join_key: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let mcp = endpoint_url(base);
    let register = format!("{base}/register");
    let mut text = String::new();
    text.push_str("StudioLeash invite\n");
    text.push_str(&format!("URL: {mcp}\n"));
    text.push_str(&format!("Join key: {join_key}\n"));
    text.push_str("Instructions for the agent:\n");
    text.push_str(
        "- Register first with the join key. Registration only makes you the admitted agent. \
         It does not call tools.\n",
    );
    text.push_str(
        "- Wait for the user to accept or deny the registration. If accepted, \
         the register response contains your session key.\n",
    );
    text.push_str("- Use the session key, not the join key, for every /mcp call.\n");
    text.push_str("- a denied call is not retried or worked around\n");
    text.push_str("- if sent a new URL, use it and keep your session key\n");
    text.push_str("- Replace <session-key> with the session key from the register response.\n");
    text.push_str("- Replace <tool-name> and its arguments with a tool from tools/list.\n\n");
    text.push_str("Register example:\n");
    text.push_str(&format!(
        "curl -s -X POST {register} -H \"Authorization: Bearer {join_key}\" \
         -H \"Content-Type: application/json\" -d '{{\"name\":\"my-agent\"}}'\n"
    ));
    text.push_str("Initialize example:\n");
    text.push_str(&format!(
        "curl -s -X POST {mcp} -H \"Authorization: Bearer <session-key>\" \
         -H \"Content-Type: application/json\" \
         -H \"Accept: application/json, text/event-stream\" \
         -d '{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":\
         {{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{{}},\
         \"clientInfo\":{{\"name\":\"curl\",\"version\":\"1.0\"}}}}}}'\n"
    ));
    text.push_str("Tools list example:\n");
    text.push_str(&format!(
        "curl -s -X POST {mcp} -H \"Authorization: Bearer <session-key>\" \
         -H \"Content-Type: application/json\" \
         -H \"Accept: application/json, text/event-stream\" \
         -H \"MCP-Protocol-Version: 2025-11-25\" \
         -d '{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}'\n"
    ));
    text.push_str("Tool call example:\n");
    text.push_str(&format!(
        "curl -s -X POST {mcp} -H \"Authorization: Bearer <session-key>\" \
         -H \"Content-Type: application/json\" \
         -H \"Accept: application/json, text/event-stream\" \
         -H \"MCP-Protocol-Version: 2025-11-25\" \
         -d '{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\
         \"params\":{{\"name\":\"<tool-name>\",\"arguments\":{{}}}}}}'\n"
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot as test_oneshot;

    fn admission() -> Arc<Admission> {
        Arc::new(Admission::new(Duration::from_secs(60)).expect("admission"))
    }

    #[test]
    fn matches_only_the_exact_token() {
        assert!(token_matches(Some("Bearer abc123"), "abc123"));
        assert!(token_matches(Some("bearer abc123"), "abc123"));
        assert!(token_matches(Some("BEARER  abc123"), "abc123"));
        assert!(!token_matches(Some("Bearer abc124"), "abc123"));
        assert!(!token_matches(Some("Bearer abc1234"), "abc123"));
        assert!(!token_matches(Some("Basic abc123"), "abc123"));
        assert!(!token_matches(Some("abc123"), "abc123"));
        assert!(!token_matches(None, "abc123"));
    }

    #[test]
    fn constant_time_eq_cases() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
    }

    #[test]
    fn generated_keys_look_random_and_stay_out_of_debug() {
        let first = Key::generate().expect("generate");
        let second = Key::generate().expect("generate");
        assert_eq!(first.as_str().len(), 64);
        assert!(first.as_str().chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first.as_str(), second.as_str());
        assert!(!format!("{first:?}").contains(first.as_str()));
    }

    #[test]
    fn agent_name_rules() {
        assert_eq!(validate_agent_name("my-agent"), Ok("my-agent".to_owned()));
        assert_eq!(
            validate_agent_name("  My Agent  "),
            Ok("My Agent".to_owned())
        );
        assert_eq!(
            validate_agent_name(&"a".repeat(MAX_AGENT_NAME_CHARS)).map(|v| v.len()),
            Ok(MAX_AGENT_NAME_CHARS)
        );
        // Too long, empty, and any control character anywhere fail.
        assert!(validate_agent_name(&"a".repeat(MAX_AGENT_NAME_CHARS + 1)).is_err());
        assert!(validate_agent_name("").is_err());
        assert!(validate_agent_name("   ").is_err());
        for bad in [
            "a\nb",
            "a\tb",
            "a\u{7}b",
            "a\u{1b}b",
            "\nname",
            "name\u{7f}",
        ] {
            assert!(validate_agent_name(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn agent_name_rules_treat_invisible_and_bidirectional_as_controls() {
        // Zero width characters, bidi overrides, bidi isolates, a byte
        // order mark, and C1 controls are rejected the same way a
        // control character is.
        for bad in [
            "agent\u{200b}",
            "agent\u{200c}agent",
            "agent\u{200e}name",
            "agent\u{202e}name",
            "agent\u{2066}name\u{2069}",
            "agent\u{feff}",
            "agent\u{9b}name",
            "agent\u{200b} name",
        ] {
            let error = validate_agent_name(bad).expect_err("must reject");
            assert!(
                error.contains("control or invisible characters"),
                "{error} for {bad:?}"
            );
        }
        // Ordinary punctuation and non ASCII letters are still fine.
        assert_eq!(
            validate_agent_name("agent-two \u{2013} ok"),
            Ok("agent-two \u{2013} ok".to_owned())
        );
    }

    #[test]
    fn unauthorized_response_is_the_probe_fingerprint() {
        let response = unauthorized_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
    }

    #[test]
    fn accept_issues_session_key_and_closes_registration() {
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        let (id, mut receiver) = match adm.begin_register("agent-one", Some(&join)) {
            BeginOutcome::Pending { id, receiver } => (id, receiver),
            _ => panic!("must be pending"),
        };
        assert_eq!(
            adm.snapshot().seat,
            AgentSeat::Pending("agent-one".to_owned())
        );
        let outcome = adm.decide(true).expect("decision");
        assert_eq!(outcome, DecisionOutcome::Accepted("agent-one".to_owned()));
        let session_key = match receiver.try_recv() {
            Ok(RegisterDecision::Accepted(key)) => key,
            other => panic!("accepted decision expected, got {other:?}"),
        };
        assert_eq!(session_key.len(), 64);
        assert_ne!(session_key, join);
        assert!(adm.session_matches(Some(&format!("Bearer {session_key}"))));
        // The join key never calls tools, and registration is closed.
        assert!(!adm.session_matches(Some(&format!("Bearer {join}"))));
        assert!(matches!(
            adm.begin_register("second", Some(&join)),
            BeginOutcome::Closed
        ));
        // The pending id can no longer expire: a decision took it.
        assert!(!adm.expire_pending(id));
        assert_eq!(
            adm.snapshot().seat,
            AgentSeat::Admitted("agent-one".to_owned())
        );
    }

    #[test]
    fn deny_leaves_the_seat_free_with_the_same_join_key() {
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        let (_id, mut receiver) = match adm.begin_register("first", Some(&join)) {
            BeginOutcome::Pending { id, receiver } => (id, receiver),
            _ => panic!("must be pending"),
        };
        assert_eq!(
            adm.decide(false),
            Some(DecisionOutcome::Denied("first".to_owned()))
        );
        assert_eq!(receiver.try_recv(), Ok(RegisterDecision::Denied));
        assert_eq!(adm.snapshot().seat, AgentSeat::Waiting);
        assert_eq!(adm.join_key_str().as_deref(), Some(join.as_str()));
        assert!(matches!(
            adm.begin_register("second", Some(&join)),
            BeginOutcome::Pending { .. }
        ));
    }

    #[test]
    fn only_one_registration_can_be_pending() {
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        assert!(matches!(
            adm.begin_register("first", Some(&join)),
            BeginOutcome::Pending { .. }
        ));
        assert!(matches!(
            adm.begin_register("second", Some(&join)),
            BeginOutcome::AlreadyPending
        ));
        assert!(matches!(
            adm.begin_register("third", Some("wrong-key")),
            BeginOutcome::BadJoinKey
        ));
        assert!(matches!(
            adm.begin_register("third", None),
            BeginOutcome::BadJoinKey
        ));
    }

    #[test]
    fn expiry_takes_only_the_waiting_request() {
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        let (id, mut receiver) = match adm.begin_register("slow", Some(&join)) {
            BeginOutcome::Pending { id, receiver } => (id, receiver),
            _ => panic!("must be pending"),
        };
        assert!(!adm.expire_pending(id + 99));
        assert!(adm.expire_pending(id));
        assert!(!adm.expire_pending(id));
        // The sender was dropped with the pending entry.
        assert_eq!(
            receiver.try_recv(),
            Err(test_oneshot::error::TryRecvError::Closed)
        );
        assert_eq!(adm.snapshot().seat, AgentSeat::Waiting);
        assert_eq!(adm.decide(true), None);
    }

    #[test]
    fn kick_voids_both_keys_and_cancels_a_pending_request() {
        let adm = admission();
        let old_join = adm.join_key_str().expect("join key");
        let (_id, mut receiver) = match adm.begin_register("first", Some(&old_join)) {
            BeginOutcome::Pending { id, receiver } => (id, receiver),
            _ => panic!("must be pending"),
        };
        let outcome = adm.kick();
        assert!(outcome.was_pending);
        assert!(!outcome.had_session);
        assert_eq!(
            receiver.try_recv(),
            Err(test_oneshot::error::TryRecvError::Closed)
        );
        assert_eq!(adm.snapshot().seat, AgentSeat::Waiting);
        let new_join = adm.join_key_str().expect("new join key");
        assert_ne!(new_join, old_join);
        assert!(matches!(
            adm.begin_register("again", Some(&old_join)),
            BeginOutcome::BadJoinKey
        ));

        // Kick an admitted agent: the session key stops working.
        let (_id, mut receiver) = match adm.begin_register("second", Some(&new_join)) {
            BeginOutcome::Pending { id, receiver } => (id, receiver),
            _ => panic!("must be pending"),
        };
        adm.decide(true).expect("accept");
        let session_key = match receiver.try_recv() {
            Ok(RegisterDecision::Accepted(key)) => key,
            other => panic!("accepted expected, got {other:?}"),
        };
        let outcome = adm.kick();
        assert_eq!(outcome.previous_agent.as_deref(), Some("second"));
        assert!(outcome.had_session);
        assert!(!adm.session_matches(Some(&format!("Bearer {session_key}"))));
        assert_eq!(adm.snapshot().seat, AgentSeat::Waiting);
    }

    #[test]
    fn pending_request_denies_itself_at_its_deadline() {
        let adm = Arc::new(Admission::new(Duration::from_millis(20)).expect("admission"));
        let join = adm.join_key_str().expect("join key");
        assert!(matches!(
            adm.begin_register("slow-agent", Some(&join)),
            BeginOutcome::Pending { .. }
        ));
        std::thread::sleep(Duration::from_millis(40));
        // No handler needed: the seat itself expires the request.
        assert_eq!(adm.snapshot().seat, AgentSeat::Waiting);
        assert_eq!(adm.decide(true), None);
        assert!(matches!(
            adm.begin_register("next-agent", Some(&join)),
            BeginOutcome::Pending { .. }
        ));
    }

    #[test]
    fn accept_to_a_gone_request_does_not_admit() {
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        let (_id, receiver) = match adm.begin_register("gone-agent", Some(&join)) {
            BeginOutcome::Pending { id, receiver } => (id, receiver),
            _ => panic!("must be pending"),
        };
        drop(receiver);
        assert_eq!(
            adm.decide(true),
            Some(DecisionOutcome::Denied("gone-agent".to_owned()))
        );
        assert_eq!(adm.snapshot().seat, AgentSeat::Waiting);
        assert!(matches!(
            adm.begin_register("next-agent", Some(&join)),
            BeginOutcome::Pending { .. }
        ));
    }

    #[test]
    fn agent_names_with_the_missed_characters_are_rejected() {
        // RT-07 names, through the same validation the register
        // handler uses.
        for bad in [
            "agent\u{61c}",
            "agent\u{e0041}",
            "agent\u{2028}",
            "agent\u{2029}",
            "agent\u{ad}",
            "agent\u{180e}",
            "agent\u{2065}",
            "agent\u{1d173}",
        ] {
            assert!(validate_agent_name(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn failed_join_keys_slow_down_and_a_good_key_resets() {
        // RT-12.
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        for attempt in 1..=3 {
            assert!(matches!(
                adm.begin_register("x", Some("wrong")),
                BeginOutcome::BadJoinKey
            ));
            assert_eq!(
                adm.register_failure_delay(),
                Duration::ZERO,
                "attempt {attempt} still answers at once"
            );
        }
        adm.begin_register("x", Some("wrong"));
        assert_eq!(adm.register_failure_delay(), Duration::from_millis(250));
        adm.begin_register("x", Some("wrong"));
        assert_eq!(adm.register_failure_delay(), Duration::from_millis(500));
        for _ in 0..6 {
            adm.begin_register("x", Some("wrong"));
        }
        assert_eq!(adm.register_failure_delay(), MAX_FAILURE_DELAY);
        // A correct key resets the count.
        assert!(matches!(
            adm.begin_register("agent", Some(&join)),
            BeginOutcome::Pending { .. }
        ));
        assert_eq!(adm.register_failure_delay(), Duration::ZERO);
    }

    #[test]
    fn repeated_denials_put_registration_on_cooldown() {
        // RT-12: one denial can retry at once; repeated denials in
        // the window cannot spam the popup.
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        for _ in 0..2 {
            assert!(matches!(
                adm.begin_register("agent", Some(&join)),
                BeginOutcome::Pending { .. }
            ));
            adm.decide(false);
        }
        match adm.begin_register("agent", Some(&join)) {
            BeginOutcome::Cooldown(remaining) => {
                assert!(!remaining.is_zero() && remaining <= DENY_COOLDOWN);
            }
            _ => panic!("third attempt inside the window must cool down"),
        }
        // The name of the kicked key is a fresh seat with no cooldown.
        adm.kick();
        let fresh = adm.join_key_str().expect("fresh join key");
        assert!(matches!(
            adm.begin_register("agent", Some(&fresh)),
            BeginOutcome::Pending { .. }
        ));
    }

    #[test]
    fn a_slow_request_deadline_starts_at_request_start() {
        // RT-12: a body dripped past the timeout never pends.
        let adm = Arc::new(Admission::new(Duration::from_millis(50)).expect("admission"));
        let join = adm.join_key_str().expect("join key");
        let started = Instant::now() - Duration::from_secs(1);
        assert!(matches!(
            adm.begin_register_at("slow", Some(&join), started),
            BeginOutcome::Expired
        ));
        assert_eq!(adm.snapshot().seat, AgentSeat::Waiting);
        // A request that started within its budget pends and its
        // deadline is the request start plus the timeout.
        assert!(matches!(
            adm.begin_register_at("agent", Some(&join), Instant::now()),
            BeginOutcome::Pending { .. }
        ));
    }

    #[test]
    fn a_name_equal_to_the_join_key_is_recognised() {
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        assert!(adm.name_is_join_key(&join));
        assert!(!adm.name_is_join_key("some-agent"));
    }

    #[test]
    fn kick_moves_the_generation_and_notifies_watchers() {
        // RT-05.
        let adm = admission();
        let before = adm.session_generation();
        let mut events = adm.kick_events();
        adm.kick();
        assert_eq!(adm.session_generation(), before + 1);
        assert!(events.has_changed().expect("watch state"));
        assert_eq!(*events.borrow_and_update(), before + 1);
    }

    #[test]
    fn debug_output_contains_no_keys() {
        let adm = admission();
        let join = adm.join_key_str().expect("join key");
        let text = format!("{adm:?}");
        assert!(!text.contains(&join), "join key leaked: {text}");
    }

    #[test]
    fn invite_has_rules_keys_and_parseable_curl_payloads() {
        let invite = invite_text("https://abc.trycloudflare.com/", "join-key-123");
        assert!(
            invite.contains("URL: https://abc.trycloudflare.com/mcp\n"),
            "{invite}"
        );
        assert!(invite.contains("Join key: join-key-123\n"), "{invite}");
        assert!(
            invite.contains("a denied call is not retried or worked around"),
            "{invite}"
        );
        assert!(
            invite.contains("if sent a new URL, use it and keep your session key"),
            "{invite}"
        );
        let curl_lines: Vec<&str> = invite
            .lines()
            .filter(|line| line.starts_with("curl "))
            .collect();
        assert_eq!(curl_lines.len(), 4, "{invite}");
        for (index, line) in curl_lines.iter().enumerate() {
            assert!(!line.contains('\t'), "curl line must be one line: {line}");
            let start = line.find(" -d '").expect("payload") + " -d '".len();
            let end = line.rfind('\'').expect("closing quote");
            let payload: serde_json::Value =
                serde_json::from_str(&line[start..end]).expect("payload JSON");
            if index == 0 {
                // The register payload is a name, not a JSON-RPC call.
                assert_eq!(payload["name"], "my-agent", "{line}");
            } else {
                assert_eq!(payload["jsonrpc"], "2.0", "{line}");
            }
        }
        // The register example carries the join key; call examples
        // carry only the session-key placeholder.
        assert!(curl_lines[0].contains("Bearer join-key-123"), "{invite}");
        for line in &curl_lines[1..] {
            assert!(line.contains("Bearer <session-key>"), "{invite}");
            assert!(!line.contains("join-key-123"), "{invite}");
        }
        assert_eq!(
            endpoint_url("http://127.0.0.1:8765/"),
            "http://127.0.0.1:8765/mcp"
        );
    }
}
