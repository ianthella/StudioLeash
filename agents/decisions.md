# Decisions

Append only. Each entry: date or phase, decision, why. Include failures.

## Phase 1

- `.gitignore` (with `.env`) was the first file created and is in the
  first commit. The token arrived by file upload outside the repo. It
  is loaded into the environment per shell invocation and handed to git
  through an askpass helper in /tmp, outside the repo. It is never
  printed, never committed, never written into the repo, and never put
  in a remote URL. No `.env` file was created inside the repo.

- rmcp pinned at 3.17.1 (Cargo.lock committed), features limited to
  `client`, `server`, `transport-child-process`, `transport-io`, and
  `transport-streamable-http-server`. No macros, no schemars-driven tool
  definitions, no chrono. rmcp's MSRV is 1.88, so the crate sets
  `rust-version = "1.88"`. The sandbox used for this phase shipped
  rustc 1.85.1, which cannot build it; a rustup stable toolchain was
  installed locally for testing. That is a sandbox change, not a repo
  change. CI uses the Windows runner's stable toolchain.
- One upstream `RunningService` (rmcp client to Studio over stdio) is
  held in an `Arc` and shared by every per-request downstream handler.
  Downstream `initialize` handshakes are answered by rmcp from
  `get_info`, never forwarded; Studio saw exactly one initialize.
  ServerInfo advertised downstream is StudioLeash's own name and
  version. The upstream server's name and negotiated protocol are
  logged at startup.
- Only the tools capability is advertised and forwarded in phase 1.
  The Roblox docs list Studio tools only. Resources, prompts, and
  other MCP methods return method-not-found from rmcp defaults.
  Forwarding any of those later must be a deliberate decision, not an
  accidental capability claim.
- Streamable HTTP config: `with_legacy_session_mode(false)` (stateless
  for legacy protocol versions too) and `with_json_response(true)`
  (plain JSON, no SSE for request/response tools). Host allowlisting
  is disabled with `disable_allowed_hosts()`. Why: rmcp by default
  accepts only loopback Host values, and a Cloudflare quick tunnel
  sends its own unpredictable Host. The security boundary in phase 1
  is the loopback bind plus the bearer token checked in front of the
  service. Origin validation stays at the rmcp default (no Origin
  allowlist). Revisit both in phase 6.
- Tool calls use `call_tool_once`, not `call_tool`. Phase 1 is a
  passthrough and must not drive multi-round input-required rounds
  against Studio on the caller's behalf.
- Upstream protocol errors pass through unchanged:
  `ServiceError::McpError` is returned as-is, preserving Studio's
  JSON-RPC code and message. Other upstream failures become internal
  errors with a plain message. Tool-level errors from Studio
  (`isError` results) pass through as results.
- Overlapping tool calls are rejected with a tool-level error result
  (`isError` true, text saying StudioLeash is busy and the call was not
  sent to Studio), not a protocol error, so the caller can see the
  reason. The gate is one `Semaphore` permit created in
  `server::serve` and shared by all per-request handlers. Creating it
  per handler would have gated nothing.
- Bearer token: 32 random bytes from `getrandom`, hex encoded, new at
  every launch, printed to the console in phase 1 only. Comparison is
  hand-rolled constant-time, scheme is case-insensitive, `Debug` is
  redacted, and the value is never logged. Phase 3 replaces this token
  with join/session keys; the phase 1 token must not survive as a
  back door.
- Default Studio command on Windows, from the Roblox docs:
  `cmd.exe /c %LOCALAPPDATA%\Roblox\mcp.bat`. On other platforms there
  is no default and `--studio-command` is required. The product is
  Windows-only; non-Windows use is for the fake server and tests.
- Argument parsing is hand-rolled (no clap). Bind must be a loopback
  IP, enforced in config parsing. Port 0 is allowed and the bound
  address printed at startup is the real one, which the integration
  tests use.
- `src/bin/fake_studio_mcp.rs` is a fixure binary (tools: `echo`,
  `fail`, `sleep`) built for tests and manual trials. It is not
  shipped: CI uploads only `studioleash.exe`.
- Failures this phase:
  - The first build used a `reqwest` dev-dependency and
    `tracing-subscriber/env-filter`. In the local sandbox (2 cores,
    2 GB RAM) builds and links took over ten minutes and timed out.
    Both were removed: integration tests now use a small std-only HTTP
    client, and logging uses a fixed target filter (this crate at
    INFO, everything else at WARN) with no env-filter or regex. The
    leaner graph is also better for the 15 minute CI budget.
  - rmcp 3.17 differs from older examples in memory: `RunningService`
    lives in `rmcp::service`, stdio serving needs the
    `transport-io` feature, `call_tool` on the handler returns
    `CallToolResponse`, and `Tool::new` needs `&'static str`. All were
    resolved by reading the current docs, README, source, and
    examples, per AGENTS.md. Re-read them every phase.
  - A global INFO tracing filter buried the console in rmcp internal
    per-request lines. Fixed with the target filter above.
  - `HeaderValue::from_static` returns the value directly in the
    current http crate, not a Result. Compile error, fixed.
  - The `source` field name on a thiserror enum is special and must
    implement `Error`. Renamed to `detail`.

- CI verified on Windows: first push run 53057577169 passed every step
  (fmt, clippy, tests, release build, artifact upload of
  studioleash.exe) in about six minutes cold, inside the 15 minute
  budget. The lean dependency set was the right call.

## Phase 2

- Doc fixes requested by the owner before the build: `phases/04.md`
  now puts permission rules on the Permissions tab (it said Session),
  and `phases/02.md` now carries the master.md rule that a closed
  Studio or MCP off state says what to switch on and retry, including
  Studio closing mid-session, plus the 90 second hung-call timeout.
- TUI: ratatui 0.30 with crossterm 0.29 backends from that crate,
  mouse and keyboard, tabs Session / Permissions / Settings with
  capitalised labels. Status is always a word plus a colour (green
  Up, yellow Starting/Waiting/Off, red Down). The screen redraws only
  when state changes (a dirty flag cleared after each draw, events
  and status polled on a 50 ms loop). Control characters from log or
  tunnel output render as `?`, never raw.
- Studio supervisor (`studio_supervisor.rs`): the bridge now reads a
  shared `RwLock<Option<client>>` instead of a fixed connection. The
  supervisor spawns Studio MCP, publishes the client, polls
  `is_closed()` every 500 ms, and on close or spawn failure marks
  Studio Down with the enable hint and waits for a manual Retry. No
  auto-retry: the user turns on Enable Studio as MCP server first.
  The app, HTTP server and tunnel keep running while Studio is down.
  The hint says press Retry in StudioLeash and never says restart;
  a startup spawn failure is no longer fatal.
- Hung calls: `tools/call` and `tools/list` run under a timeout
  (default 90 s, `--tool-timeout-secs` overrides, the tests use 1 s).
  On timeout the future is dropped, the one-call semaphore permit
  drops with it, and the caller gets a clear tool-level error saying
  Studio did not answer in time and to retry. The overlapping-call
  rejection is unchanged.
- One instance: a named Windows mutex (`StudioLeash`), a lock file
  elsewhere. The OS releases both on crash. Tests set
  `STUDIOLEASH_INSTANCE_NAME` so parallel test processes do not
  collide; real launches leave it unset. The integration test spawns
  a second process with the same name and expects rejection.
- Job Object (`job.rs`): on Windows the process puts itself in a job
  with kill-on-close, held for the whole run; children (Studio MCP,
  cloudflared) also get kill-on-drop and the hidden-window creation
  flag. If job creation or assignment fails (for example the process
  already sits in a job that forbids nesting), the app warns in the
  log or console and continues with kill-on-drop only, rather than
  refusing to start.
- cloudflared lookup (`tunnel.rs`): explicit `--cloudflared-command`,
  then the saved path in the AppData data folder, then PATH, then
  usual install folders. PATH entries must be absolute and not the
  current folder, so the current folder is never searched. The
  first candidate that passes `--version` wins. Install downloads
  `cloudflared-windows-amd64.exe` from the official Cloudflare
  GitHub latest release into the AppData data folder with ureq
  (blocking, on a blocking thread), verifies it, and saves the path.
  Locate verifies the entered path the same way.
- Tunnel supervisor: runs `cloudflared tunnel --url http://127.0.0.1:<port>`
  as a hidden child, parses the quick tunnel URL from its output,
  and restarts it after it dies. The URL is stored only for
  clipboard copies: tunnel output lines are sanitized before the
  log, the TUI never renders the URL, and the changed-URL alert
  popup text contains no URL. On every URL change (including the
  first) a "new URL" message with the URL is copied to the clipboard.
  The public URL is probed every 30 s; any HTTP answer counts as up
  (our server answers 401/404 at the root), a transport failure
  restarts the tunnel. The HTTP server and token never restart with
  the tunnel, so an admitted agent keeps its session across a tunnel
  change (admission itself is phase 3).
- Copy Invite (phase 2 form): copies the tunnel URL plus the phase 1
  bearer token to the clipboard. Phase 3 replaces the bearer token
  with join/session keys; the token must not survive as a back door.
  Kick is a log line saying admission arrives in phase 3.
- Console mode: `--no-tui` (also automatic when stdin/stdout is not
  a terminal) keeps the phase 1 contract: it prints the listening
  URL and bearer token, Ctrl-C stops it, and tunnel warnings print
  instead of popping up. In TUI mode tracing to stderr is not
  initialised, since it would corrupt the alternate screen; status
  and log lines go through the log channel. Tool-call tracing in
  TUI mode is therefore silent until phase 4 wires the log view.
- Dependencies added: ratatui 0.30, crossterm 0.29, arboard 3
  (clipboard), ureq 3 (install download and URL probe; the `json`
  feature is not enabled, the release body is read as text and
  parsed with the serde_json already in the tree; ureq uses
  rustls-no-provider plus an explicit ring provider instead of the
  default aws-lc provider, whose native build needs tools the
  Windows CI image is not guaranteed to have), windows-sys 0.101
  on Windows only (Job Object, mutex). Cargo.lock updated.
- Failures this phase:
  - Local sandbox builds are very slow (2 GB RAM): a unit test build
    took about 36 minutes even at 2 jobs with debug info off, after
    an earlier 1-job attempt was abandoned. `cargo check` and
    `cargo clippy` are minutes-fast and were the local compile gate;
    full test and link verification rests on CI, as in phase 1.
  - ureq 3 `Body` is not `std::io::Read` and has no `read_json`
    without the `json` feature. Fixed with `read_to_string` for the
    release JSON and `body_mut().as_reader()` for the download copy.
  - crossterm 0.29 `KeyEvent` has `is_press()`, not `is_key_press()`
    (the ratatui re-export used in a throwaway check differs).
  - Several edits to `main.rs` issued in parallel garbled lines
    (a dropped argument, a merged line, a cut string). The file was
    repaired and then verified clean by fmt, check and clippy, and
    edits to one file are now done strictly one at a time.
  - Integration tests raced the async Studio connect: the HTTP
    server answers before the first spawn handshake finishes, so
    immediate tool calls got the Studio-down hint. That is the
    specified down behaviour, so the harness now polls tools/list
    until the fake Studio answers instead of slowing startup by
    awaiting the first connection before serving.
  - The non-Windows lock file survives a killed process, unlike
    the Windows mutex. On Linux the lock file stores the PID and a
    dead PID lock is reclaimed on the next acquire; Windows is the
    real target and needs none of this. The timeout error text uses
    the configured timeout value, not a hardcoded 90.
  - The first tunnel supervisor draft could spin on a closed output
    channel and starve `child.wait()`. Fixed by killing and reaping
    the child when both pipes close, which also falls into the
    restart path.
  - First CI run (53080312313) failed at clippy on Windows-only
    code the Linux sandbox cannot compile: `CreateJobObjectW` and
    `CreateMutexW` need the windows-sys `Win32_Security` feature,
    a path import was unused on Windows, and `CommandExt` imports
    are now shadowed by the inherent `creation_flags` on current
    stable. Fixed all five; signatures had been verified against
    the windows-sys 0.101 source, but feature gating was missed.

- CI verified on Windows: run 53080516787 passed every step (fmt,
  clippy, tests, release build, artifact upload) on commit
  b7178c4. The ring TLS provider built cleanly with MSVC through
  the cc crate, with no aws-lc native build.

## Phase 2 fixes (owner review round)

- Job handle (`job.rs`): `JobGuard` no longer closes the job handle
  on drop. This process is a member of the kill-on-close job, so
  closing the last handle while running terminated the app itself
  before main could print deferred errors. The handle now stays
  open until process exit; the OS closes it then, the job closes,
  and the children are killed. Error paths in `create` still close
  the handle before the process joins the job, which is safe. The
  unit test drops a created guard immediately: on Windows a
  regression would kill the test process outright.
- Tunnel probe (`tunnel.rs`): a probe now counts as up only for
  our own server's unauthenticated fingerprint (401, `Bearer`
  challenge, body `Unauthorized` from `auth::require_bearer`, the
  exact response at `/mcp` with no credentials). The phase 2 probe
  counted any HTTP status as up, including Cloudflare 5xx pages
  served for a dead tunnel, which hid real outages. Probe logic
  is split into a pure `response_is_ours` so the fingerprint is
  unit tested without a tunnel.
- Probe tolerance and HTTP timeouts: one failed probe no longer
  restarts the tunnel. `ProbeTracker` needs 3 consecutive failures
  (a success resets the count; the count also resets on URL up and
  on tunnel restart) before the supervisor kills and restarts
  cloudflared. All ureq requests now run on agents with a global
  timeout: 10 seconds for probes, 30 seconds for the GitHub
  release lookup, 300 seconds for the binary download (a global
  budget, not a per-read one, because the download is one file).
- Stored URL clearing: `mark_tunnel_not_up` sets the phase and
  `url = None` together, and is used for Starting, spawn failure
  (Down or Missing), probe-triggered restart, and child exit. The
  phase 2 code left the old URL in `status.url` while Down, so
  Copy Invite could copy a dead URL. Intermediate probe failures
  (1 or 2 of 3) keep the URL, since the tunnel is still treated
  as up during the tolerance window.
- First URL: the clipboard "URL changed" message and its log line
  now fire only on a real change (`is_real_url_change`: a previous
  URL exists and differs). Phase 2 compared against `None` and
  fired on the first URL too. The first URL logs "Tunnel up."
  with no clipboard copy. The TUI alert already required a
  previous URL.
- Timeout wording (`bridge.rs`): timing out drops our waiting
  future, but the request was already sent to Studio and Studio
  may still run it to completion. The message no longer says the
  call was not completed. It says the call may still be running
  in Studio, may already or still take effect, and that the agent
  must check in Studio whether it happened before retrying.
- Phase 4 warning recorded in `handoff.md`: Ask wait (60s) plus
  the 90s call limit exceeds Cloudflare's roughly 100s request
  limit, so phase 4 must budget approval wait and call time
  together against the tunnel limit.

- CI verified on Windows: run 53133132190 passed every step (fmt,
  clippy, tests, release build, artifact upload) on commit
  eac8aa4. That includes the job guard test dropping a live guard
  on Windows and surviving, which the old CloseHandle-on-drop
  would have terminated.

## Phase 3

- `auth.rs` and the phase 1 `BearerToken` are deleted, not kept
  beside the new flow. The replacement is `admission.rs`: a join
  key and a session key, both 32 random bytes hex, redacted in
  Debug, compared in constant time, generated fresh at launch and
  rotated on kick. Nothing from phase 1 can call `/mcp` any more:
  the old token has no equivalent key left to match.
- Register contract: `POST /register` with the join key in the
  Authorization Bearer header and a JSON body `{"name": "..."}`.
  The request itself waits as the one pending registration until
  the user decides or the deadline passes. Accept answers 200
  with the session key in that response; deny and timeout answer
  403 denied; a bad join key 401; a second pending request 409;
  registration while admitted 403 closed. Status codes were
  chosen so a curl agent can tell the cases apart from the body
  alone. The session key is only ever sent in that one response
  and held in memory: never logged, never put in the invite, never
  shown on screen.
- One pending registration is enforced inside the admission lock:
  the join key check, the admitted check, the pending check and
  the pending insert happen in a single lock acquisition in
  `begin_register`, so two racing requests cannot both pend.
  Accept and deny take the pending entry out under the same lock
  and send the decision while holding it, which makes the
  decision-versus-timeout race decidable: whoever takes the
  pending entry first wins, and the loser sees either nothing
  pending or the buffered decision.
- The 60 second self-deny has two halves. The register handler
  waits with a timeout and expires its pending entry. The pending
  entry also carries the deadline in admission state, swept
  lazily by snapshot, begin, decide and kick, because a handler
  whose connection died owns no timer any more. The TUI polls
  snapshot every 50 ms and the console watcher every 100 ms, so
  an abandoned pending request frees the seat at the deadline
  either way. If the deadline sweep closes the receiver first,
  the handler tells timeout from cancellation by whether its own
  wait (started just before begin) has reached the timeout. The
  timeout is configurable with `--register-timeout-secs`
  (default 60, asserted in the config tests) so the timeout path
  is testable in a second; that flag only changes how long the
  user has to decide, never the decision.
- Accepting a request whose handler is already gone admits
  nobody. `decide` sends the accepted session key to the waiting
  receiver first and only records an admitted agent when the send
  succeeds. A dropped receiver means the client disconnected and
  can never receive the key, so the outcome is a denial and the
  seat stays free. This came out of reviewing the tunnel-dies-
  mid-register case: without it, a disconnected request could
  leave a session admitted to nobody until a manual kick.
- No auto-accept exists in any build. There is no flag, no
  environment shortcut, and no console shortcut: config tests
  assert the obvious flag names stay unknown arguments, debug
  builds included. Console mode instead takes typed `accept`,
  `deny` and `kick` lines, which is the console counterpart of
  the TUI popup and button, with the same one-decision-per-request
  rule. Integration tests drive those typed lines exactly as a
  person at a console would, and the TUI path is covered by app
  unit tests for the popup and its keys.
- Agent names are validated as hostile input, not sanitized into
  acceptance: over 64 characters, empty after trimming, or any
  control character anywhere (including at the ends, before
  trimming) is rejected with 400 and creates no pending request.
  The trimmed name is what the seat stores. Rendering sanitizes
  again (`sanitize_for_terminal`) in the popup, the status line,
  and console lines, so a name can never reach the terminal raw
  even if validation changes later.
- The tunnel probe fingerprint is preserved on purpose, ahead of
  the admission change: `admission::unauthorized_response` is the
  exact former `require_bearer` rejection (401, Bearer challenge,
  body "Unauthorized"), and `/mcp` uses it for every request
  without the session key, join key included. The phase 2 probe
  test against the fake server still passes unchanged in what it
  asserts. Changing auth anywhere else must not touch this
  response.
- Invite text is built by one function, `admission::invite_text`,
  used by Copy Invite, kick, the tunnel supervisor, and console
  mode, so the copied text and the tested text cannot drift
  apart. The curl examples are single lines with the real URL and
  join key filled in and `<session-key>` / `<tool-name>`
  placeholders for values that do not exist yet. An integration
  test extracts those exact lines from the generated invite,
  runs the register line as a real curl child process, accepts
  at the console, then runs the initialize, tools/list and
  tools/call lines with only the two documented placeholders
  replaced. The tools/call example uses an empty arguments object
  and tells the agent to take the name and arguments from
  tools/list, because tool definitions are never hardcoded here,
  invite examples included.
- First tunnel URL copies the invite automatically, from inside
  the tunnel supervisor, which is the one place that sees every
  new URL in both TUI and console mode. While the seat is waiting
  the clipboard gets the full invite for that URL; while an agent
  is pending or admitted it gets the URL message instead (with
  "keep your session key", and the word "changed" only on a real
  change), because that agent does not register again. The TUI
  alert popup on a real change is unchanged and now sits on top
  of the same clipboard rule. Copy Invite and kick build their
  invite through `invite_for_copy` in main: tunnel URL when up,
  local URL only when there is no tunnel at all, and a logged
  reason with nothing copied while admitted or pending.
- Kick always rotates, even with nobody admitted: it voids the
  session key, cancels any pending request (the waiting curl gets
  a denial), replaces the join key, and copies a new invite where
  a URL exists to put in it. If generating the replacement join
  key fails, registration closes (join key None) rather than
  falling back to the old key.
- Console mode prints the join key and a local invite at startup,
  and prints the new join key line after a typed kick. That is
  the phase 1 console contract carried over (the local user at
  the console is the operator), and it is the only place a key is
  printed. TUI mode never prints or shows a key.
- Failures this phase:
  - The first compile found two errors: a literal `{}` in the
    invite initialize example was read as a format placeholder,
    and `bearer_token` was passed to `and_then` with the wrong
    signature. Both fixed before any test ran.
  - One bulk edit to `main.rs` failed its count assertion and
    wrote nothing, because the install and locate tunnel spawns
    use different indentation than the first guess. The file was
    verified unchanged by that script (all replacements happen
    before the single write at the end) and redone with the exact
    text from the file.
  - Local full test builds in this sandbox are slower than in
    phase 2: after about 20 minutes the debug test binaries were
    still linking under memory pressure (two rustc and lld
    processes against 2 GB), with `cargo check` and clippy long
    since green. The local cargo test run was stopped and full
    verification left to CI, per the phase 1 and 2 precedent. A
    linker orphan from the stopped build sat in uninterruptible
    disk wait on the sandbox filesystem; it writes only into the
    ignored target directory.
  - The sandbox rustc is 1.85.1, too old for the crate MSRV, as
    in phase 1. A rustup stable toolchain (1.101.0 at the time of
    writing) was installed outside the repo for local check,
    clippy and fmt, with rustfmt and clippy components added.
    That is a sandbox change, not a repo change. CI uses the
    Windows runner stable toolchain as before.
  - First CI run (53143377640) passed fmt and clippy on Windows
    and failed one unit test: the invite payload test asserted
    every curl payload carried `jsonrpc` "2.0", but the register
    payload is `{"name": "my-agent"}` by design. The assertion
    now checks the name on the register line and `jsonrpc` only
    on the three MCP lines. No product code changed for this fix.

- CI verified on Windows: run 53143605922 passed every step
  (fmt, clippy, 48 unit tests, 12 integration tests, release
  build, artifact upload) on commit f8136d2. That includes the
  invite curl examples executed exactly as written against the
  fake server on Windows, the typed console accept and deny
  commands, the kick test over a real spawned process, and the
  tunnel probe fingerprint test against the new session auth.

## Phase 4: permissions, approvals, log detail view

- Rules are one small JSON document, `permissions.json` in the data
  folder: `{"version":1,"rules":{"tool":"allow|ask|deny"}}`. Strict
  parse. A wrong version, a non-string value, an unknown rule word, a
  tool name that fails the same hostile-input check as an agent name,
  or broken JSON makes the whole file corrupt, and a corrupt file is
  copied to `permissions.json.corrupt` before anything can overwrite
  it. Missing, unreadable, or corrupt means Ask for every tool. A save
  that fails also leaves every stored Allow as Ask in `effective()`,
  so a rule the app cannot keep never takes effect.
- Tools come from `tools/list` only. Every name Studio sends is
  registered at Ask the first time it is seen and the file is saved.
  Nothing about any particular tool is hardcoded, so a tool Studio
  adds later is a new Ask rule, not a silent allow.
- The permission check sits in `Bridge::call_tool`, before the gate.
  Deny answers without contacting Studio and without holding the call
  slot. Ask waits, then runs the same `CallToolRequestParams` that the
  popup described: the popup gets a sanitized text copy and the
  original request is moved into `call_tool_once` untouched, so what
  runs is what was shown.
- One waiting approval at a time, matching the one-tool-call-at-a-time
  rule. A second Ask while one is waiting is rejected and says the
  call was not sent to Studio. `ApprovalQueue` holds only the pending
  entry; outcomes reach the popup and the log through Bridge records,
  so there is no second collection to fall out of sync.
- The half second input grace period lives in
  `ApprovalQueue::decide_at`, not in the key handlers, because the TUI
  and the console both decide approvals and one rule in the queue
  cannot be bypassed by the other path. `App::approval_ignoring_input`
  mirrors it so the UI does not flash "ignored".
- Kick cancels a waiting approval (`ApprovalQueue::cancel_all`) before
  voiding keys, in the TUI and in console mode. A late Allow then finds
  nothing to approve and prints or shows that no call is waiting.
- `ApprovalWaitGuard` cancels the waiting approval when the request
  future is dropped, which is what happens when the agent's connection
  goes away mid-wait. Without it a killed curl left an approval that
  could still be allowed later and run for an agent that was gone. The
  guard also cancels on `context.ct.cancelled()`.
- One deadline per Ask call: `TUNNEL_REQUEST_BUDGET` (90 seconds)
  covers the approval wait and the Studio call together, under
  Cloudflare's roughly 100 second request limit. `ASK_TIMEOUT_CAP` is
  60 seconds and is applied once, in `approval::planned_ask`, so the
  config value, the CLI flag, and the future Settings tab all get the
  same cap. The wait ends at the ask timeout or the request deadline,
  whichever is sooner. An approved call that runs out of budget reports
  that the call was already sent and may still take effect, rather than
  claiming it did not run.
- The deadline race and the cancel race both resolve inside the queue:
  `expire(id)` and `cancel_if(id)` return false if a decision already
  landed, and the buffered outcome is read from the receiver, so the
  three possible outcomes cannot overwrite each other.
- Log history is capped twice, by entry count (500) and by characters
  (512 KB), and call records are capped at 200. Both drop the oldest.
  A session left open all day cannot grow memory through the log.
- Image, audio, and binary resource blocks become a placeholder line in
  `log_view` and that placeholder is what Copy copies. Raw base64 is
  never rendered, never logged, and never copied.
- Text safety is one function, `markup::is_unsafe_char`: C0 controls,
  DEL, C1 controls, zero width characters, and bidirectional formatting
  characters are all unsafe and become a visible `?` in every display
  path, including the detail view and console output. Agent name
  validation uses the same predicate, so a name that could reorder or
  hide text on screen is rejected at registration rather than
  sanitized. The highlighter runs after sanitizing, so no token can
  carry an unsafe character to the terminal.
- The Luau highlighter is hand written, about 200 lines, and covers
  keywords, quoted strings, long `[[ ]]` strings with level brackets,
  line comments, long comments, numbers, and Roblox globals. It is a
  tokenizer that never panics on unterminated input: the rest of the
  text becomes the string or comment token. A highlighting library
  would have been larger than the feature.
- The log window is computed from the height actually drawn, and the
  mouse hit test uses that window (`App::log_window_start`). The first
  version guessed a fixed 12 line lookback and clicked a different line
  than the one on screen.
- Console mode gains `allow` and `denycall` so the approval path is
  testable without a terminal. No new shortcut was added: a waiting
  approval still needs a typed or keyed decision in every build.

### Failures this phase

- A long bracket test failed and caught a real lexer bug: the opener
  scanned for `[` then `=` then `]` instead of `=` then `[`, so
  `[[x]]` was not recognized as a long string.
- The approval wait first had its grace period in the console and the
  TUI key handler separately, which is two rules that can drift. Moved
  into the queue.
- Integration tests that had nothing to do with permissions started
  hanging once Ask existed, because a tool with no allow rule blocks
  the HTTP response. Tests that expect an immediate result now plant an
  allow rule at startup, and the two that use an unknown tool (`nope`)
  go through the approval flow.
- A wrong-looking unit test expectation in `markup` hid the lexer bug
  for one iteration because the test had been written to match the
  buggy output. The expectation was corrected against the language
  rule, not against the code.
- The first `wait_for_stdout` rewrite used a cursor local to the call,
  so a second wait in the same test re-matched lines already consumed
  and four tests failed every run on duplicate `wants to join` matches.
  The cursor is per-server state now.
- Intermittent flake: about three runs in ten failed with one test
  timing out after 45 seconds waiting for a console line, while the
  server's own stderr showed the registration pending and repeating.
  Temporary `eprintln` diagnostics in the watcher and the log task
  proved the line was never sent, not lost: the console watcher seeded
  its "previous" seat from `admission.snapshot()` at spawn, so a
  registration that arrived before the task's first poll was taken as
  already announced and the `wants to join` line never printed. The
  watcher now starts from `AgentSeat::Waiting`. This was a phase 3 bug
  that grew easier to hit as the tests got faster. Verified with ten
  consecutive integration runs and five consecutive full runs, all
  green, and the diagnostics were removed.
- A panic inside an integration test's spawned HTTP thread left the
  test thread blocked in a receive with no timeout, which blocked the
  harness and looked like the same console timeout. Replies now go
  through `receive_reply`, which panics with a label.
- Unrelated, in the test plumbing: `MAX_CONCURRENT_SERVERS = 4` alone
  did not fix the flake, but it did keep peak memory down in this 2 GB
  sandbox, and the per-server line window with a 4096 line cap stops a
  burst of lines from growing without limit.
- Raised two tight timings in the integration tests that lost races on
  this two core machine: the registration timeout test and the tool
  timeout test both use two seconds now instead of one.

### CI verified on Windows

- Run 53164678963 on commit 61cd3b5 passed every step on
  windows-latest: fmt, clippy with `-D warnings`, all 105 unit tests,
  all 18 integration tests, the release build, and the artifact
  upload. That includes the permission rule tests, the ask, allow,
  deny, timeout and kick-cancel integration tests, the corrupt rules
  file test, the rules persistence test across a restart, and the
  rejection of invisible and bidirectional characters in a
  registration name.

## Phase 4 follow up: the review fixes

The owner reviewed phase 4 and asked for five fixes. All five are in.

- Detail lines are structured now: `DetailLine { text, luau }`. A
  string argument is expanded into the lines it really is, and a value
  that looks like Luau is marked so both the approval popup and the
  log detail view draw it with `markup::highlight_luau`. Before this,
  `highlighted_argument_lines` was only called by a test and the popup
  showed an `execute_luau` script as one JSON string with `\n` in it.
  JSON escaping of the script is gone: the code is shown as code, and
  Copy copies the same expanded lines.
- The detail view wraps its own text row by row (`DetailView::body`)
  instead of letting the widget wrap, so a scroll of one moves one
  screen row and text that wraps past the popup height is reachable.
  Wheel, PageUp, PageDown, Home and End all work, the title says
  `(more above)` and the bottom border says `more below` while rows are
  hidden, and `DetailView::saw_end` gates Allow: the key does nothing
  until the last row has been on screen, and the footer says so. A
  countdown tick rebuilds the view but carries the scroll and the
  `saw_end` state over, so a tick neither jumps to the top nor locks
  Allow again. Scrolling is not a decision, so the wheel works during
  the input grace period; keys that decide do not.
- `cap_result_lines` is applied in `Bridge::record`, the one place a
  call record is made, so stored results are capped. It is not applied
  to approval text: `describe_request` describes the whole request, and
  a test describes a 4000 line script and checks every line is there.
- The Permissions tab scrolls. `permission_window_start` and
  `permission_visible_rows` are set by the render, the window follows
  the selection, the title reads `Tools 1-18 of 40` when rows are out of
  view, PageUp and PageDown move a screen and the wheel scrolls without
  moving the selection. A mouse click now maps through the window, so it
  picks the tool the row actually shows. Before this, a click ignored
  the window and a tool past the window height could not be selected.
- New integration test `a_client_that_disconnects_while_approval_waits_never_runs_when_allowed`:
  the agent sends an Ask call, drops its socket while the approval is
  still waiting, and then the console types `allow`. It checks the
  console prints the cancellation, the late `allow` says no tool call is
  waiting, a later call still works, and no sleep line ever appears in
  the log. It was verified against a deliberately broken build (wait
  guard and `context.ct.cancelled()` both removed) and failed there after
  the 45 second console wait, so the test can tell the difference.
- Added `unicode-width` as a direct dependency for display width in the
  wrapping. It was already in the tree through ratatui, so there is
  nothing new to download or audit.
- A drawing detail worth knowing for future tests: `TestBackend::buffer()`
  only shows styles when the `underline-color` feature of ratatui is on,
  which the test build enables, so the new tests check highlighted cells
  and colors through the real `Terminal::draw` path.

### Failures this follow up

- The grace period test broke as soon as Allow was gated on `saw_end`:
  it pressed `a` without ever drawing the popup, so nothing had been on
  screen. Fixed by drawing once before pressing the key, which is what
  the real loop does.
- The mouse wheel did nothing while a detail popup was open, because
  `on_mouse` returned early for any popup. Scrolling now works for
  popups and still cannot approve anything.
- The first `arguments_detail_lines` rewrite kept a leftover helper and
  an unused binding; the shape was rewritten properly rather than
  patched, and clippy caught the needless borrow in the new tests.

### CI verified on Windows after the review fixes

- Run 53194853740 on commit c307a1e passed every step on
  windows-latest: fmt, clippy with `-D warnings`, 113 unit tests, 19
  integration tests, the release build, and the artifact upload. That
  includes the new render path tests for highlighted Luau lines, row
  scrolling, the Allow gate, the permission list scrolling, the stored
  result cap, and the integration test where a client disconnects while
  an approval waits.

## Phase 5: settings, updater, release workflow

### Luau detail view (fix before phase 5)

- A run of Luau-marked lines in a detail view is now lexed as one block,
  not line by line. `DetailView` joins the run, calls
  `markup::highlight_luau` once, and splits the result back into rows.
  Long strings and long comments that span lines stay what they are, and
  `--]] code` after a closing long bracket shows the code, not a comment.
- `CallRecord.arguments` became `Vec<DetailLine>`, so the Luau marking is
  decided once, for the whole argument value, when the record is made.
- Why: per-line lexing got both cases wrong, and the owner reported it.

### Settings and updater decisions

- Settings live in `settings.json` in the data folder. Unknown or wrong
  fields fall back to defaults. A corrupt file gives defaults with a note
  on the Settings tab. Saves go through a temp file and a rename.
- Defaults: Auto Update off, Save Logs To File off, Copy Invite On Start
  on, Ask Timeout 60 seconds (choices 15, 30, 45, 60). The ask timeout
  applies at the next start, and a `--ask-timeout-secs` value given on the
  command line wins for that run.
- First launch asks once (Y turns on startup checks, N leaves them off).
  Updates are checked only at startup, when auto update is on, and from
  Check For Updates. Nothing runs on a timer.
- Checks use `releases/latest` from the GitHub API and also ignore any
  draft or pre-release in the response. Tags with a `-` suffix are
  published as pre-releases by the workflow, so the updater never offers
  them. A release without `StudioLeash.exe` and `StudioLeash.exe.sha256`
  from this repository is an error, not an update.
- Install order: download the exe and its SHA-256 into memory, verify,
  then write `StudioLeash.exe.new` beside the running exe. Only after that
  the swap runs: the running exe is renamed to `StudioLeash.exe.old`, the
  new file is renamed into place, and a failed second rename puts the old
  exe back. A failed download or checksum therefore never touches the exe
  on disk. No signature check, as the spec says. The SHA-256 only guards
  against a broken or swapped download.
- Why a rename: Windows lets a running exe be renamed but not overwritten.
- Old process to new process: the new exe is started with
  `--update-wait-pid <old pid>`. It waits up to 60 seconds for that pid to
  exit, which releases the one-instance mutex and the job, then retries
  the lock for up to 10 seconds, then deletes `.old`.
- Kill-on-close job: the new exe is created with
  `CREATE_BREAKAWAY_FROM_JOB`. That needs `JOB_OBJECT_LIMIT_BREAKAWAY_OK`
  on our job, which is now set. Breakaway is used only for the updated
  exe. Studio and cloudflared are still created without the flag, so they
  still die with the job. If the job refuses the breakaway, the new exe
  starts without the flag.
- Live session warning: a live session means an admitted agent. Installing
  with one shows a popup ("End the live session?") before anything is
  downloaded. Declining leaves the update waiting on the Settings row.
- Copy Invite On Start only gates the first tunnel URL copy. A URL change
  is still copied, because that is the alert the spec asks for.
- Why `tunnel::http_agent` and `ensure_tls_provider` became `pub`: the
  updater reuses the same bounded ureq agent and the ring provider, so it
  has the same timeouts and no second TLS setup.
- Dependencies: `semver` and `sha2` are now direct dependencies. Both were
  already in `Cargo.lock` through other crates, so the lock change is only
  the two root entries.
- Job object: the breakaway flag is a small loosening. It only lets a
  process that is created with the explicit flag leave the job. Nothing
  else in StudioLeash does that.

### Saved logs

- "Save Logs To File" writes `studioleash.log` in the data folder. It is
  TUI-only. Console mode does not write a saved log, because it has no
  Settings tab.
- Every line is redacted before it is written: the current join key (as
  an exact value), any 64-character hex run (the key format), any `http`
  or `https` URL, and any host under `trycloudflare.com`. Those are
  replaced by `[key removed]` or `[url removed]`. The tunnel URL is never
  put in the log queue in the first place; the redactor is the second
  guard.
- Why: the owner asked that saved logs never hold a key or the URL. A
  pattern guard is needed because the session key is not exposed to the
  TUI, and a call's arguments can contain anything.

### Failures and corrections this phase

- Run 53204847159 on commit 53e9632 (the Luau fix) failed the fmt step.
  The commit was made before `cargo fmt --all`. Fixed by formatting in
  the next commit. Rule kept: run `cargo fmt --all` and clippy before every
  commit, not only before the push.
- The first commit attempt failed because git had no author identity in
  this sandbox. The repo-local identity was set to the author of the
  previous commits (no global config was changed).
- The Windows target cannot be checked on this Linux sandbox, because
  `ring` needs an MSVC C compiler. The Windows-only code (job breakaway,
  pid wait, rename swap, `OpenProcess`) compiles only in the CI Windows
  job, and that is where it was verified.

### Release workflow test

- `.github/workflows/release.yml` runs on `v*` tags. It checks that the tag
  base matches `Cargo.toml`, runs the tests, builds release, copies the exe
  to `StudioLeash.exe`, writes `StudioLeash.exe.sha256`, re-checks the hash,
  and publishes with `gh release create`. A tag with a `-` gets `--prerelease`.
- Test: tag `v0.1.0-test.1` on `abcf865`. CI run 53207986727 passed, and
  release run 53207986740 passed. The release was a pre-release with both
  assets. The downloaded exe hashed to the value in the checksum file
  (`0c46677a...2179`, 10163200 bytes).
- Cleanup: the release was deleted (HTTP 204), and the tag was deleted on
  the remote and locally. Both now return 404. No real version tag exists.
  The owner decides when the first real tag is pushed.

## Phase 6: red team

Findings live in `agents/redteam.md` (RT-01 to RT-18), written up
with severity, reproduction, and impact. No fixes were made this
phase except the instructed `launch_new` change below. Fixing is
phase 7, in the order RT-01, RT-02, RT-03, RT-04, RT-05, then the
rest.

### Method decisions

- Tested only a local Linux debug build (plus one local release
  build, see RT-01) against `fake_studio_mcp` and fake `cloudflared`
  scripts. No real Roblox Studio, no real tunnel, no Windows
  machine. Windows-only code is code-read only this phase.
- Read the Roblox Studio MCP docs page in full and fetched the rmcp
  repository page before drawing protocol conclusions, per
  `AGENTS.md`. The docs confirm Studio MCP is a local stdio server
  with a dynamic tool list, and that real tool calls carry a
  `studio_id` argument. Our fake ignores `studio_id`; bridge
  passthrough of arguments is unchanged by that.
- Test groups: auth and admission, lookalike names and protocol
  oddities, body sizes and admission abuse, approval display and
  kick paths, env vars and planted files, cloudflared discovery,
  hostile fake Studio, TUI under a pty with a fake tunnel, routing
  matrix, shutdown and child survival. Two early Accept/Content-Type
  cases were flawed (the harness helper always sent a default
  `Accept`, so one case sent duplicates and the other never reached
  the Content-Type check). They were rerun with raw single-header
  requests and only the rerun results are reported.

### The one fix made

- `launch_new` (`src/updater.rs`) now starts the updated exe with
  `CREATE_NEW_CONSOLE`, combined with `CREATE_BREAKAWAY_FROM_JOB`
  first and alone as fallback. The owner instructed this before the
  red team started: the updated exe previously shared the old
  console and died when it closed. The code is Windows-only and
  cannot compile on the Linux sandbox; CI on windows-latest is the
  verification. The plain-spawn fallback for non-Windows is
  unchanged.

### Judgement calls recorded with the findings

- RT-01 is rated High (local process required) because
  `STUDIOLEASH_INSTANCE_NAME` has no debug-only gate and was
  confirmed working in a locally built release binary: a second
  instance runs alongside the first. `STUDIOLEASH_DATA_DIR` is the
  same pattern. Both exist for parallel tests. Phase 7 should gate
  them out of release builds or otherwise take the decision
  explicitly; this phase only records that they ship.
- RT-04 (timeout frees the one-call gate) is rated on effect, not
  intent: the timeout message honestly says the call may still be
  running, and an existing integration test is named for freeing
  the gate. Against the master promise ("one tool call at a time,
  overlapping calls rejected") the overlap inside Studio is real,
  so it is a finding. Fixing it means deciding what a hung call
  holds and for how long, which is a phase 7 design call.
- RT-05 (kick does not stop a running approved call) is the same
  shape: kick cancels waiting approvals and voids future auth,
  both confirmed working. It cannot reach into an in-flight
  upstream call today.
- RT-02: the saved-log leak is the session key in embedded forms
  (`x<key>y`, `key=<key>`, quoted JSON) and non-prefixed local
  URLs. The join key does not leak into the saved log because it
  is passed as an exact secret; the session key cannot be, as the
  TUI path does not hold it. That asymmetry is the design gap.
- RT-03: the bridge runs exactly the request that was approved;
  the defect is rendering. `arguments_detail_lines` inserts raw
  strings and keys into a JSON-like frame with no escaping, and
  the approval shows the sanitized tool name while the raw name
  executes. Display integrity is the operator's safeguard, so
  this is Medium even though no bypass exists.
- RT-11 fails toward Ask in every observed outcome (a sanitized
  collision cannot land on a plain trusted name, because
  sanitizing replaces with `?` instead of deleting). It is still
  a finding because Deny stops working for such tools and one
  overlong Studio tool name bricks the whole rules file on the
  next start.
- RT-13 (updater URL shapes, checksum first-line, missing
  draft/prerelease fields) is hardening, not a proven exploit:
  the host is really `github.com` in the accepted odd shapes, and
  the checksum binds exe to release over TLS. Noted for phase 7
  alongside RT-08's cloudflared installer, which has no integrity
  check at all beyond the weak `--version` test.

### Failures and corrections this phase

- The first red-team harness launch raced server startup and
  crashed reading the join key before it printed. Fixed by waiting
  for the `Join key:` line. Two script bugs of the same kind (a
  bad keyword argument, a socket send that broke on huge bodies)
  were fixed and rerun; no results from the crashed runs are
  reported.
- Group H (TUI) could not read back the clipboard invite under
  Xvfb with an arboard helper, even though the app logged
  "Invite copied to clipboard". Clipboard-dependent checks from
  that run with empty key strings were discarded. The follow-up
  run recovered the join key by scanning the test process's own
  memory (test setup only, never shipped) and re-ran admission,
  approval, and saved-log checks for real. RT-18 is therefore
  code-read only and says so.
- The release build for the RT-01 check took several minutes on
  this 2-core sandbox; debug builds needed
  `CARGO_PROFILE_DEV_DEBUG=0` to link without timing out. Local
  results: `cargo fmt --all -- --check` clean, clippy
  `--all-targets -D warnings` clean, 148 unit and 19 integration
  tests pass, release build succeeds. The system rustc (1.85.1)
  is below the crate MSRV (1.88); tests used the rustup stable
  toolchain in `~/.cargo/bin`.
- Console shutdown behaviour (RT-15) was isolated three ways:
  SIGINT with the stdin pipe held open did not exit within 70 s;
  closing stdin after SIGINT exited 0 in about 10 s; SIGTERM
  exited at once. The roughly 10 s floor matches two sequential
  5 s `finish_task` waits in `run_console`, one of them the
  approval echo task, which has no shutdown exit of its own.
- CI for the phase 6 commits: run 53285415464 on `1d8a73a` passed
  on windows-latest (fmt, clippy, tests, release build), which is
  the first compile and test of the `launch_new` console change.
  It has not been run by hand on a Windows desktop.

## Phase 7: blue team fixes

Owner decisions this phase, then the implementation choices that
followed from them. RT-18 stays intended and untouched.

### Owner decisions

- RT-04: after a tool timeout, the one-call gate stays held until
  Studio actually answers. The user gets a force release: the
  Session tab button is now Reconnect Studio (was Retry Studio,
  same `R` key), the console gains a `reconnect` command, and the
  timeout message names the button. This reverses the phase 3 and
  phase 5 behaviour where a timeout dropped the call future and
  freed the gate. The reason for the change: freeing the gate let
  the next call overlap the first inside Studio while the first
  might still take effect, which breaks the one-call-at-a-time
  promise in the case that matters most.
- RT-05: a running Studio call cannot be undone. On kick, its
  result is not sent to the kicked agent, and the app shows the
  call is still running. This narrows the older "kick stops the
  call" reading: kick stops delivery and future execution, not a
  call Studio already has.
- RT-08: verify a cloudflared download against the SHA-256 digest
  GitHub publishes for the release asset, and refuse to install
  without a match.
- Ask Timeout: changes in Settings apply to the next call
  immediately. This reverses the phase 5 "next start" behaviour.

### How the fixes work

- RT-04 and RT-05 share one mechanism. The one-call gate permit
  moves into a background task that owns the upstream call, so
  the gate is held until Studio answers even after the waiting
  handler has answered with a timeout or a kick result. A call
  activity record tracks the one running call for the Session
  tab. Reconnect Studio closes the Studio connection, the
  background call fails, and the gate frees; the supervisor then
  respawns Studio at once (a retry message while Studio is up is
  now a reconnect, not a no-op). Late finishes write their own
  log record saying the result was not sent to the agent.
- RT-05 generation watch: admission carries a session generation
  bumped by every kick. A bridge call captures it at the rules
  check and polls it during approval waits and the Studio wait; a
  mismatch ends the answer with a generic kicked message that
  carries no Studio result. Kicks while a call waits for approval
  still cancel the approval as before.
- RT-12 parameters: wrong-key replies slow after 3 consecutive
  failures (250 ms doubling to a 2 second cap, reset by a correct
  key). Two denials or registration timeouts inside 10 seconds
  put registration on a 3 second cooldown (429 with the seconds
  left). A kick clears both counters: a fresh join key is a fresh
  seat. The registration deadline runs from request start,
  including body read time.
- RT-01: the two test env vars are debug-only. The integration
  harness spawns debug builds, so tests keep working; release
  builds ignore both variables entirely.
- RT-02: the redactor is no longer per-token. It hides exact
  secrets (join key and current session key) anywhere they
  appear, any http(s) URL anywhere, bare trycloudflare hosts, and
  any hex run of 32 or more characters whole.
- RT-03: display escaping is faithful. Approval and detail views
  JSON-quote argument keys and single-line values, frame
  multi-line values behind a `| ` gutter, and encode unsafe
  characters as `\u{...}` instead of replacing them, so distinct
  names stay distinct and the shown name is the running name.
  Clipboard copy text carries the same escaped form.
- RT-06: Studio stderr is piped and drained sanitized (512
  character cap per line) into the log. Upstream error text is
  logged debug-escaped.
- RT-08: the installer streams the download through a SHA-256
  hasher and compares with the asset `digest` from the GitHub
  release JSON (`sha256:<hex>`). Missing or malformed digest
  refuses before downloading; a mismatch deletes the file and
  refuses. PATH directory checks canonicalize both sides.
- RT-15: console Ctrl-C now also flips the shared shutdown watch
  directly, and the approval echo exits on shutdown. Shutdown
  tasks already selected on the flag; the echo was the one that
  did not.
- RT-16: `--version` probes spawn the child directly, poll
  `try_wait`, and kill plus reap at the deadline. The tunnel
  supervisor puts cloudflared in its own process group on Unix
  and signals the group on shutdown paths.
- RT-17: `--update-wait-pid` is honoured only when the `.old`
  file from a swap sits beside the exe, and `.old` cleanup moved
  to after the one-instance lock is held.

### Failures and corrections this phase

- The phase 3 integration test
  `hung_tool_call_times_out_and_frees_the_gate` encoded the old
  RT-04 behaviour (next call runs right after a timeout). It was
  rewritten as `hung_tool_call_times_out_and_holds_the_gate_until_reconnect`
  for the owner-decided behaviour.
- One bridge unit test expected approval argument lines without
  the RT-03 gutter; updated to the framed form.
- Local results (Linux sandbox, rustup stable 1.101.0): fmt
  clean, clippy `-D warnings` clean, 180 unit and 20 integration
  tests pass. Windows verification is CI only, as before.
- CI for the phase 7 fix commit `568adc0`: run 53293919638
  passed on windows-latest (fmt, clippy, tests, release build).
  That is the first compile of the Windows-only paths touched
  this phase (process group calls are Unix-only; the Windows
  tunnel kill path is the existing job object plus explicit
  kill). Nothing Windows-only has run by hand on a desktop.

## Owner review fixes (after phase 7)

Seven fixes from the owner. This is not phase 8, which still
starts only on the owner's say-so.

- Update check with no releases: GitHub answers 404 for
  `releases/latest` until a release exists. That was shown as a
  failed check. `updater::check_latest` now returns an
  `UpdateCheck` outcome (`Available`, `UpToDate`, `NoReleases`)
  and the latest-release fetch reads the status instead of
  failing on it. Settings shows "no releases yet". Pure status
  handling is in `check_result`, tested with canned 404, 200 and
  500 responses; downstream download fetches still fail on error
  statuses.
- Log contents: the screen log and the saved log now hold tool
  calls, admission events and errors only. Removed every routine
  line at its source: tunnel starting/up and clipboard-copy
  successes, every routine cloudflared output line, Studio
  starting/connected, app start, invite and detail copy
  successes, rule-change successes, reconnect notices, update
  available and up-to-date notices, and cloudflared install and
  locate notices. Clipboard, rule-save, update and tunnel
  failures stay as errors. An intentional Studio reconnect no
  longer logs the close it caused. This reverses the RT-06
  decision to drain Studio stderr into the log: stderr is still
  piped and drained so the pipe cannot stall Studio, but the
  lines are now discarded; spawn and connect failures still
  reach the log through the supervisor. Tunnel probe failures
  below the restart threshold are no longer logged; the
  threshold failure and tunnel death still are. A unix test
  runs the real tunnel supervisor against a fake cloudflared
  that prints routine lines around a URL and asserts the log
  channel stays empty.
- Tab clicks: the thirds split in `on_mouse` is gone. The tab
  bar is drawn label by label (the ratatui `Tabs` widget is no
  longer used) and each label rect is recorded in
  `App::tab_areas` as drawn. A click switches tabs only on a
  label cell. The regression test clicks through the real
  render: at 100 wide the Settings label sits in the left third
  and must select Settings, while the empty bar, the gap
  between labels and the border row select nothing.
- Instructional and chatty text: removed from the UI. The
  Settings footer line, the Rules note ("Click or press..."),
  the Log title hint, detail-view scroll hints, popup
  explanations ("Press Enter to dismiss", "Enter the full
  path...") and Settings row parentheticals are gone; popup
  bodies are now the label choices only. The key bar is the one
  place keys are listed in the TUI. The owner instructed adding
  the rule to `agents/master.md`, which was done, with the
  matching UI, Cloudflared and Updates lines updated. Help
  text that explains a down state (the Studio enable hint, a
  tunnel down or missing detail) stays, per the next item.
  Console mode keeps its command list and its unknown-command
  error; it has no key bar.
- Session status: one row, `Studio: Up  Tunnel: Up  Agent:
  Waiting`, with each word coloured as before. `Studio up.` and
  `Tunnel up.` are gone, as are the other up, starting and off
  detail sentences. Detail lines follow only while Studio is
  Down, the tunnel is Down or Missing, or a call is still
  running in Studio after its wait ended. The status box is
  sized to its wrapped rows, so while all is up it is three
  rows high and the log gets the rows the old eight-row box
  held. Session button widths now follow label lengths, with
  shorter labels below 60 and 40 columns, so `Reconnect Studio
  (R)` is not cut at 80 wide.
- Cut-off text: every view checked through the real render at
  80x24, 64x20 and 48x18 (`every_view_fits_at_80x24_and_narrower`):
  Session up and down, Permissions empty and with rows,
  Settings (including a settings note), and every popup kind at
  each size. Fixes made on the way: the Permissions note box
  exists only when there is a note and is sized to its wrapped
  height, permission rows cut an overlong tool name with an
  ellipsis so the rule word always fits, the detail footer lost
  its scroll hint, and Settings scrolls with the selection on a
  short terminal instead of cutting the last lines off.
- Key bar marquee: when the footer text is wider than the bar
  it scrolls one column every 250 ms through a three-space gap
  back to the start, driven by `App::tick_marquee` from the main
  loop. When it fits it is centred and still and the offset is
  forgotten. This is the one exception to redraw-on-change,
  recorded in `master.md`. The test draws at 180 wide (static,
  ticks never advance) and at 80 wide (the tail, `Q quit`,
  scrolls into view).

### Failures and corrections this round

- The reconnect-gate integration test waited for the console
  line `Reconnecting Studio`, which the log policy removed. It
  now waits for the late record of the timed-out call, which
  is what proves the reconnect took effect.
- The approval integration test asserted the console echo
  contained `allow or denycall` instructional text. That
  assertion was removed with the text; the echo is still
  checked for the tool and its arguments.
- The narrow-size test first matched against the whole buffer,
  where the screen behind a popup interleaves with wrapped
  popup rows and the test backend's per-row quotes break
  phrases. Popup checks now extract the popup rect from the
  real buffer. One log-detail subcase first used the 80-line
  record, whose result is correctly below the fold; it uses a
  short record and the scrollable long case stays covered by
  the existing detail tests.
- Local results (Linux sandbox, rustup stable 1.101.0 in
  `~/.cargo/bin`; the sandbox default cargo 1.85.1 is below
  the crate MSRV 1.88): fmt clean, clippy `-D warnings`
  clean, 187 unit and 20 integration tests pass. Windows
  verification is CI only, as before.
- CI for the owner-review commit `03dc90c`: run 53302039593
  passed on windows-latest (fmt, clippy, tests, release
  build). Nothing Windows-only has run by hand on a desktop.
