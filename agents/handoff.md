# Handoff

Phase 6 is done as testing only. The red team attacked a local
build against the fake Studio server and fake cloudflared, found
18 items, and fixed none of them except the instructed
`launch_new` console change. The findings are in
`agents/redteam.md` (RT-01 to RT-18, each with severity,
reproduction, and impact). No unauthenticated remote bypass was
found. Phase 7, which owns the fixes, has not started; the owner
decides when.

Read `agents/redteam.md` and the Phase 6 section of
`agents/decisions.md` before changing the instance lock env vars,
the saved-log redactor, approval rendering, the bridge timeout or
kick paths, cloudflared discovery, rules parsing, the markup
character ranges, or console shutdown.

## Repo state

- Branch `main`. Phase 6 adds: the `launch_new` fix in
  `src/updater.rs`, `agents/redteam.md`, the Report section of
  `agents/phases/06.md`, a Phase 6 section in
  `agents/decisions.md`, and this handoff. `agents/master.md` was
  not changed.
- Everything from phase 5 still stands (Settings tab, updater,
  saved log, release workflow). The one behaviour change is the
  instructed fix: the updated exe now starts with
  `CREATE_NEW_CONSOLE` (with `CREATE_BREAKAWAY_FROM_JOB` first,
  plain new console as fallback) so it does not die with the old
  console. That code is Windows-only and is verified by CI only;
  it has not run on Windows yet.
- Headline findings, for the next reader: RT-01 (High, local) the
  `STUDIOLEASH_INSTANCE_NAME` test env var works in the release
  build and defeats the one-instance lock; RT-02 saved log leaks
  session keys in embedded forms; RT-03 approval text can be
  spoofed and shows the sanitized tool name while the raw name
  runs; RT-04 a timed-out call frees the one-call gate while
  Studio may still be running it; RT-05 kick does not stop an
  already-approved call; RT-08 cloudflared verification accepts
  any executable that prints something. Fixes are phase 7,
  suggested order RT-01, RT-02, RT-03, RT-04, RT-05, then the rest.

## Build and test

```
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Phase 6 local results (Linux sandbox, rustup stable 1.101.0 in
`~/.cargo/bin`; the sandbox default cargo 1.85.1 is below the
crate MSRV 1.88): fmt clean, clippy clean, 148 unit and 19
integration tests pass, release build succeeds. The Windows
target cannot be built on the Linux sandbox (`ring` needs an
MSVC C compiler), so Windows-only code is verified by the CI
Windows job only.

## Try it with the fake server (no Studio needed)

```
cargo build --release
target\release\fake_studio_mcp.exe
target\release\studioleash.exe --no-tunnel --studio-command target\release\fake_studio_mcp.exe
```

Register, accept, `tools/list`, `echo`, the approval popup, and
the corrupt permissions file behave as in earlier phases. For
phase 6 regressions worth re-running after any fix, the
reproductions in `agents/redteam.md` are written to be repeated
against this fake setup (plus raw HTTP requests; the invite text
printed at startup contains neither the port example nor the
headers needed for the media-type cases, which the redteam
rerun used explicitly).

## Still untested

Real Studio, real tunnel, and Windows (not done in phase 6, by
scope):

- RT-16 on Windows: close the window with a fake `cloudflared`
  whose `--version` hangs, and with a fake that spawns its own
  child, and confirm the job object reaps both. Linux showed a
  leaked `--version` process and an orphaned grandchild after
  SIGKILL; the Windows job path is code-read only.
- The `launch_new` fix end to end on Windows: publish a test
  release, install the update, and confirm the new exe opens in
  its own console and survives the old window closing.
- Real clipboard contents on a desktop (Xvfb could not read them
  back; RT-18 is code-read only).
- Real cloudflared output lines against `parse_tunnel_url` and
  `sanitize_tunnel_line` (RT-09 used planted line shapes).
- Real Studio behaviour with `studio_id` arguments and multiple
  Studio instances: rules key on tool name only, and arguments
  pass through verbatim, so an admitted agent can address any
  instance Studio exposes. Confirm that matches the owner's
  intent for the multi-instance case in the Roblox docs.
- TUI by eye on a real desktop for the RT-03 spoof shapes; the
  phase 6 TUI checks were pty screen scrapes.
- Everything still open from phase 5: updater end to end on
  Windows (swap, rollback, breakaway, `.old` cleanup is partial
  in RT-17), live GitHub release check from a user machine,
  saved log under a real tunnel session, cloudflared install on
  Windows, and console mode having no saved log or update popups
  (deliberate; owner to confirm it still reads right).
- Redirect behaviour of the GitHub asset downloads (ureq
  defaults) was not exercised against the live service in
  phase 6; RT-13 is parse-level.

## Review follow up

None pending besides phase 7 itself. The phase 5 release workflow
test remains as recorded there: tag `v0.1.0-test.1` was tested
and deleted, no real version tag exists, and the owner decides
the first real version and tag.

## Next step

Wait for the owner. Phase 7 starts only on the owner's say-so.
Exact first steps when it does: read `agents/redteam.md`,
decide RT-01 (gate the test env vars out of release builds, or
record an explicit decision to keep them), then fix in the order
RT-01, RT-02, RT-03, RT-04, RT-05, re-running the reproductions
in the report after each fix. Before any real release, the
owner should also decide the first version number and push the
real tag, as recorded in phase 5.
