# StudioLeash master

A native Rust TUI that bridges a cloud AI agent to Roblox Studio's built-in MCP server.

Cloud agent (curl) > Cloudflare quick tunnel > StudioLeash > stdio > Studio MCP

### Rules
- Windows 10 and up only. Open source, MIT.
- No em dashes, no emojis, no AI-style UI slop, no AI footers (commits included). The program has no personality: direct, straightforward text.
- No instructional or chatty text in the UI. Labels and status only. Keys live in the key bar; help text appears only while something is down.
- Minimal dependencies, fast, optimised, strictly typed, modular, scalable, graceful error handling, tested.
- One app instance, one admitted agent, one tool call at a time. Overlapping calls are rejected.

### Bridge
- MCP client to Studio over stdio; MCP server over Streamable HTTP on 127.0.0.1, stateless, plain JSON responses, no SSE.
- Tools pass through dynamically. Never hardcode tool definitions.

### Cloudflared
- Free quick tunnels. Run cloudflared and Studio MCP as hidden children; routine output is drained and discarded, not shown.
- Job Object with kill-on-close, so no children survive a quit, crash or closed window.
- Find it: saved path, then PATH and usual install folders, never the current folder. Verify with `--version`. If missing: Install (official GitHub release, into AppData), Locate, or Quit.
- Check the public URL periodically. If the tunnel dies or changes, alert the user, copy a "new URL" message to the clipboard, and keep the same agent admitted.
- If Studio is closed or MCP is off, say what to switch on and retry.

### Admission
- On start, copy an invite: URL, join key (new each launch), instructions for the agent, register and call examples with curl, and the rules "a denied call is not retried or worked around" and "if sent a new URL, use it and keep your session key".
- The join key only registers. The agent sends a name; user accepts or denies. Accept issues a separate session key and closes registration. Deny leaves the seat free.
- Kick voids both keys and copies a new invite. Quit closes tunnel and app.

### Permissions
- Per tool: Allow, Ask, Deny. Default Ask, including new tools. Rules persist.
- Ask shows a popup with arguments and countdown; default 60s, then deny.

### UI
- Ratatui, mouse and keyboard. Tabs: Session, Permissions, Settings. Capitalised labels; tool names as Studio sends them.
- Green ok/allow, yellow waiting/ask, red down/deny, always with the word too.
- Session: one status row (Studio, Tunnel, Agent); help text only while something is down; Kick, log, Copy Invite, Quit. The log holds tool calls, admission events and errors only. No URL on screen.
- Permissions: click or arrows cycle a rule; set all.
- Settings: Auto Update, Ask Timeout, Save Logs To File (off), Copy Invite On Start (on), cloudflared path and version, app version, Check For Updates.
- Popups for accept/deny, approvals, updates, first launch.
- Selecting a log entry shows full arguments and result, with Copy and Back. The approval popup uses the same view.
- Small hand-written Luau highlighter (keywords, strings including [[ ]], comments including long ones, numbers, Roblox globals). No syntax highlighting library.
- Control characters from the agent are shown as visible symbols, never sent to the terminal.
- Redraw only on change, except the key bar marquee while it does not fit. When it fits it does not move.

### Updates
- Off by default; ask on first ever launch. When on, check GitHub releases, prompt before installing, then open the new version. With no releases published yet, say so (GitHub answers 404).
- GitHub Actions builds the releases and publishes a SHA-256; verify it before running. No signature verification.
