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
