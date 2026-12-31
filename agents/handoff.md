# Handoff

Phase 1 is implemented. Next is phase 2 (`agents/phases/02.md`).
The owner will try the app once all phases are finished. Until then,
the steps below are how to try phase 1 against real Studio.

## What exists now

- Passthrough bridge: spawns Studio MCP over stdio (rmcp client),
  serves the same tools over Streamable HTTP at `/mcp` on 127.0.0.1,
  stateless, plain JSON. Tools are dynamic, never hardcoded.
- Bearer token generated at launch and printed to the console.
  Requests without it get 401. Loopback bind only.
- Tunnel Host headers are accepted (Host allowlisting disabled).
- One tool call at a time. Overlapping calls get a tool-level error
  saying StudioLeash is busy.
- No TUI, no cloudflared, no admission, no permissions. Console only.
- Code map: `config.rs` (CLI), `studio.rs` (spawn Studio, default
  Windows command), `bridge.rs` (downstream handler, forwards
  tools/list and tools/call), `auth.rs` (token), `server.rs` (HTTP),
  `main.rs` (wiring, console output). `src/bin/fake_studio_mcp.rs`
  is the fake Studio server used by tests.

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Local results for this phase: 9 unit tests and 3 integration tests
pass. CI status is recorded in `agents/phases/01.md`.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\studioleash.exe --studio-command target\release\fake_studio_mcp.exe
```

Copy the token from the console, then use the curl examples in
`README.md`: initialize, notifications/initialized, tools/list,
tools/call `echo`. Fake tools: `echo`, `fail`, `sleep`.

## Try it against real Studio (not done yet)

1. Open Roblox Studio and a place.
2. Turn the MCP server on: Assistant, ... menu, Manage MCP Servers,
   Enable Studio as MCP server.
3. Build and run with no arguments:
   `target\release\studioleash.exe`
   It should spawn `%LOCALAPPDATA%\Roblox\mcp.bat` through cmd.exe.
4. Copy the token from the console. Send initialize (README curl),
   then notifications/initialized, then tools/list. Expect the real
   Studio tool names (for example `list_roblox_studios`).
5. Call `list_roblox_studios` with `{}` and note the `studio_id`.
   Then call a read-only tool such as `get_studio_state` with that
   `studio_id`. Check the result comes back and that Studio's MCP
   indicator shows a connected client.
6. With Studio closed or the MCP server turned off, start
   StudioLeash again and confirm the error says what to switch on.
7. Put a Cloudflare quick tunnel in front of the local URL
   (`cloudflared tunnel --url http://127.0.0.1:8765`) and repeat
   initialize, tools/list, and one tool call through the public URL.
   Confirm the tunnel Host header is accepted.

## Still untested

Everything that needs real Studio or a real tunnel:

- Real Studio initialize negotiation, tool list shape and pagination,
  and tool results, including screenshot/image content and any
  structured content.
- The `mcp.bat` launcher path on Windows: spawn failure modes when
  Studio is closed or MCP is off, and what its stderr contains.
- Child process cleanup on Windows. Phase 1 sets kill-on-drop on the
  direct child only. The direct child is cmd.exe, which launches the
  real server, so grandchildren may survive until phase 2 adds the
  Job Object with kill-on-close.
- A real Cloudflare quick tunnel: header forwarding, public reach,
  long-running tool calls through the tunnel, and any tunnel timeouts
  on slow Studio tools. Phase 1 tested only a synthetic tunnel Host
  header on loopback.
- Downstream clients negotiating protocol 2026-07-28 (per-request
  metadata clients). Tested version is 2025-11-25.
- Windows console behaviour: Ctrl-C shutdown is wired, closing the
  console window is phase 2 territory.

## Next step

Phase 2: TUI shell and cloudflared management. Read `decisions.md`
first, especially the rmcp 3.17 notes and the token replacement
required in phase 3.
