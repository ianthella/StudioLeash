# StudioLeash

A Windows TUI that bridges a cloud AI agent to Roblox Studio over MCP.
You approve who gets in.

Status: phase 5. Admission: one admitted agent at a time, admitted
through an invite and an accept or deny popup. Permissions: every tool
is Allow, Ask, or Deny by rule, default Ask, and the rules persist.
Settings and updates are in place. See `agents/master.md` for the full
spec and `agents/handoff.md` for what works today.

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
on; turn it on, then press Reconnect Studio in StudioLeash. No restart is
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
  `accept`, `deny`, `kick`, `allow`, and `denycall` commands)
- `--tool-timeout-secs <n>` tool call timeout (default 90)
- `--register-timeout-secs <n>` registration wait before it denies
  itself (default 60)
- `--ask-timeout-secs <n>` approval wait before a tool call denies
  itself (default 60, capped at 60)

## Permissions

Every tool is Allow, Ask, or Deny. Default Ask, including tools
StudioLeash has never seen. Rules are saved to
`permissions.json` in the data folder (%LOCALAPPDATA%\StudioLeash on
Windows, or `STUDIOLEASH_DATA_DIR` when that is set). A missing,
unreadable, or corrupt rules file means Ask for every tool: it never
means Allow. A save that fails also stops Allow from taking effect,
because a rule the app cannot keep is not a rule.

The Permissions tab lists the tools Studio has sent. Up and Down move
the selection, Left, Right, or Space cycles the selected rule, and S
sets every known tool at once. The list scrolls: PageUp and PageDown
move a screen at a time and the mouse wheel scrolls it, so a list
longer than the window still shows every tool and the title says
`Tools 1-18 of 40` when some are out of view. A new tool appears the
first time `tools/list` returns it, at Ask.

A tool with an Ask rule holds the call until you decide:

- The popup shows the exact tool name and arguments that will run, and
  a countdown. Allow (A) runs that call. Deny (D) refuses it.
- The request that was shown is the request that runs. It is never
  re-read from the agent.
- Input is ignored for the first half second after the popup opens, so
  a keypress meant for something else cannot approve a call.
- A request longer than the popup scrolls. Allow does nothing until the
  last line has been on screen, so a request cannot be approved unseen.
  Deny is always available. The footer shows which of the two applies.
- If nobody decides, the wait times out and the call is denied. It is
  not retried.
- Kick cancels a waiting approval. It never runs later, and a late
  Allow has nothing left to approve.
- A request whose connection goes away cancels its own approval, so
  nothing runs for an agent that is already gone.

The approval wait and the Studio call share one 90 second deadline
under Cloudflare's roughly 100 second request limit. The Ask Timeout is
capped at 60 seconds, so an approved call always has time left to run
and finish before the tunnel cuts the connection.

In console mode (`--no-tui`) the typed commands are `allow` and
`denycall` for a waiting approval, alongside `accept`, `deny`, and
`kick`. Console mode also ignores input for the first half second of an
approval, the same as the popup.

## Log and detail view

The Session log keeps the newest 500 lines and at most 512 KB of text,
so a long session cannot grow memory without limit. Up and Down move
the selection, Enter opens the selected call in the detail view, which
shows the arguments and result with Copy (C) and Back (Esc). The
approval popup uses the same view. Up and Down scroll one screen row,
PageUp and PageDown a page, Home and End jump to the top and bottom,
and the mouse wheel scrolls too. The title says `(more above)` and the
bottom border says `more below` while lines are still hidden, so a
long request never looks finished at the border. An approval's Allow
key does nothing until the end of the request has been on screen.

A stored result is capped at 64 KB with a note saying the full result
went to the agent. What an approval shows is never cut: the popup
shows every argument line.

Tool output that is an image, audio, or a binary resource is shown as a
placeholder line, such as `[image: image/png data, 1536 bytes, not
shown]`. Raw base64 is never shown and never copied.

Control characters, DEL, C1 controls, zero width characters, and
bidirectional formatting characters from the agent or from Studio are
shown as visible `?` symbols. That applies to tool names, arguments,
results, log lines, the detail view, and agent names. Registration
names carrying any of those characters are rejected outright.

A string argument is shown as the lines it really is, not as one JSON
string full of `\n` escapes, so `execute_luau` code reads as code. Luau
is highlighted by a small hand written highlighter: keywords, quoted
strings and long `[[ ]]` strings, line and long comments, numbers, and
Roblox globals. No highlighting library. The approval popup, the log
detail view, and Copy all show the same expanded lines.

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

## Settings and updates

The Settings tab (press 3) holds Auto Update, Ask Timeout, Save Logs To
File, Copy Invite On Start, the cloudflared path and version, the app
version, and Check For Updates. Settings are saved in `settings.json`
in the data folder.

Updates are off until you say otherwise. The first launch asks whether to
check at each start. StudioLeash checks only at startup (when Auto Update is
on) and when you press Check For Updates. It never installs without asking.
An install downloads the new `StudioLeash.exe`, checks it against the
published SHA-256, and then replaces the running exe. If the download or
check fails, the current version keeps running. If an agent is admitted,
StudioLeash warns first, because the session ends when the app restarts.
Pre-releases are never offered. Until the first release is published, a
check reports that there are no releases yet.

Save Logs To File writes `studioleash.log` in the data folder. The log
holds tool calls, admission events and errors only; routine tunnel and
Studio output is not logged. Keys and the tunnel URL are removed from
every line before it is written.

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
