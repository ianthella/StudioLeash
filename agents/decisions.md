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
