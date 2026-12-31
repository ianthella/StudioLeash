# AGENTS.md

Read this file first. A fresh agent takes each phase, so what is not
written in this repo is lost.

## Read order

1. `AGENTS.md` (this file)
2. `agents/master.md` - the product spec. Source of truth for what to build.
3. `agents/handoff.md` - where the last phase stopped, what to do next,
   and what is still untested.
4. `agents/decisions.md` - decisions already made and why, including failures.
   Do not silently reverse them. If one must change, append a new entry
   saying what changed and why.
5. `agents/phases/NN.md` - the phase you are about to do (or just did).
6. `README.md`, then the code.

## Hard rules (from master.md)

- Windows 10 and up only. Open source, MIT.
- No em dashes, no emojis, no AI-style UI slop, no AI footers (commits
  included). Direct, straightforward text only.
- Minimal dependencies, fast, optimised, strictly typed, modular,
  scalable, graceful error handling, tested.
- One app instance, one admitted agent, one tool call at a time.
  Overlapping calls are rejected.
- Tools pass through dynamically. Never hardcode tool definitions.
- `agents/master.md` changes only when the owner says so.

## Secrets

- The owner may provide a `.env` file with `GITHUB_TOKEN`. Load it as an
  environment variable only. Never print, echo, log or commit it, and
  never write it into a remote URL or any file.
- `.env` is in `.gitignore`. Check `git status` before every commit and
  every push. If `.env` shows as untracked, stop and fix the ignore rule.

## Method

- Do not work from memory on Studio MCP or MCP itself. Read
  https://create.roblox.com/docs/studio/mcp and the current `rmcp` docs
  and examples at https://github.com/modelcontextprotocol/rust-sdk .
- You cannot run Roblox Studio in CI. Test against the fake stdio MCP
  server (`src/bin/fake_studio_mcp.rs`), and record in `handoff.md` what
  still needs a try against real Studio and a real tunnel.
- Keep each phase to its file in `agents/phases/`. Do not start the next
  phase.

## Wrap up (every phase, in this order)

1. `agents/master.md` changes only when the owner says so. Otherwise
   leave it alone.
2. Rewrite `agents/handoff.md`: state of the repo, how to build and test
   what exists now, exact next step, and anything untested against real
   Studio or a real tunnel.
3. Append to `agents/decisions.md`: every decision made this phase,
   including what failed and why.
4. Fill in the report section of your phase file in `agents/phases/`.
5. The phase is done only when CI is green. Push, watch CI, fix, repeat.
6. Commit messages: short, plain, no AI footer, no em dash.
