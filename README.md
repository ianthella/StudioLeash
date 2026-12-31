# StudioLeash

A Windows TUI that bridges a cloud AI agent to Roblox Studio over MCP.
You approve who gets in.

Status: phase 1. Console passthrough only. No TUI, no tunnel, no
admission flow yet. See `agents/master.md` for the full spec and
`agents/handoff.md` for what works today.

```
Cloud agent (curl) > Cloudflare quick tunnel > StudioLeash > stdio > Studio MCP
```

## Warning: unsigned executable

Releases and CI builds are not code-signed. Windows SmartScreen may
flag the exe ("Windows protected your PC"). Only run a build you built
yourself or downloaded from this project's releases, and check the
published SHA-256 where one is given. If SmartScreen appears, choose
More info, then Run anyway, only for a build you trust.

## Requirements

- Windows 10 or up.
- Roblox Studio, with the MCP server turned on: open Assistant, click
  the ... menu, choose Manage MCP Servers, turn on
  Enable Studio as MCP server.
- Rust (stable) to build from source.

## Build and run (phase 1)

```
cargo build --release
target\release\studioleash.exe
```

StudioLeash spawns Studio MCP over stdio (by default
`cmd.exe /c %LOCALAPPDATA%\Roblox\mcp.bat`), prints a local URL and a
bearer token generated for this launch, and serves `/mcp` on
127.0.0.1. The token changes every launch.

Options:

- `--port <n>` HTTP port on 127.0.0.1 (default 8765, 0 picks a free port)
- `--bind <ip>` loopback IP only (default 127.0.0.1)
- `--studio-command <path>` stdio MCP server command to spawn
- `--studio-arg <arg>` extra argument for that command, repeatable

Call it with curl. The token is required on every request.

```
curl -i http://127.0.0.1:8765/mcp ^
  -H "Authorization: Bearer <token>" ^
  -H "Content-Type: application/json" ^
  -H "Accept: application/json, text/event-stream" ^
  -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"curl\",\"version\":\"1.0\"}}}"
```

Then `tools/list`, then `tools/call` with a tool name and arguments,
the same way. Tool names and schemas come from Studio at runtime.

## Test without Studio

A fake stdio MCP server ships in this repo for tests:

```
cargo run --bin fake_studio_mcp
```

Point StudioLeash at it with `--studio-command` (add
`--studio-arg` for each extra argument). `cargo test` runs the full
passthrough against this fake server.

## License

MIT. See `LICENSE`.
