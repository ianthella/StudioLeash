# Handoff

Phase 2 is implemented. Next is phase 3 (`agents/phases/03.md`):
admission. Read it and `decisions.md` first, especially the note
that the phase 1 bearer token must be replaced by join/session
keys and must not survive phase 3 as a back door.

## What exists now

- TUI shell (ratatui, mouse and keyboard): Session, Permissions and
  Settings tabs, capitalised labels, word-plus-colour status,
  session log, redraw only on change. Permissions and Settings are
  placeholders for phases 4 and 5. The Session tab shows Studio,
  tunnel and agent status (agent: Waiting until phase 3), Retry
  Studio, Kick (phase 3), Copy Invite and Quit. No URL on screen.
- Console mode (`--no-tui`, or automatically when there is no
  terminal) keeps the phase 1 behaviour: prints the local URL and
  bearer token, Ctrl-C quits. Tests use it.
- Passthrough bridge as phase 1: tools/list and tools/call forward
  to Studio MCP over stdio, stateless plain JSON at `/mcp` on
  127.0.0.1, dynamic tools, one call at a time. Bearer token auth
  remains from phase 1 until phase 3.
- Studio supervisor: Studio MCP is a hidden child. If Studio is
  closed or MCP is off, at startup or mid-session, the Session tab
  shows Studio Down with what to switch on (Assistant, ... menu,
  Manage MCP Servers, Enable Studio as MCP server) and Retry works
  without restarting the app. Tool calls while down return that
  hint as a tool-level error; tools/list returns it as a protocol
  error.
- Hung calls time out after 90 seconds (default), return a clear
  error, and free the one-call gate. The error says the call may
  still be running in Studio and that the agent must check whether
  it happened before retrying. `--tool-timeout-secs` changes the
  value.
- cloudflared management: lookup is explicit command, saved path,
  PATH (absolute entries only, never the current folder), then
  usual install folders; the first candidate passing `--version`
  wins. Missing in the TUI: Install (official GitHub release into
  the AppData data folder), Locate, or Quit. The tunnel supervisor
  runs the quick tunnel hidden, restarts it when it dies, probes
  the public URL every 30 seconds, never shows or logs the URL,
  copies a new-URL message to the clipboard on a real URL change
  (not for the first URL), and alerts on screen. A probe counts as
  up only when our own server answers (401, Bearer challenge,
  "Unauthorized" body); Cloudflare 5xx pages count as down. Three
  failed probes in a row restart the tunnel, and every HTTP
  request here has a timeout (probe 10 seconds). The stored URL is
  cleared whenever the tunnel is not up, so Copy Invite cannot
  hand out a dead URL. The HTTP server and token do not restart
  with the tunnel.
- One app instance (named mutex on Windows). Windows Job Object
  with kill-on-close wraps the children; failure to create it only
  warns. Children also use kill-on-drop. The job handle stays open
  until the process exits: closing it early would terminate this
  process too, since the process is a job member.
- Code map: `config.rs` (CLI), `studio.rs` (Studio spawn, enable
  hint), `studio_supervisor.rs` (keep Studio connected, retry),
  `bridge.rs` (downstream handler, gate, timeout), `auth.rs`
  (phase 1 bearer token, replaced in phase 3), `server.rs` (HTTP),
  `tunnel.rs` (cloudflared find, install, tunnel supervisor),
  `app.rs` (TUI state, keys, mouse, rendering), `clipboard.rs`,
  `job.rs` (Windows Job Object), `single_instance.rs`, `main.rs`
  (wiring, TUI loop, console mode). `src/bin/fake_studio_mcp.rs`
  is the fake Studio server used by tests.

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Local results for this phase: 33 unit tests pass; 6 integration
tests cover passthrough, overlap rejection, Studio-down retry,
hung-call timeout, duplicate instance rejection, and the tunnel
probe fingerprint against the fake server. CI status is recorded
in `agents/phases/02.md`.
Local sandbox builds are very slow (about 36 minutes for the unit
test binary); CI is the full-build authority.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\fake_studio_mcp.exe
target\release\studioleash.exe --no-tunnel --studio-command target\release\fake_studio_mcp.exe
```

Console mode prints the token. Use the curl examples in
`README.md`: initialize, notifications/initialized, tools/list,
tools/call `echo`. Fake tools: `echo`, `fail`, `sleep`. Add
`--tool-timeout-secs 1` and call `sleep` with `{"ms": 3000}` to see
the timeout error and the gate freeing for the next call. Without
`--no-tui` it opens the TUI instead and the token is only in the
Copy Invite clipboard text.

## Try it against real Studio and tunnel (not done yet)

1. Open Roblox Studio and a place. Turn the MCP server on:
   Assistant, ... menu, Manage MCP Servers, Enable Studio as MCP
   server.
2. Run `target\release\studioleash.exe` with no arguments. Expect
   the TUI: Studio Up and green, tunnel Starting then Up (the URL
   never shows), Agent Waiting. If cloudflared is missing, expect
   the Install / Locate / Quit popup.
3. Press Copy Invite and paste the clipboard into a scratch
   editor: it should hold the tunnel URL and bearer token. Send
   initialize through the public URL (curl to the pasted URL plus
   `/mcp`, same headers as README), then tools/list. Expect real
   Studio tool names.
4. Close Roblox Studio while the TUI is running. Expect Studio
   Down and red within about a second, the hint text in the status
   area, and the tunnel still Up. Reopen Studio, confirm the MCP
   server is on, press R (Retry Studio). Expect Studio Up again
   without restarting StudioLeash.
5. Quit from the TUI (Q). Confirm no cloudflared process survives
   in Task Manager.
6. Start a second copy while the first runs. Expect it to exit
   saying StudioLeash is already running.
7. Kill the tunnel (end the cloudflared process). Expect the
   tunnel to restart, a new URL on the clipboard, and the alert
   popup. The token and local server must be unchanged.

## Still untested

Everything needing real Studio, a real tunnel, or Windows itself:

- Real Studio initialize, tool shapes, and results (phase 1 list
  still applies), plus the mid-session close detection against
  real Studio: how quickly `is_closed()` fires when Studio quits,
  and whether the mcp.bat launcher restarts cleanly on Retry.
- A real Cloudflare quick tunnel: URL parse from real cloudflared
  output, header forwarding, public reach, tunnel behaviour on
  slow and hung tool calls, and the 30 second probe against a real
  public URL (only our own server's 401 fingerprint counts as up,
  three failures in a row restart).
- cloudflared Install on Windows: GitHub release lookup, download
  into AppData, `--version` verify, saved path reuse on next run.
- Windows-only code paths compiled for CI but not exercised
  locally: Job Object kill-on-close (quit, crash, closed window),
  the named mutex second-instance exit, hidden child windows for
  Studio MCP and cloudflared, and console close behaviour.
- The TUI by eye: layout at small sizes, mouse clicks on tabs and
  buttons, scrollback, popup keyboard flows (Install, Locate with
  a typed path, tunnel alert dismiss).
- Clipboard contents on a real desktop (CI is headless): tunnel
  new-URL message and Copy Invite text.
- Downstream protocol 2026-07-28 clients (tested: 2025-11-25).

## Phase 4 warning

Ask wait (60s default) plus the 90s call limit exceeds
Cloudflare's roughly 100s request limit. Phase 4 must budget the
two together (for example the approval countdown ends early
enough to leave room for the call, or the effective call limit
through the tunnel is lower), or approved slow calls will be cut
by the tunnel at about 100s with the outcome unknown to the
agent. See the timeout wording in `bridge.rs`.

## Next step

Phase 3: admission flow. The bearer token in `auth.rs` and the
Copy Invite text are the phase 2 stand-ins to replace. Kick is a
log line until then. Keep the tunnel-change behaviour: the HTTP
server and admitted session must survive a tunnel restart.
