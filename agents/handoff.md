# Handoff

Phase 7 is done (see the Phase 7 sections of `agents/decisions.md`
and the fix status in `agents/redteam.md`). Seven owner review
fixes are done on top of it. They are not phase 8: phase 8 still
starts only on the owner's say-so. Decisions for the seven fixes,
including the reversal of the RT-06 stderr-to-log decision, are
in the "Owner review fixes (after phase 7)" section of
`agents/decisions.md`. Read that section plus the Phase 7 section
before touching the log, the tab bar, the key bar, or the updater
check.

## The seven fixes, in short

1. Update check with no published release: GitHub 404 for
   `releases/latest` is now its own outcome. Settings shows
   "no releases yet" instead of a failed check.
2. The log, on screen and in the saved file, holds tool calls,
   admission events and errors only. Routine tunnel and Studio
   output (starting, up, connected, cloudflared output lines,
   Studio stderr) never reaches it. Studio stderr is still
   drained so the pipe cannot stall, then discarded.
3. Tab clicks hit-test the labels as drawn. No thirds split.
4. No instructional or chatty text in the UI. The rule is in
   `agents/master.md` (the owner instructed adding it there).
5. Session status is one row: Studio, Tunnel, Agent. Help text
   shows only while something is down. The log gets the rows
   the old status box held.
6. Every view checked at 80x24, 64x20 and 48x18 through the real
   render path. Settings scrolls on short terminals; permission
   rows keep their rule word visible at any width.
7. The key bar scrolls as a marquee when it does not fit, and
   only then. When it fits it is centred and still.

## Repo state

- Branch `main`. Owner-review changes: `src/updater.rs`
  (`UpdateCheck`, `check_result`), `src/app.rs` (tab labels and
  hit rects, footer marquee, one-row status, dynamic status box
  height, narrower button labels, no Rules box without a note,
  permission row truncation, Settings scroll window, shortened
  popup and detail text), `src/main.rs` (log sources removed,
  marquee tick in the loop, update outcomes), `src/tunnel.rs`
  (routine lines no longer logged, clipboard failure only),
  `src/studio_supervisor.rs` (no starting, connected or
  intentional-reconnect log lines; empty detail while up),
  `src/studio.rs` (stderr drained and discarded),
  `tests/passthrough.rs` (two waits updated to the removed log
  lines), `README.md` wording, and the phase notes.
  `agents/master.md` changed only as the owner instructed.

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Local results for the owner-review fixes (Linux sandbox, rustup
stable 1.101.0 in `~/.cargo/bin`; the sandbox default cargo
1.85.1 is below the crate MSRV 1.88): fmt clean, clippy clean,
187 unit and 20 integration tests pass. Debug builds needed
`CARGO_PROFILE_DEV_DEBUG=0` to link comfortably on this sandbox.
The Windows target cannot be built on the Linux sandbox (`ring`
needs an MSVC C compiler), so Windows-only code is verified by
the CI Windows job only. CI result for these commits is recorded
at the end of the owner-review section of
`agents/decisions.md`.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\fake_studio_mcp.exe
target\release\studioleash.exe --no-tunnel --studio-command target\release\fake_studio_mcp.exe
```

Worth an eyeball on a real terminal: resize below the key bar
width and above it (scrolls, then still), click each tab label
and the empty tab bar, run at 80x24 and narrower, let Studio
stay down to see the help text take its rows, and start a
session with Save Logs To File on and confirm the saved log
holds only tool calls, admission events and errors.

## Still untested

Real Studio, real tunnel, and Windows (tested against the fake
Studio server, fake cloudflared scripts, canned HTTP statuses
and the ratatui test backend only):

- The seven fixes by eye and by mouse on a real Windows desktop:
  tab label clicks, the marquee at several widths, every tab at
  80x24 and narrower, and the saved log after a real session
  with the tunnel up.
- A live update check from a user machine while the repo has no
  release (the 404 path is unit tested with a canned status and
  body only), and the first real release check once a tag
  exists.
- Everything still open from phase 7: RT-04 and RT-05 against
  real Studio, RT-08 install end to end on Windows, RT-16 on
  Windows, the `launch_new` fix end to end, real clipboard
  contents, real cloudflared output lines against
  `parse_tunnel_url`, real Studio with `studio_id` arguments
  and multiple Studio instances, and everything still open
  from phase 5 (updater swap and rollback on Windows, saved log
  under a real tunnel session, console mode having no saved
  log).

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
install) and the owner-review UI changes one pass on a Windows
desktop with real Studio.
