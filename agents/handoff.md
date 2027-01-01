# Handoff

Phase 3 is implemented. Next is phase 4 (`agents/phases/04.md`):
permission rules, the log detail view, and the Luau highlighter.
Read it and `decisions.md` first, especially the phase 4 warning
below about Ask wait plus call time against the tunnel limit.

## What exists now

- TUI shell (ratatui, mouse and keyboard): Session, Permissions and
  Settings tabs, capitalised labels, word-plus-colour status,
  session log, redraw only on change. Permissions and Settings are
  placeholders for phases 4 and 5. The Session tab shows Studio,
  tunnel and agent status, Retry Studio, Kick, Copy Invite and
  Quit. No URL and no key ever appears on screen.
- Admission (`admission.rs`, replacing `auth.rs`): one admitted
  agent at a time. The join key only registers. `POST /register`
  takes the join key in the Authorization header and a JSON name,
  becomes the one pending registration, and waits for the user.
  Accept issues a separate session key in the register response
  and closes registration. Deny leaves the seat and the join key
  free. Only one registration can be pending: a second gets 409,
  a bad join key 401, an admitted seat 403 closed. A pending
  request denies itself at its deadline (60 seconds by default,
  `--register-timeout-secs` changes it): the handler times out,
  and the deadline is also stored in the admission state and
  swept lazily by snapshot, begin, decide and kick, so a request
  whose connection is already gone still frees the seat at 60
  seconds. Accepting a request whose receiver is gone (client
  disconnected) does not admit anyone. Only the session key calls
  `/mcp`; the join key there gets the same 401 fingerprint as no
  key at all.
- Agent names are hostile input: `validate_agent_name` rejects
  empty names, names over 64 characters, and any control character
  anywhere. The TUI popup and status line sanitize again before
  rendering, and console lines sanitize too.
- The phase 1 bearer token is gone. `auth.rs` and `BearerToken`
  were deleted; there is no token left that can call `/mcp`.
- Invite (`admission::invite_text`): URL, join key (new each
  launch and on kick), agent instructions, single-line curl
  examples for register, initialize, tools/list and tools/call,
  and the rules "a denied call is not retried or worked around"
  and "if sent a new URL, use it and keep your session key".
  When the tunnel first comes up, the tunnel supervisor copies
  the invite automatically while the seat is waiting. If an agent
  is pending or admitted at that moment it copies the tunnel URL
  message instead (keep your session key), and a real URL change
  follows the same rule. Copy Invite copies the invite on demand:
  tunnel URL when up, local URL with `--no-tunnel`, and a logged
  reason with nothing copied when an agent is admitted or a
  registration is waiting. Kick voids both keys, cancels a
  pending registration, rotates the join key, and copies a new
  invite.
- Tunnel probe unchanged in effect: unauthenticated `/mcp` still
  answers 401 with a Bearer challenge and body `Unauthorized`
  (`admission::unauthorized_response`), for no key, a wrong key,
  and the join key alike. Three failed probes restart the tunnel,
  the stored URL clears whenever the tunnel is not up, and the
  HTTP server, keys and admitted session survive tunnel restarts.
- Console mode (`--no-tui`, or automatically when there is no
  terminal): prints the listening URL, the join key, a local
  invite, and the typed console commands. A watcher prints when a
  registration arrives. The user types `accept`, `deny`, or
  `kick` for that request. There is no auto-accept flag or other
  shortcut in any build, console mode included, so tests drive
  the same typed commands a person would. Console `kick` also
  prints the new join key line, since console mode has no popup.
- TUI admission popup: A accepts, D or Esc denies. It opens as
  soon as a registration is pending and no other popup is showing,
  and closes itself when the seat stops pending (decided, timed
  out, or kicked). The Agent status line reads Waiting, Waiting
  with the pending name, or Admitted with the name.
- Passthrough bridge as before: tools/list and tools/call forward
  to Studio MCP over stdio, stateless plain JSON at `/mcp` on
  127.0.0.1, dynamic tools, one call at a time, 90 second hung
  call timeout (`--tool-timeout-secs` overrides).
- Studio supervisor as phase 2: hidden child, Down with the
  enable hint when Studio is closed or MCP is off, Retry without
  restarting. Tool calls while down return the hint.
- One app instance (named mutex on Windows), Windows Job Object
  with kill-on-close, failure only warns. Unchanged from phase 2.
- Code map: `config.rs` (CLI), `admission.rs` (keys, register
  state, name validation, invite text, session middleware),
  `studio.rs` (Studio spawn, enable hint), `studio_supervisor.rs`,
  `bridge.rs` (downstream handler, gate, timeout), `server.rs`
  (HTTP, `/register`, `/mcp` behind the session key), `tunnel.rs`
  (cloudflared find, install, tunnel supervisor, first-URL invite
  copy), `app.rs` (TUI state, admission popup, keys, mouse,
  rendering), `clipboard.rs`, `job.rs`, `single_instance.rs`,
  `main.rs` (wiring, TUI loop, console mode and its watcher and
  typed commands). `src/bin/fake_studio_mcp.rs` is the fake Studio
  server used by tests.

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Local results for this phase: fmt, clippy and check pass locally.
The full local `cargo test` link build in this sandbox (2 cores,
2 GB RAM) was stopped after about 20 minutes still linking under
memory pressure, so full test verification rests on CI, as in
phases 1 and 2. Test counts: 48 unit tests on Windows (49 in source, including one Linux-only lock-file test) (admission, app,
tunnel, config and the rest) and 12 integration tests against the
fake server, including the invite curl examples executed exactly
as written. CI status is recorded in `agents/phases/03.md`.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\fake_studio_mcp.exe
target\release\studioleash.exe --no-tunnel --studio-command target\release\fake_studio_mcp.exe
```

Console mode prints Listening, Join key, and a local invite, then
waits. Run the invite's register curl line as written: it blocks.
The console prints that the agent wants to join. Type `accept`
and the curl prints the accepted reply with a session key. Replace
`<session-key>` in the invite's call examples with that key and
run them: initialize, tools/list (echo, fail, sleep), and the
tools/call example with `<tool-name>` replaced by `echo`. Type
`deny` for a registration instead and the curl gets a denied
reply; a call to `/mcp` with the join key alone gets 401. Add
`--register-timeout-secs 1`, register, and type nothing: the curl
gets a timeout denial in about a second. Type `kick` at any point:
both keys die (the old session gets 401, the old join key gets
401), the console prints the new join key, and a fresh invite is
copied. Without `--no-tui` the TUI shows the admission popup
instead: A accepts, D or Esc denies, and no key is ever on screen.

## Try it against real Studio and tunnel (not done yet)

1. Open Roblox Studio and a place. Turn the MCP server on:
   Assistant, ... menu, Manage MCP Servers, Enable Studio as MCP
   server.
2. Run `target\release\studioleash.exe` with no arguments. Expect
   the TUI: Studio Up and green, tunnel Starting then Up (the URL
   never shows), Agent Waiting, and the invite already on the
   clipboard. Paste the clipboard into a scratch editor: it should
   hold the tunnel URL plus `/mcp`, a join key, instructions, the
   two rules, and curl examples. No session key anywhere. If
   cloudflared is missing, expect the Install / Locate / Quit
   popup instead, with the invite waiting until the tunnel is up.
3. Run the invite's register curl through the public URL. Expect
   the admission popup with the agent name. Press D: the curl
   gets a denied reply and the seat stays free. Register again
   and press A: the curl gets accepted with a session key. Run
   the invite's call examples with that session key. Expect real
   Studio tool names from tools/list. The join key on `/mcp` gets
   401. A second register while one is pending gets 409, and
   while admitted gets 403 closed.
4. Leave a registration unanswered and watch the clock: after 60
   seconds the curl gets a timeout denial and the popup closes.
5. Kill the tunnel (end the cloudflared process). Expect the
   tunnel to restart, the alert popup, and the clipboard holding
   the new URL with the keep-your-session-key message. The same
   session key must still work against the new URL. If nobody is
   admitted when a tunnel URL changes, expect a fresh invite for
   the new URL on the clipboard instead.
6. Press Kick. Expect the admitted agent's next call to get 401,
   the old join key to get 401, and the clipboard to hold a new
   invite with a new join key that can register again. Kick with
   a registration pending: that curl gets a denial.
7. Close Roblox Studio while the TUI is running. Expect Studio
   Down and red within about a second, the tunnel still Up, and
   admission still working. Reopen Studio, confirm the MCP server
   is on, press R (Retry Studio). Expect Studio Up again without
   restarting StudioLeash.
8. Quit from the TUI (Q). Confirm no cloudflared process survives
   in Task Manager.
9. Start a second copy while the first runs. Expect it to exit
   saying StudioLeash is already running.

## Still untested

Everything needing real Studio, a real tunnel, or Windows itself:

- Real Studio initialize, tool shapes, and results (phases 1 and
  2 lists still apply), plus mid-session close detection and the
  mcp.bat launcher restarting cleanly on Retry.
- A real Cloudflare quick tunnel: URL parse from real cloudflared
  output, header forwarding, public reach, the 30 second probe
  against a real public URL, the first-URL invite copy and the
  changed-URL copy against a real clipboard, and a register
  request held open up to 60 seconds through the real tunnel,
  including what happens to that pending request if the tunnel
  dies mid-wait (the seat frees at the deadline, but nobody has
  watched the curl side of it).
- cloudflared Install on Windows: GitHub release lookup, download
  into AppData, `--version` verify, saved path reuse on next run.
- Windows-only code paths compiled for CI but not exercised
  locally: Job Object kill-on-close (quit, crash, closed window),
  the named mutex second-instance exit, hidden child windows,
  console close behaviour, and typing console commands at a real
  Windows console.
- The TUI by eye: layout at small sizes, mouse clicks on tabs and
  buttons, scrollback, the admission popup keyboard flow, and
  popup stacking (a registration arriving while the cloudflared
  or tunnel alert popup is up).
- Clipboard contents on a real desktop (CI is headless): the
  automatic invite on first tunnel up, the new-URL message, Copy
  Invite, and the kick invite.
- Downstream protocol 2026-07-28 clients (tested: 2025-11-25).

## Phase 4 warning

Ask wait (60s default) plus the 90s call limit exceeds
Cloudflare's roughly 100s request limit. Phase 4 must budget the
two together (for example the approval countdown ends early
enough to leave room for the call, or the effective call limit
through the tunnel is lower), or approved slow calls will be cut
by the tunnel at about 100s with the outcome unknown to the
agent. See the timeout wording in `bridge.rs`. The same shape
already applies to registration: the 60 second register wait fits
inside the tunnel limit, but any future wait added to a request
must fit inside it too.

## Next step

Phase 4: permission rules per tool (Allow, Ask, Deny, default
Ask), the Permissions tab, the Ask popup with arguments and
countdown, the log detail view with Copy and Back, and the Luau
highlighter. Budget the Ask wait and the call time together
against the tunnel limit. Registration and the session key from
phase 3 are the gate every later phase builds on: do not weaken
them to make approvals easier to test.
