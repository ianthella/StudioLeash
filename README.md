# StudioLeash

A Windows TUI that bridges a cloud AI agent to Roblox Studio over MCP.
You approve who gets in.

Status: phase 3. Admission: one admitted agent at a time, admitted
through an invite and an accept or deny popup. Permission rules
arrive in later phases. See `agents/master.md` for the full spec and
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

## Build and run

```
cargo build --release
target\release\studioleash.exe
```

StudioLeash opens a TUI with Session, Permissions and Settings tabs.
It spawns Studio MCP over stdio (by default
`cmd.exe /c %LOCALAPPDATA%\Roblox\mcp.bat`), serves `/mcp` on
127.0.0.1, and starts a Cloudflare quick tunnel when cloudflared is
found. The public tunnel URL never appears on screen. When the
tunnel first comes up, StudioLeash copies the invite to the
clipboard automatically, and Copy Invite on the Session tab copies
it again on demand. The invite holds the URL, a join key that is new
every launch, instructions for the agent, and curl examples. The
join key only registers: the agent sends a name, a popup asks you to
accept or deny, and only an accepted agent gets a separate session
key and can call tools. Registration closes when an agent is
accepted. Kick voids both keys and copies a new invite. If Studio is
closed or its MCP server is off, the Session tab says what to switch
on; turn it on, then press Retry in StudioLeash. No restart is
needed.

Options:

- `--port <n>` HTTP port on 127.0.0.1 (default 8765, 0 picks a free port)
- `--bind <ip>` loopback IP only (default 127.0.0.1)
- `--studio-command <path>` stdio MCP server command to spawn
- `--studio-arg <arg>` extra argument for that command, repeatable
- `--cloudflared-command <path>` cloudflared binary for the tunnel
- `--no-tunnel` do not start a tunnel
- `--no-tui` console mode instead of the TUI (used by tests; prints
  the local URL, the join key, and a local invite, and takes typed
  `accept`, `deny`, and `kick` commands)
- `--tool-timeout-secs <n>` tool call timeout (default 90)
- `--register-timeout-secs <n>` registration wait before it denies
  itself (default 60)

Call it with curl in two steps.

First register with the join key from the invite. The request waits
until the user accepts or denies it in StudioLeash: 60 seconds by
default, then it denies itself. Only one registration can wait at a
time. If accepted, the response contains the session key.

```
curl -s -X POST http://127.0.0.1:8765/register ^
  -H "Authorization: Bearer <join-key>" ^
  -H "Content-Type: application/json" ^
  -d "{\"name\":\"my-agent\"}"
```

Then initialize with the session key (not the join key):

```
curl -s -i http://127.0.0.1:8765/mcp ^
  -H "Authorization: Bearer <session-key>" ^
  -H "Content-Type: application/json" ^
  -H "Accept: application/json, text/event-stream" ^
  -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"curl\",\"version\":\"1.0\"}}}"
```

Then `tools/list`, then `tools/call` with a tool name and arguments
from that list, the same way, with the session key on every request.
Tool names and schemas come from Studio at runtime.

The copied invite has single-line versions of these examples with
the real URL and join key filled in, the two rules ("a denied call
is not retried or worked around" and "if sent a new URL, use it and
keep your session key"), and the same initialize, tools/list, and
tools/call examples.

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
