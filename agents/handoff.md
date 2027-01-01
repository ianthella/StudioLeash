# Handoff

Phase 5 is implemented. The Luau detail-view fix is in, the Settings tab
works, the updater and saved log are in, and the release workflow was
tested with a pre-release tag that has been deleted. CI is green on the
phase 5 commit. Phase 6 has not started; the owner decides when.

Read `agents/decisions.md` (the Phase 5 section) and
`agents/phases/05.md` before changing the updater, the job object, or
the log redaction.

## What exists now

- TUI shell (ratatui, mouse and keyboard): Session, Permissions and
  Settings tabs. No URL and no key ever appears on screen.
- Settings tab (`app.rs` `render_settings`, rows `SETTING_ROWS`):
  - Auto Update (off by default). Checks at startup only.
  - Ask Timeout (15, 30, 45, 60 seconds; capped at 60). Applies at the
    next start. A `--ask-timeout-secs` value on the command line wins for
    that run.
  - Save Logs To File (off). TUI only.
  - Copy Invite On Start (on). Gates the first tunnel URL copy only.
  - Read-only: app version, cloudflared path and version, update status.
  - Check For Updates. Becomes "Install Update x" when one is waiting.
  - Keys: Up/Down choose a row, Enter or Space changes it.
- Settings persist in `settings.json` in the data folder
  (`%LOCALAPPDATA%\StudioLeash`, or `STUDIOLEASH_DATA_DIR`). Corrupt
  files fall back to defaults with a note on the tab.
- First launch asks once (Y or N). Y turns on startup checks. Updates
  are never checked on a timer.
- Updater (`updater.rs`): GitHub `releases/latest`, draft and
  pre-release ignored, SHA-256 verified in memory before anything is
  written. Stage as `StudioLeash.exe.new`, rename the running exe to
  `.old`, rename the staged file into place, roll back on failure. The
  new exe starts with `--update-wait-pid <old pid>`, waits for the old
  process to exit, takes the one-instance lock with retries, and deletes
  `.old`.
- Job object (`job.rs`) now allows breakaway so the updated exe is not
  killed with the old one. Only the updated exe is started with
  `CREATE_BREAKAWAY_FROM_JOB`. Studio and cloudflared are not.
- Live session warning: installing with an admitted agent shows
  "End the live session?" before anything is downloaded.
- Saved logs (`saved_log.rs`): `studioleash.log` in the data folder. Every
  line is redacted first: the join key, any 64-character hex key, any URL,
  any `trycloudflare.com` host.
- Luau detail view: a run of Luau lines is lexed as one block, in the
  approval popup and in log detail. `--]] code` after a long bracket shows
  as code.
- Release workflow (`.github/workflows/release.yml`): runs on `v*` tags.
  Checks the tag base against `Cargo.toml`, runs tests, builds release,
  publishes `StudioLeash.exe` and `StudioLeash.exe.sha256`. Tags with a
  `-` are marked pre-release.
- Admission, permissions, bridge, and tunnel behaviour from phases 1 to 4
  are unchanged.

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Local results this phase (rustup stable 1.101.0; the sandbox default
cargo is 1.85.1, too old for the crate MSRV): fmt, clippy, 148 unit tests,
and 19 integration tests pass. The Windows target cannot be built on the
Linux sandbox (`ring` needs an MSVC C compiler), so Windows-only code was
verified by the CI Windows job only.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\fake_studio_mcp.exe
target\release\studioleash.exe --no-tunnel --studio-command target\release\fake_studio_mcp.exe
```

The phase 4 walkthrough still applies (register, accept, tools/list,
echo, the approval popup, corrupt permissions file). Then for phase 5:

1. Settings tab: press 3, Down to each row, Enter. Toggle Save Logs To
   File on, make a few calls, and check `studioleash.log` in the data
   folder. It must have no join key, no 64-hex key, and no URL.
2. First launch: delete `settings.json` and start. The popup asks. N
   leaves Auto Update off. Press Check For Updates in Settings and check
   the status line and the log.
3. Update popup: needs a release newer than 0.1.0 that is not a
   pre-release. Until the owner pushes a real tag there is none, so this
   path is tested by unit tests only.

## Release workflow test (done)

- Tag `v0.1.0-test.1` on `abcf865`: CI run 53207986727 passed, release
  run 53207986740 passed.
- The pre-release had `StudioLeash.exe` (10163200 bytes) and
  `StudioLeash.exe.sha256`. The downloaded exe hashed to the value in the
  checksum file.
- The release and the tag were deleted. Both return 404 now.
- No real version tag exists. Push one only when the owner says. Before
  that, set `version` in `Cargo.toml` to match the tag.

## Review follow up

None pending. The phase 4 review fixes are recorded in `decisions.md`.

## Try it against real Studio and tunnel (not done yet)

Everything from the phase 4 list still applies. Plus, for phase 5:

1. Save Logs To File on, then run a real agent through a tunnel. Open
   `studioleash.log` and confirm the tunnel URL and the join key are not in
   it, even in the Permissions and approval lines.
2. Auto Update on, start the app, and check that exactly one check runs
   at startup with the Settings status line updating. Then confirm nothing
   else checks until Check For Updates is pressed.
3. With a real published newer release: press Check For Updates, accept
   the popup, confirm the download, the SHA-256 check, the swap, and that
   the new exe opens after the old window closes. Confirm the tunnel and
   the agent session end first, and that the warning popup appears when an
   agent is admitted.
4. Block the download (firewall, or a bad asset URL): the current exe must
   keep running, and the log must say so.
5. Corrupt the downloaded bytes (or publish a wrong checksum in a test
   release): the install must stop before any rename.
6. Check that Studio and cloudflared are gone after the update, i.e. the
   breakaway did not leave them running.

## Still untested

- Everything from the phase 4 "still untested" list, which still applies
  (real Studio, real tunnel, cloudflared install on Windows, TUI by eye,
  clipboard on a real desktop).
- Updater on Windows, end to end: the breakaway launch, the pid wait, the
  rename swap with the running exe, the `.old` cleanup, and the mutex
  retry. Unit tests cover the verify, stage, swap, rollback, and parse
  logic on ordinary files only.
- The live release check against GitHub from a user's machine (tested
  only by the release workflow's own publish, and by parse unit tests).
- Save Logs To File under a real session, with real tunnel output.
- Console mode (`--no-tui`) does not write a saved log, and has no update
  popups. This is deliberate; confirm the owner agrees.
- Ask Timeout changes apply at the next start only. Confirm that reads
  clearly in the TUI.

## Timing budget note

The tunnel request limit is the constraint that shaped the deadline
work. Any future phase that adds a wait to an HTTP request must fit
inside `approval::TUNNEL_REQUEST_BUDGET` together with everything else
that request does.

## Next step

Wait for the owner. Phase 6 is not started. Before a real release, the
owner should decide the first version number and push the real tag. The
workflow and updater need no change for that.
