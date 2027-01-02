# Handoff

Phase 7 is done. Every phase 6 finding RT-01 to RT-17 is fixed,
each with a regression test. RT-18 is intended behaviour and was
left alone. Statuses and test names are in the "Phase 7 fix
status" section of `agents/redteam.md`; decisions and the two
behaviour reversals (RT-04 gate holding, Ask Timeout applying at
once) are in the Phase 7 section of `agents/decisions.md`. Read
both before touching the bridge timeout or kick paths, the
saved-log redactor, admission, or cloudflared install.

## Repo state

- Branch `main`. Phase 7 changes: `src/admission.rs` (generation,
  cooldown, failure delay, request-start deadline),
  `src/bridge.rs` (background calls holding the gate, activity
  record, live Ask Timeout), `src/server.rs` (RT-12 register
  handling), `src/studio.rs` and `src/studio_supervisor.rs`
  (RT-06 stderr drain, Reconnect Studio respawn), `src/tunnel.rs`
  (RT-08 digest verify and canonical PATH checks, RT-09 URL
  forms, RT-16 killed probes), `src/saved_log.rs` (RT-02),
  `src/markup.rs` (RT-07 ranges, faithful display escaping),
  `src/log_view.rs` and `src/approval.rs` (RT-03),
  `src/permissions.rs` and `src/settings.rs` (RT-10, RT-11,
  RT-14), `src/updater.rs` (RT-13, RT-14, RT-17),
  `src/single_instance.rs` (RT-01), `src/app.rs` (Reconnect
  Studio button, running-call line), `src/main.rs` (wiring,
  console `reconnect` command, RT-15 shutdown), tests, and the
  phase notes. `agents/master.md` was not changed. `README.md`
  wording was updated where Retry became Reconnect Studio.
- Retry Studio is now Reconnect Studio everywhere (button, `R`
  key, console `reconnect` command, hints). Pressing it while
  Studio is up closes the connection and respawns; that is the
  force release for a gate held by a still-running call (RT-04).
- The test env vars `STUDIOLEASH_INSTANCE_NAME` and
  `STUDIOLEASH_DATA_DIR` are read only in debug builds. The
  integration harness spawns debug builds, so tests are
  unaffected; a release build ignores both.
- Headline behaviour changes for the next reader: a tool timeout
  answers at once but the gate stays held until Studio answers
  or the user reconnects (RT-04); a kick during a running call
  ends its answer with no Studio result (RT-05); Ask Timeout
  changes apply to the next call at once; registration slows
  down after repeated failures and denials (RT-12); cloudflared
  installs must match GitHub's published SHA-256 digest (RT-08).

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Phase 7 local results (Linux sandbox, rustup stable 1.101.0 in
`~/.cargo/bin`; the sandbox default cargo 1.85.1 is below the
crate MSRV 1.88): fmt clean, clippy clean, 180 unit and 20
integration tests pass. Debug builds needed
`CARGO_PROFILE_DEV_DEBUG=0` to link comfortably on this sandbox.
The Windows target cannot be built on the Linux sandbox (`ring`
needs an MSVC C compiler), so Windows-only code is verified by
the CI Windows job only. CI result for the phase 7 commits is
recorded at the end of the Phase 7 section of
`agents/decisions.md`.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\fake_studio_mcp.exe
target\release\studioleash.exe --no-tunnel --studio-command target\release\fake_studio_mcp.exe
```

Register, accept, `tools/list`, `echo`, the approval popup, and
the corrupt permissions file behave as in earlier phases. Phase
7 behaviours worth trying by hand: a `sleep` call past
`--tool-timeout-secs` (the gate stays held; Reconnect Studio
releases it), a kick during a `sleep` call in console mode, and
repeated wrong join keys at `/register` (replies slow down).

## Still untested

Real Studio, real tunnel, and Windows (phase 7 was tested
against the fake Studio server and canned bodies only):

- RT-04 and RT-05 against real Studio: a long real call (for
  example a playtest or generation tool) past the timeout, then
  Reconnect Studio, confirming the gate releases and the new
  connection works. The fake server sleep is a stand-in.
- RT-08 end to end on Windows: install cloudflared through the
  popup with the live GitHub release (digest match), and once
  with a tampered body or digest source to see the refusal.
  The digest shape was confirmed against the live API in phase
  7 (tag 2026.12.2 at the time), but no live install ran.
- RT-16 on Windows: close the window with a fake `cloudflared`
  whose `--version` hangs, and with a fake that spawns its own
  child, and confirm the job object reaps both. Unix now kills
  the probe child and the tunnel process group directly.
- The `launch_new` fix end to end on Windows: publish a test
  release, install the update, and confirm the new exe opens in
  its own console and survives the old window closing.
- Real clipboard contents on a desktop (Xvfb could not read them
  back; RT-18 is code-read only, and unchanged).
- Real cloudflared output lines against `parse_tunnel_url` and
  `sanitize_tunnel_line` (RT-09 used planted line shapes,
  including the trailing path and query forms).
- Real Studio behaviour with `studio_id` arguments and multiple
  Studio instances: rules key on tool name only, and arguments
  pass through verbatim, so an admitted agent can address any
  instance Studio exposes. Confirm that matches the owner's
  intent for the multi-instance case in the Roblox docs. The
  docs page was re-read in phase 7; it confirms the server is a
  local stdio process with a dynamic tool list and a `studio_id`
  argument on every real tool call.
- TUI by eye on a real desktop for the RT-03 spoof shapes and
  the new Session tab running-call line; checks so far are unit
  tests and pty scrapes.
- Everything still open from phase 5: updater end to end on
  Windows (swap, rollback, breakaway, `.old` cleanup), live
  GitHub release check from a user machine, saved log under a
  real tunnel session, and console mode having no saved log or
  update popups (deliberate; owner to confirm it still reads
  right).

## Review follow up

None pending besides the untested list above. The phase 5
release workflow test remains as recorded there: tag
`v0.1.0-test.1` was tested and deleted, no real version tag
exists, and the owner decides the first real version and tag.

## Next step

Wait for the owner. Phase 8 starts only on the owner's say-so.
Before any real release, the owner should decide the first
version number and push the real tag, as recorded in phase 5,
and give the phase 7 behaviours (RT-04 reconnect release, RT-08
install) one pass on a Windows desktop with real Studio.
