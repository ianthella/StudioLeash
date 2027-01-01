# Handoff

Phase 4 is implemented and CI is green. Next is phase 5
(`agents/phases/05.md`, the Settings tab and updates). Read it and
`agents/decisions.md` first.

## What exists now

- TUI shell (ratatui, mouse and keyboard): Session, Permissions and
  Settings tabs, capitalised labels, word-plus-colour status, session
  log, redraw only on change. Settings is a placeholder for phase 5:
  ask timeout, auto update, save logs, copy invite on start, and the
  update check. No URL and no key ever appears on screen.
- Phase 3 admission is unchanged: one admitted agent at a time, join
  key registers only, accept issues a separate session key, deny leaves
  the seat free, kick voids both keys, one pending registration that
  denies itself at 60 seconds (`--register-timeout-secs`), names
  validated as hostile input, invite text shared by every copy path,
  the 401 probe fingerprint preserved, no auto-accept in any build.
- Permissions (`permissions.rs`): Allow, Ask, Deny per tool, default
  Ask including new tools. Rules live in `permissions.json` in the
  data folder (`%LOCALAPPDATA%\StudioLeash`, or `STUDIOLEASH_DATA_DIR`
  when set). The document is parsed strictly: a wrong version, a
  non-string value, an unknown rule word, an invalid tool name, or
  broken JSON makes the whole file corrupt. Missing, unreadable, or
  corrupt means Ask for every tool, and a corrupt file is copied aside
  as `permissions.json.corrupt` first. A failed save also leaves every
  Allow as Ask, because a rule that cannot be kept is not a rule.
- Tools are registered from `tools/list` output at Ask; nothing is
  hardcoded. The Permissions tab lists them with Up/Down selection,
  Left/Right/Space to cycle, S to set all, and mouse rows plus the Set
  All button.
- Approval (`approval.rs`): one waiting approval at a time, typed
  outcomes, a half second input grace period, and a wait guard that
  cancels a dropped request. `bridge.rs` denies without contact on Deny,
  waits on Ask, and runs the exact request object that was shown.
- Budget: an Ask call has one 90 second deadline
  (`approval::TUNNEL_REQUEST_BUDGET`) for the wait and the Studio call
  together, with the Ask Timeout capped at 60 seconds
  (`ASK_TIMEOUT_CAP`). `--ask-timeout-secs` sets the wait. An approved
  call that runs out of budget says the call was already sent and may
  still take effect.
- Log and detail view (`log_view.rs`, `app.rs`): log history capped at
  500 entries and 512 KB, call records capped at 200, a detail popup
  with the arguments and result plus Copy and Back (Up/Down select a
  line, Enter opens it), and the approval popup uses the same view.
  Image, audio, and binary resource blocks are placeholder lines
  everywhere, including the copy text and console output.
- A detail view wraps its own text, one screen row per row, so Up and
  Down move one row, PageUp and PageDown a page, Home and End jump, and
  the wheel scrolls. The title says `(more above)` and the bottom
  border says `more below` while rows are hidden. Allow in an approval
  does nothing until the last row has been on screen; Deny is always
  available.
- A string argument is expanded to real lines, so `execute_luau` code
  is shown as code and highlighted in both the approval popup and the
  detail view. Stored results are capped at 64 KB with a note; an
  approval's text is never cut.
- The Permissions tab scrolls: the window follows the selection, the
  title reads `Tools 1-18 of 40` when rows are out of view, PageUp and
  PageDown move a screen, the wheel scrolls, and a click maps through
  the window.
- Text safety (`markup.rs`): control characters, DEL, C1 controls, zero
  width characters, and bidirectional formatting characters all become
  a visible `?`. Registration rejects names containing any of them. The
  Luau highlighter is hand written: keywords, quoted and long strings,
  line and long comments, numbers, Roblox globals.
- Console mode prints the listening URL, the join key, and a local
  invite, and takes typed `accept`, `deny`, `kick`, `allow`, and
  `denycall`. It prints one line per tool call and one line when a call
  is waiting for approval. A registration or approval wait still needs
  a typed decision; there is no shortcut in any build.
- Passthrough, Studio supervisor, tunnel supervisor, one instance, and
  the Job Object are as in phases 2 and 3.
- Code map: `config.rs`, `admission.rs`, `permissions.rs`,
  `approval.rs`, `markup.rs`, `log_view.rs`, `studio.rs`,
  `studio_supervisor.rs`, `bridge.rs`, `server.rs`, `tunnel.rs`,
  `app.rs`, `clipboard.rs`, `job.rs`, `single_instance.rs`, `main.rs`.
  `src/bin/fake_studio_mcp.rs` is the fake Studio server for tests.

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Local results this phase: fmt, clippy, 113 unit tests, 19 integration
tests, and the release build all pass locally (rustup stable 1.101.0;
the sandbox cargo is 1.85.1, too old for the crate MSRV). The
integration suite was run ten times in a row and passed each time; the
full suite five times. Test counts: 113 unit tests and 19 integration
tests. CI status is recorded in `agents/phases/04.md` and the last
entry of `agents/decisions.md`.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\fake_studio_mcp.exe
target\release\studioleash.exe --no-tunnel --studio-command target\release\fake_studio_mcp.exe
```

Console mode prints Listening, Join key, and a local invite. Run the
invite's register curl line as written and type `accept`: the curl
prints the session key. Then run `tools/list`: the Permissions tab (in
the TUI) now lists echo, fail, and sleep at Ask.

On the console, call echo with the tools/call example from the invite.
The console prints that the tool asks for permission and waits. Type
`allow` and the call runs; type `denycall` and it is refused without
reaching Studio. Wait without typing and it denies itself at the ask
timeout (`--ask-timeout-secs 1` makes that a second). Type `kick`
while a call waits and the call ends cancelled, and a later `allow`
gets "No tool call is waiting for approval".

Without `--no-tui` the same flow shows the approval popup: arguments
and a countdown, A to allow, D to deny, C to copy, and input ignored
for the first half second. On the Permissions tab, Up/Down selects a
tool, Left/Right or Space cycles its rule, and S sets all. Rules are
written to `permissions.json` in the data folder as you set them and
are read back on the next launch.

To see the corrupt-file rule: write `{"rules": {"echo": "allow"}}`
followed by junk into `permissions.json`, start the app, and check
that every call asks.

## Review follow up

The owner reviewed phase 4 and asked for five fixes; all five are in and
CI is green on commit c307a1e (run 53194853740). See the last two
entries of `agents/decisions.md`.

## Try it against real Studio and tunnel (not done yet)

Everything from the phase 3 list still applies. Plus, for this phase:

1. With a real Studio, run `tools/list` and confirm the tool names that
   appear on the Permissions tab match what Studio sends, and that each
   one starts at Ask. Roblox docs list tools such as `execute_luau`,
   `multi_edit`, `screen_capture`, and `start_stop_play`.
2. Set `execute_luau` to Ask and call it from the agent. Confirm the
   popup shows the Luau argument highlighted, that the argument the
   popup showed is the argument Studio ran, and that Allow runs it.
3. Let an Ask call time out at the default 60 seconds. Confirm the
   agent gets the timeout denial and that nothing ran in Studio.
4. Approve a call that takes a long time in Studio and confirm the
   tunnel does not cut the connection: the wait plus the call must
   stay inside the 90 second deadline. Watch the total wall time.
5. Kick while an approval popup is open and confirm the popup closes
   and the call never runs, then confirm a fresh agent's calls work.
6. Have Studio return an image (`screen_capture`) and confirm the log
   and the detail view show a placeholder line, not base64, and that
   Copy copies the placeholder.
7. Close Studio while a call waits for approval: the call is approved
   but cannot be sent, and the result says Studio is not connected with
   the enable hint.
8. Scroll a long `execute_luau` approval with the wheel and the page
   keys and confirm Allow stays dead until the end has been on screen,
   and that the countdown ticking does not send you back to the top.
9. On the Permissions tab, let Studio list more tools than fit and
   confirm the list scrolls, the title counts them, and a click picks
   the tool the row shows.

## Still untested

Everything needing real Studio, a real tunnel, or Windows itself:

- Real Studio initialize, tool shapes, and results, mid-session close
  detection, and the `mcp.bat` launcher restarting cleanly on Retry.
- A real Cloudflare quick tunnel: URL parse from real cloudflared
  output, header forwarding, public reach, the 30 second probe, the
  first-URL invite copy and the changed-URL copy against a real
  clipboard, and a register request held open up to 60 seconds through
  the real tunnel.
- cloudflared Install on Windows: GitHub release lookup, download into
  AppData, `--version` verify, saved path reuse on next run.
- Windows-only code paths compiled for CI but not exercised locally:
  Job Object kill-on-close, the named mutex second-instance exit,
  hidden child windows, console close behaviour, and typing console
  commands at a real Windows console.
- The TUI by eye: layout at small sizes, mouse clicks on tabs, buttons,
  permission rows, and log lines, scrollback, the approval popup
  countdown and its half second input grace, the detail view scrolling
  and its more-above and more-below markers, the permission list
  scrolling, and popup stacking (an approval arriving while another popup is up: the
  request is kept and the popup opens when the other one closes).
- Clipboard contents on a real desktop (CI is headless).
- That a real agent's disconnect cancels its waiting approval. The drop
  path is covered by a unit test on the wait guard and by reasoning
  about rmcp dropping the handler future, but nobody has watched a
  killed curl cancel a popup on a real connection.
- Downstream protocol 2026-07-28 clients (tested: 2025-11-25).

## Timing budget note

The tunnel request limit is the constraint that shaped the deadline
work. Any future phase that adds a wait to an HTTP request must fit
inside `approval::TUNNEL_REQUEST_BUDGET` together with everything else
that request does. Registration at 60 seconds already does; a new wait
on `/mcp` or `/register` must be checked against the same budget.

## Next step

Phase 5: the Settings tab. Auto Update (off by default, asked on first
ever launch, prompt before installing, open the new version after),
Ask Timeout (the setting this phase added the cap for: it must stay
honourable up to 60 seconds and the UI must show that anything longer
is capped), Save Logs To File (off), Copy Invite On Start (on),
cloudflared path and version, app version, and Check For Updates with
GitHub release lookup and SHA-256 verification. The update check is the
first outbound network call this app makes on a user's behalf, so keep
it explicit and never automatic while Auto Update is off.
