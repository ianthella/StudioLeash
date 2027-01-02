# Phase 6 red team report

Findings from attacking a local debug build of StudioLeash on Linux
against the fake Studio MCP server (`fake_studio_mcp`) and fake
`cloudflared` scripts. No real Roblox Studio, no real tunnel, and no
Windows machine were used. Windows-only behaviour (job object, named
mutex, `CREATE_NEW_CONSOLE`, real clipboard) is code-read only and is
marked as such where it matters.

Method, per `AGENTS.md`: the Roblox Studio MCP docs page
(https://create.roblox.com/docs/studio/mcp) was read in full before
the MCP tests. It confirms the real Studio server is a local stdio
process, the tool list is dynamic (for example `script_read`,
`execute_luau`, `open_place`), and every real tool call carries a
`studio_id` argument naming the Studio instance to target. The rmcp
repository page (https://github.com/modelcontextprotocol/rust-sdk)
was also fetched; protocol conclusions below rest on wire behaviour
against the pinned rmcp 3.17.1 plus that material, not on memory.

Test groups run: auth and admission, lookalike tool names and
protocol oddities, admission abuse and body sizes, approval display
and key leakage, test environment variables and planted files,
`cloudflared` discovery and verification, hostile fake Studio,
TUI screen and saved log under a pty, routing matrix, and shutdown
and child-process survival. One early group had two flawed cases
(duplicate and missing `Accept` handling); those were rerun cleanly
with raw single-header requests and the rerun results are the ones
reported here.

## Instructed fix done first

`launch_new` in `src/updater.rs` started the updated exe in the old
console, so it died when that console closed. It now tries
`CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_CONSOLE` first and plain
`CREATE_NEW_CONSOLE` second, keeping the new console either way. This
code is `#[cfg(windows)]` only; the Linux sandbox cannot compile it.
CI on windows-latest is the verification. No other fixes were made in
this phase, per the phase scope.

## Severity key

- High: defeats a core control (one instance, approval, key secrecy)
  by a realistic path. Preconditions are stated.
- Medium: breaks a promise in `master.md`, can mislead the operator
  into approving the wrong thing, or can leak a secret under
  plausible conditions.
- Low: limited impact, needs a local plant or a compromised
  component, or is an availability problem.
- Info: accepted design, residual risk worth recording, or a
  hardening note with no proven exploit.

No unauthenticated remote bypass was found: no way to list or call
tools without a session key, and no lookalike tool name, batch,
notification, method, or protocol trick got a call executed without
its rule or an approval. The serious items are local-process and
display-integrity problems.

## Phase 7 fix status

Phase 7 (blue team) fixed RT-01 to RT-17. RT-18 is intended
behaviour and was left alone, per the owner. Each fix has a test
that fails without it; test names are below. Two findings carry an
honest remainder, noted in their lines.

- RT-01 Fixed. `STUDIOLEASH_INSTANCE_NAME` and
  `STUDIOLEASH_DATA_DIR` are read only in debug builds, so a
  release build cannot be pointed at a second instance or a
  chosen data folder. Tests: `the_test_env_var_is_read_only_in_debug_builds`
  (instance), `the_data_dir_env_var_is_read_only_in_debug_builds`.
- RT-02 Fixed. The saved-log redactor now hides the exact join and
  session keys wherever they appear (JSON, headers, query strings,
  bare), any `http://` or `https://` URL anywhere in a line, bare
  trycloudflare hosts, and any hex run of 32 or more characters
  whole. Tests: `a_session_key_in_embedded_forms_is_removed`,
  `a_local_url_in_embedded_form_is_removed`.
- RT-03 Fixed. Approval and log-detail views escape names and
  argument text faithfully (`\u{...}` encoding, JSON-quoted keys
  and single-line values, a `| ` gutter for multi-line values), so
  the name shown is the name that runs and arguments cannot spoof
  extra fields. Permissions rows and log lines show the same
  escaped names. Tests: `argument_text_cannot_spoof_extra_fields`,
  `escaping_keeps_names_distinct`, approval display test.
- RT-04 Fixed per owner decision. A timed-out call answers at
  once, but the one-call gate stays held until Studio actually
  answers; the Session tab shows the call as still running, and
  Reconnect Studio (button, `R` key, or the console `reconnect`
  command) closes the Studio connection to release the gate. The
  timeout message says all of this. Tests:
  `hung_tool_call_times_out_and_holds_the_gate_until_reconnect`,
  `call_activity_tracks_one_call_at_a_time`.
- RT-05 Fixed per owner decision. Admission has a session
  generation that a kick bumps. A running call watches it: a kick
  ends the answer at once with no Studio result, the call keeps
  the gate until Studio finishes, the Session tab shows it as
  still running, and its late record says the result was not sent
  to the kicked agent. Tests:
  `kick_during_a_running_call_sends_no_result_and_keeps_the_gate`,
  `kick_moves_the_generation_and_notifies_watchers`.
- RT-06 Fixed. Studio stderr is piped and drained into the log
  line by line, sanitized and capped, instead of being inherited
  by our console. Studio's server name and protocol text and
  spawn errors are sanitized before logging; upstream call errors
  are logged in debug-escaped form. Test: `stderr_lines_are_sanitized_and_cut`.
- RT-07 Fixed. The missed invisible and bidirectional ranges are
  now treated as unsafe by the sanitizer and rejected in agent
  names. Tests: `missed_invisible_and_bidi_characters_become_visible`,
  `agent_names_with_the_missed_characters_are_rejected`.
- RT-08 Fixed for downloads, per owner decision. Installing
  cloudflared verifies the downloaded bytes against the SHA-256
  digest GitHub publishes for the release asset and refuses to
  install on a missing digest or a mismatch. PATH directory
  checks are canonicalized, so symlinks and alternate spellings
  of the current folder no longer pass. Tests:
  `asset_digest_must_be_a_sha256_hex_digest`,
  `a_download_whose_hash_mismatches_is_refused`,
  `a_symlink_to_the_current_dir_is_not_an_allowed_path_dir`.
  Remainder, by design: a cloudflared the user locates by hand or
  that is already on PATH is still trusted after a `--version`
  check. There is no published digest to check such a binary
  against, and the owner chose the digest check for the download
  path.
- RT-09 Fixed. Tunnel URL parsing takes the origin from forms
  with a trailing path, query, fragment, or sentence dot, and the
  line sanitizer hides every URL (tunnel or not, http or https).
  Tests: `parses_trycloudflare_url`, `sanitize_hides_url`.
- RT-10 Fixed. A rules file with no `version` field is corrupt
  and every rule falls back to Ask. Test:
  `a_rules_file_with_no_version_is_corrupt`.
- RT-11 Fixed. Tool names are stored exactly as Studio sent them,
  so rules key on the raw name; names longer than 256 characters
  are never persisted and cannot brick the file, and registration
  stops at the entry cap. Tests:
  `a_hostile_tool_name_keeps_its_own_raw_rule`,
  `an_overlong_tool_name_cannot_brick_the_file`.
- RT-12 Fixed. Registration deadlines run from the request start,
  body included, so a slow-dripped body cannot stretch the wait.
  Repeated wrong join keys slow the reply down (after 3 failures,
  doubling to a 2 second cap; a correct key resets). Repeated
  denials or timeouts in a 10 second window put registration on a
  3 second cooldown. A name equal to the join key is refused.
  Tests: `failed_join_keys_slow_down_and_a_good_key_resets`,
  `repeated_denials_put_registration_on_cooldown`,
  `a_slow_request_deadline_starts_at_request_start`,
  `a_name_equal_to_the_join_key_is_recognised`. Remainder: after
  presenting the correct key, replies still distinguish closed,
  pending, and cooldown states. That is usable feedback for an
  honest agent and is now behind the delay and cooldown; someone
  without the key gets one uniform slowed 401.
- RT-13 Fixed. Release parsing requires boolean `draft` and
  `prerelease` fields, rejects tags with build metadata, pins
  asset URLs to the exact published shape for the release tag and
  asset name, and reads only the named checksum line. Tests:
  `a_release_missing_draft_or_prerelease_fields_is_refused`,
  `a_tag_with_build_metadata_is_refused`,
  `asset_urls_must_match_the_exact_published_shape`,
  `a_bare_hash_line_never_wins_over_the_named_line`.
- RT-14 Fixed. Atomic writes (rules, settings, updater staging)
  go through a uniquely named `create_new` staging file, so a
  planted symlink at a predictable temp name is not written
  through. Tests: `a_planted_symlink_at_the_temp_name_is_not_written_through`,
  `staging_does_not_write_through_a_planted_symlink`.
- RT-15 Fixed. In console mode a Ctrl-C flips the shared shutdown
  flag directly, beside the server's own graceful shutdown, and
  the approval echo task now exits on shutdown instead of being
  aborted after a 5 second wait. All console tasks select on the
  shutdown flag, so shutdown no longer runs tasks one after
  another.
- RT-16 Fixed. A hung `cloudflared --version` child is killed and
  reaped at its deadline instead of being leaked behind a timed
  out recv. The tunnel supervisor runs cloudflared in its own
  process group on Unix and signals the group; on Windows the job
  object covers the tree. Test (Unix):
  `a_hung_version_child_is_killed_on_timeout`. The Windows job
  path remains code-read only (see the untested list in
  `agents/handoff.md`).
- RT-17 Fixed. An update wait pid is honoured only beside the
  `.old` file a swap leaves, and `.old` cleanup runs only after
  this launch holds the one-instance lock, so a rejected
  duplicate launch deletes nothing. Test:
  `a_wait_pid_is_honoured_only_beside_a_swapped_old_exe`.
- RT-18 Intended. Left alone, per the owner.

Also from the owner, outside the findings: Ask Timeout changes
in Settings now apply to the next call immediately instead of at
the next start. Test: `a_live_ask_timeout_change_applies_at_once`.

## Findings

### RT-01 High (local process required): test instance-name env var defeats the one-instance lock in shipped code

Where: `src/single_instance.rs` `instance_suffix()`, read
unconditionally from `STUDIOLEASH_INSTANCE_NAME`. The sibling
`STUDIOLEASH_DATA_DIR` (`src/tunnel.rs` `app_data_dir()`) is likewise
read unconditionally. Neither is behind `cfg(debug_assertions)` or a
test feature, so the release build contains the same code paths.

Reproduction (debug build and release build, Linux; the release
binary was built locally and tested the same way):

1. Start `studioleash --no-tui --no-tunnel --studio-command <fake>`
   with no instance env. It locks the default instance.
2. Start a second copy with `STUDIOLEASH_INSTANCE_NAME=second`.
   The second copy starts normally and listens on its own port.
   Without the variable the same second copy exits 1 with
   "StudioLeash is already running." Confirmed on the release
   binary: second copy without the variable exited 1, second copy
   with `=second` ran alongside the first.
3. Collisions are also lossy: with instance name `ab` running, a
   launch with `a/b` is rejected (both clean to `ab`), and with the
   default instance running, `!!!` collides too (cleans to empty,
   which means the default). The cleaning itself is not a bypass;
   the variable is.

Impact: the master promise is one app instance and one admitted
agent, in the operator's visible window. Any local process that can
launch the exe can instead launch a second, invisible instance with
this variable set, read the join key from that instance's own
console output (`--no-tui` prints it), register, and type `accept`
to its own stdin, because in console mode the process that owns
stdin owns the decision. That second instance makes its own
connection to Studio. The operator's main window shows no agent.
`STUDIOLEASH_DATA_DIR` additionally lets such a launch load
`permissions.json`, `settings.json`, and the saved `cloudflared`
path from a folder of the launcher's choosing. This needs local
code execution as the user, which is exactly the hostile-local-
process case in the phase scope, so it is not theoretical there.

### RT-02 Medium: saved log leaks session keys and local URLs in embedded forms

Where: `src/saved_log.rs` `redact()` / `redact_token()`, fed only the
join key as an exact secret (`src/main.rs` `join_key_secrets()`).
The promise is that saved logs never hold keys or the tunnel URL.

Reproduction (library probe plus live TUI run with "Save Logs To
File" on):

1. A standalone 64-hex session key is redacted. So is the join key
   in any position, because exact replacement runs first.
2. Embed the session key with alphanumeric neighbours and it
   survives verbatim: `key=<session>`, `x<session>y`,
   `<session>x`, `"session_key":"<session>"`,
   `Bearer<session>` (no space), `key:<session>`, and a 65-hex run
   starting with the key. A live run confirmed this: a tool named
   `x<session>y` put the full session key in the saved log line
   `Approved "x<64hex>y". It runs now.`, and a tunnel probe line
   carrying `x<'b'*64>y` was written to the log unchanged.
3. A local URL survives too: `url=http://127.0.0.1:9999/mcp` was
   written unchanged, because the token does not start with
   `http://` after punctuation peeling. Standalone `https://...`
   URLs and any token containing `trycloudflare.com` are redacted.

Impact: anyone who later obtains `studioleash.log` (shared folder,
support bundle, backup) can recover a session key that the design
says is never in the file. The key is still live if the session is
live. The join key does not leak this way; the gap is specifically
the session key, which the TUI path never passes to the redactor as
an exact secret, plus non-`http` prefixed URLs. Splitting the key
with a space, newline, or `?` also survives redaction, but only as
two halves, which a reader can still join.

Related screen behaviour, by design but worth recording: in console
mode the startup banner prints the join key and the full local
invite, so an agent that registers with its name set to the join key
also puts the join key on the operator's console and, in the TUI,
into the admitted-agent status line. The saved log redacts that
specific line correctly. In the approval popup, a session or join
key placed by the agent inside its own arguments is shown in full;
that is the agent showing the operator its own key, and the same
text then appears in console record lines when a tool result echoes
it. The saved-log leak above is the part that breaks a promise.

### RT-03 Medium: approval display can be spoofed; the name shown is not always the name that runs

Where: `src/log_view.rs` `arguments_detail_lines()` prints keys and
string values by raw insertion into a JSON-looking frame
(`"{safe_key}": "{one}"`) with no JSON escaping, and
`src/approval.rs` `describe_request()` stores the sanitized tool
name for display while the bridge executes the original request.

Reproduction (admitted agent, Ask rule tool, console approval echo):

1. Argument value `safe", "admin": true` is displayed as two
   fields: `"code": "safe", "admin": true"`.
2. A value containing a newline followed by `"admin": true,` puts a
   fake field on its own following line.
3. Two distinct argument keys that sanitize to the same text (for
   example `a<BEL>b` and `a?b`) display as the same key twice:
   `"a?b": 1, "a?b": 2`. A key containing a quote displays as
   `"a"b": 1`.
4. A Studio tool actually named `danger<BEL>tool` shows in the
   approval as `danger?tool`; approving it executes the raw BEL
   name upstream, confirmed by the fake Studio reporting the name
   it received.

Impact: the core safeguard held (the original request object is
untouched; approving ran exactly what was submitted, and nothing
ran without approval). But Ask is the operator's last chance to
judge a call, and the rendering can make harmful arguments look
like innocent extra fields, or make the tool on screen differ from
the tool that executes. An admitted hostile agent profits from
RT-03 directly; it needs no other bug. The TUI mitigates part of
this by only offering Allow after the whole request has been
scrolled into view, but the spoofed lines are inside the scrolled
text, so scrolling does not fix the rendering.

### RT-04 Medium: a timed-out tool call frees the one-call gate while Studio may still be running it

Where: `src/bridge.rs` `call_tool()` holds the call-gate permit
across `tokio::time::timeout(...)`; on timeout the future and the
permit drop together (the code comment says so plainly). The same
shape exists on the approved-call path.

Reproduction:

1. Rule `sleep=allow`, tool timeout 1 second. Call `sleep` with
   3000 ms. At 1.00 s the agent gets the timeout text, which honestly
   says the call may still be running in Studio.
2. Immediately call `echo`. It executes at once and returns, while
   the fake Studio is still inside the first call, with about 2 s
   left.

Impact: the master promise is one tool call at a time with overlaps
rejected. After any timeout, the next call overlaps the previous
one inside Studio, where the pair can interfere (a Luau edit racing
the timed-out Luau execution). The timeout message warns the agent
to check before retrying, which is the right message, but the gate
itself does not enforce the promise it is named for. Note the abuse
shape: an admitted agent can deliberately time out cheap calls to
run Studio work concurrently with a later approved call.

### RT-05 Medium: kick and disconnect do not stop an already-approved call

Where: `src/bridge.rs` checks cancellation only while waiting for
approval. Once `call_tool_once` starts, nothing re-checks admission
state; `src/admission.rs` `kick()` voids keys and cancels a waiting
approval, which is all it can cancel.

Reproduction:

1. Admit an agent. Approve a `sleep 2500` call as the operator.
2. 0.4 s into execution, kick. The console says both keys voided
   and prints a new join key.
3. The call still completes at 3.15 s and its result is delivered
   on the kicked agent's request. The record line is written after
   the kick lines.

Impact: kick reads as "stop this agent now", and for waiting
approvals it is. For a running approved call (`execute_luau` can
run long), kick changes nothing until the call ends: Studio work
continues and the kicked agent receives the result. Future requests
fail correctly with 401, and the gate stays held, so a newly
admitted agent cannot overlap the kicked call; both halves of that
sentence matter.

### RT-06 Low: raw terminal characters reach the operator terminal from Studio and from upstream error text

Where: `src/studio_supervisor.rs` prints the upstream
`serverInfo` name and protocol version into the log line with no
sanitization. The Studio child inherits the app's stderr
(`src/studio.rs` `spawn()` configures stdin/stdout for the child
process transport and leaves stderr inherited). Tracing lines in
`src/bridge.rs` print upstream error text (`{err}`) raw in one
place.

Reproduction:

1. Fake Studio with `serverInfo.name` containing ESC `[31m` and
   U+202E: the console line arrives as
   `Studio connected (evil<ESC>[31mRED<U+202E>INJECTED, 2026-07-28).`
   with both characters raw.
2. Fake Studio writing `ESC[41mSTDERR-INJECT-MARKER` to its stderr:
   the bytes appear verbatim in the app's stderr file.
3. Admitted agent calls a planted-allow tool named with U+202E that
   the fake Studio does not know; the fake echoes the name in its
   `-32602` error. The bridge WARN line on stderr contains the raw
   U+202E byte. (The parallel Debug-formatted line escapes it; the
   stdout record line sanitizes it to `?`.)

Impact: the master promise is that control characters are shown as
visible symbols and never sent to the terminal. Three paths break
it, all needing a hostile or buggy Studio-side component, or an
agent-supplied name that Studio echoes back in an error. A fake or
compromised Studio command is a local-process trust question, but
the app's own documents treat Studio output as hostile, so the
paths are worth closing. The TUI log view sanitizes what it renders
through the same missed character set as RT-07.

### RT-07 Low: sanitize and name validation miss a set of invisible and bidirectional characters

Where: `src/markup.rs` `visible_symbol()` covers C0/C1 controls,
U+200B..U+200F, U+202A..U+202E, U+2060..U+2064, U+2066..U+206F,
U+FEFF, and U+FFF9..U+FFFB. Probes confirm these pass through
unchanged and pass `validate_agent_name()`: U+061C (Arabic letter
mark, a bidi control), U+E0041 and other tag characters
(U+E0001, U+E0020..U+E007F range), U+2028 and U+2029 (line and
paragraph separators), U+00AD (soft hyphen), U+180E, U+2065, and
U+1D173. Registration attempts using these characters pended
normally where the covered characters were rejected with 400.

Impact: names and displayed text can carry characters that reorder
or invisibly alter what the operator reads, and U+2028/U+2029 can
break the one-line shape of log and console entries. Each item is
minor alone; together they are the difference between the stated
rule ("zero width and bidirectional formatting characters all
become visible symbols") and the implemented ranges. Combining
marks such as U+0301 were also left alone; those are ordinary text
characters and are not counted as a finding.

### RT-08 Medium (local plant required): cloudflared verification accepts any executable that prints something

Where: `src/tunnel.rs` `verify_cloudflared()` runs `path
--version` and accepts exit 0 with any non-empty first output
line. `path_dir_allowed()` compares PATH entries lexically against
the current directory. `install_cloudflared()` downloads the
release asset selected with no host check and no checksum, then
applies the same `--version` check.

Reproduction:

1. A fake `cloudflared` printing `totally-not-cloudflared 9.9.9`
   and exiting 0 passes verification and is executed as the tunnel
   (`tunnel --url http://127.0.0.1:<port>`), including when it is
   the explicit candidate, the saved-path file's target, or found
   through PATH.
2. `PATH=.` and an empty PATH entry correctly do not execute a
   `cloudflared` in the current folder. But `PATH=<cwd>/sub/..`
   and a symlink-to-cwd PATH entry both execute the current
   folder's fake, because the lexical comparison never normalizes
   `sub/..` or resolves the symlink. The promised "never the
   current folder" holds only for the plain spellings.
3. `select_windows_asset()` returns whatever
   `browser_download_url` the release JSON carries, for example
   `https://example.com/evil.exe`, and the installer downloads and
   later runs it subject only to the `--version` check above.

Impact: a planted executable in the data folder, the saved path,
or a spelling-variant PATH entry runs without any prompt. Planting
any of those already needs write access as the user, which caps
the severity, but the verification step was the designed barrier
and it verifies almost nothing. The installer path is the sharper
edge: unlike the updater, the `cloudflared` download has no
integrity check at all, so a spoofed or compromised release
response becomes code execution at next tunnel start.

### RT-09 Low: tunnel URL hiding misses common line shapes

Where: `src/tunnel.rs` `parse_tunnel_url()` accepts only a
candidate ending exactly in `.trycloudflare.com` with no path,
query, or trailing punctuation, and `sanitize_tunnel_line()`
replaces only the first parsed URL.

Reproduction (fake `cloudflared` output lines, console and TUI):

1. `Visit: https://fake-one.trycloudflare.com/path` prints verbatim.
2. `trailing comma https://fake-two.trycloudflare.com, done` and
   the same URL ending with a period or `?x=1` print verbatim.
3. A line with two URLs hides only the first.

Impact: the tunnel URL is meant never to appear on screen. Genuine
cloudflared lines of the documented parenthesis shape are hidden
correctly; these variants are the unexpected shapes, which is
where a leak will eventually happen when cloudflared changes its
output. A leaked URL alone does not admit anyone (the join key is
still needed), but combined with RT-12 it invites registration
spam, and it breaks the stated promise. The saved log's redactor
does hide `trycloudflare.com` hosts in these shapes; the screen
path is the weaker one.

### RT-10 Low: a rules file with no version is trusted as-is

Where: `src/permissions.rs` `parse_rules()` checks the version
only when the field is present
(`if let Some(version) = object.get("version")`).

Reproduction: `{"rules":{"echo":"allow"}}` with no version loads
with `echo` Allowed, and an admitted agent's `echo` call executes
instantly. `version: 99`, `version: null`, and `version: "1"` are
all correctly treated as corrupt (everything Asks). Duplicate keys
in the file resolve last-wins, which is ordinary JSON behaviour
and not itself a finding.

Impact: the file format's version gate is fail-open for exactly
one shape, the missing field. Writing the data folder already
takes local write access, so this is not a privilege boundary by
itself; it matters if a future version writes a new shape and an
old build reads it, or if any other tool in the chain produces
versionless files. The fix direction is to require the field, as
the corrupt-file tests already assume for other bad shapes.

### RT-11 Low: hostile Studio tool names collapse in the rules store, and a long name bricks the rules file

Where: `src/bridge.rs` `register_tools()` sanitizes names before
storing them as rule keys, while call-time lookup uses the raw
requested name. `src/permissions.rs` `register_tool()` does no
length check, but `parse_rules()` rejects names over 256
characters on load.

Reproduction:

1. Fake Studio lists both `danger<BEL>tool` and `danger?tool`.
   The rules file ends up with one row, `danger?tool`. Approving
   the BEL tool shows `danger?tool` (see RT-03) and runs the BEL
   name. Setting that row to Deny does not deny the BEL tool: its
   raw name misses the key and falls back to Ask, prompting on
   every call forever. Setting it to Allow likewise does not allow
   the BEL tool. (The failure direction is safe: Ask, never silent
   Allow. Two names differing only in unsafe characters cannot
   collapse onto a plain trusted name such as `echo`, because
   sanitization replaces with `?` rather than deleting.)
2. Fake Studio lists a 300-character tool name. `tools/list`
   writes it into `permissions.json` unchecked. On the next start
   the whole file is treated as corrupt: a
   `permissions.json.corrupt` copy is made, every existing rule
   (including an Allow) stops applying, and calls Ask instead.

Impact: one hostile or buggy Studio tool list can permanently
disable a tool's Deny, spam the operator with unanswerable Ask
prompts, or wipe the effect of the entire rules file until the
user intervenes. All outcomes fail toward Ask, so this is
availability and operator-trust damage, not a bypass.

### RT-12 Low: admission has no rate limit, answers state oracles, and the register timeout starts late

Where: `src/server.rs` `register()` reads and validates the body
before `Admission::begin_register()`, which is where the register
deadline is set (`src/admission.rs`). No delay, counter, or
lockout exists on failed attempts in either handler.

Reproduction:

1. Thirty wrong-join-key registrations complete in 0.02 s, all
   401, no slowdown.
2. While an agent is admitted, a request with the valid join key
   gets 403 "Registration is closed" and a wrong key gets 401: to
   a holder of the join key, the two codes confirm admission
   state. While a registration pends, valid gets 409 and wrong
   gets 401 (authentication runs first, which is correct).
3. After a deny, the same join key can register again at once,
   repeatedly. There is no cooldown or blocklist. A name equal to
   the join key itself is accepted and pends.
4. A 27-byte register body dripped over 6.8 s with a 3 s register
   timeout still pends after completion and can be denied at 7.6 s;
   the timeout never covered the drip. The seat is not taken during
   the drip (a competing complete registration pended first), so
   this delays only the dripping request itself.

Impact: the join key is 256 bits of `getrandom` output, so online
guessing is not the concern. The concerns are popup spam by an
invited-but-hostile agent (deny costs it nothing), a live admission
state oracle for join-key holders, and slow-body behaviour that
does not match the documented timeout. The axum server also runs
with no connection or header timeouts of its own; 120 idle raw
connections did not disturb service in testing, and each register
body is capped at 64 KiB, so this stayed theoretical at test
scale.

### RT-13 Low: updater accepts URL shapes outside the intended pattern, and its checksum reader takes the first bare hash

Where: `src/updater.rs` `asset_url()` checks only
`url.starts_with(DOWNLOAD_PREFIX)`. `parse_checksum()` accepts a
bare hash line with no filename. Downloads follow whatever
redirects ureq follows by default; no redirect policy is set in
`crate::tunnel::http_agent()`.

Reproduction (library probes against the parse functions):

1. Accepted asset URLs include a traversal form
   (`.../releases/download/../../evil/StudioLeash.exe`), a query
   suffix (`StudioLeash.exe?dl=1`), and a `v@evil.example` path
   segment. Rejected, correctly: `http://` scheme, an uppercase
   host spelling, and the `github.com@evil.example`
   userinfo trick. The host really is `github.com` in the accepted
   odd shapes; whether GitHub serves anything at the traversed
   path is GitHub's answer, not proven either way here.
2. A checksum file whose first line is a bare hash wins over a
   later correctly named line for the exe.
3. A release object with the `draft`/`prerelease` fields missing
   or null is treated as publishable; only exact `true` excludes.
   A tag with build metadata (`v0.2.0+999`) parses as a version.

Impact: the SHA-256 check still binds the downloaded exe to the
checksum asset from the same release, and both travel over TLS
from GitHub, so these gaps need a compromised or spoofed release
response to matter, at which point the attacker likely owns the
legitimate assets anyway. Recorded as hardening: parse the URL
and pin scheme, host, and path shape; require the named checksum
line; require the draft/prerelease fields to be present booleans.
The master file already accepts that there is no signature check.

### RT-14 Low: file staging follows planted symlinks

Where: `src/permissions.rs` `write_atomic()` writes
`permissions.json.tmp` with `std::fs::write` before renaming.
`src/updater.rs` `stage()` creates `StudioLeash.exe.new` the same
way. The rename half of both is safe: a symlinked
`permissions.json` itself is replaced by the rename, target
untouched, confirmed live.

Reproduction:

1. Plant `permissions.json.tmp` as a symlink to a victim file,
   then trigger any rules save (a `tools/list` suffices). The
   victim is overwritten with the rules JSON; the real
   `permissions.json` is then correct.
2. Plant `StudioLeash.exe.new` as a symlink to a victim file and
   stage an update through the library path: the victim receives
   the staged bytes.

Impact: a local process that can plant a symlink in the data
folder or beside the exe chooses what later gets overwritten when
the user saves rules or installs an update. On Windows, creating
symlinks is restricted, which lowers this further; recording it
because the pattern (fixed temp name, truncating create) is the
same one a junction or a synced-folder plant would use. Writing
through a pre-existing regular temp file has the same shape.

### RT-15 Low: console-mode Ctrl-C shutdown is slow and can hang with stdin open

Where: `src/main.rs` `run_console()` awaits `server::serve()`,
whose graceful shutdown listens for ctrl-c; afterwards
`finish_task()` gives each task 5 s in sequence, and the console
approval echo task has no shutdown exit of its own (it ends only
when its log sends fail or the 5 s abort lands).

Reproduction (Linux debug build, stdin as a pipe, as in the test
harness):

1. Idle server, stdin pipe open: SIGINT does not exit the process
   within 25 s in two trials and not within 70 s in a third.
2. Close stdin 0.2 s after SIGINT: exit 0 at about 10.2 s.
3. Close stdin 12 s after SIGINT: the process had already died
   with signal status in the interim trial shape; SIGTERM in all
   trials exits immediately.

Impact: an operator pressing Ctrl-C in console mode can be left
with a server that appears to ignore them, reaching for a force
kill. On Windows the job object still reaps children when the
process finally dies, and a real terminal's Ctrl-C also interacts
with the terminal itself, so the pipe-stdin hang may not reproduce
exactly on a desktop; the roughly 10 s floor with stdin closed is
in the code (two sequential 5 s task finishes) and will. TUI quit
with `q` was clean (exit 0) in testing.

### RT-16 Low: child processes can outlive the app on the paths the job object does not cover (Linux-observed)

Where: `src/tunnel.rs` `verify_cloudflared()` spawns the candidate
on a detached thread running `Command::output()`; on the 10 s
timeout the thread and child are abandoned.

Reproduction:

1. A fake `cloudflared` whose `--version` hangs forever: after the
   timeout and app start, the hanging fake processes are still
   alive (two were listed). Each retry spawns another.
2. A fake `cloudflared` that spawns its own `sleep 120` child:
   after the server is SIGKILLed, the grandchild survives orphaned
   (ppid 1), while the fake Studio child dies on stdin EOF. The
   tunnel supervisor kills only its direct child
   (`child.kill()`), never the tree. F1's plain SIGINT stop left
   nothing behind in its trial.
3. With a graceful tunnel shutdown, the direct `cloudflared`
   child is killed and waited for, as coded.

Impact: on Windows the kill-on-close job is expected to reap
these, and that expectation is unverified from Linux; the
`--version` hang also leaks inside the job until the app exits.
Recorded so the Windows behaviour gets an explicit check (close
the window with a hung fake in place) rather than assumed.

### RT-17 Info: startup side effects reachable by any launch

Where: `src/main.rs` `run()` calls `updater::cleanup_old()`
before taking the instance lock, and `--update-wait-pid` is
accepted from the command line with a 60 s wait.

Reproduction: a dummy `StudioLeash.exe.old` beside the exe is
deleted by a normal launch and equally by a second launch that is
then rejected as "already running". A launch with
`--update-wait-pid <pid-of-a-sleep>` waits until that process
dies, then starts normally.

Impact: trivial. Any launch (including a rejected duplicate)
deletes the `.old` file beside the exe, whoever put it there, and
any local launch can park a copy for up to a minute waiting on an
arbitrary pid. Neither reaches the network or the rules; noted
for completeness because both are unconditional in shipped code.

### RT-18 Info: the join key is placed on the clipboard automatically

Where: `src/tunnel.rs` copies the invite (tunnel URL plus join
key) on first tunnel-up when the setting is on (the default), and
`src/main.rs` copies a fresh invite after a kick. On Windows any
local process can read the clipboard without elevation, and the
contents persist after the app exits until something overwrites
them.

Evidence limit: clipboard contents could not be read back under
the Xvfb test desktop (the log said "Invite copied to clipboard"
while a reader helper got nothing), so this finding is from code
reading plus the log lines, not from captured clipboard text.
Impact is bounded by design intent (the operator asked for copy on
start, and can turn it off), and the session key still never goes
to the clipboard from these paths.

## Tested and held

These were attacked and behaved as designed; recorded so phase 7
does not re-test them blind.

- Authentication: no-auth `GET`/`POST /mcp` answers 401 with the
  exact `Unauthorized` fingerprint. The join key does not open
  `/mcp` before or after admission; uppercase session hex fails;
  wrong join keys fail immediately (see RT-12 for the rate point).
  Join and session keys are different 64-hex values. Bearer parsing
  accepts case-insensitive scheme and extra spaces, rejects a tab
  separator; a trailing word becomes part of the token and fails.
- Admission races: a second valid registration while one pends
  gets 409; auth runs before the pending check (wrong key gets
  401). Deny frees the seat instantly and the same join key can
  retry; accept closes registration (403 for the valid join key).
  A ghost client that disconnects while pending frees the seat
  ("denied. The seat is free.") and a late `accept` is a no-op.
- Tool-call gating: lookalike names (`ECHO`, `Echo`, `echo `,
  ` echo`, `echo<ZWSP>`, `echo<BEL>`, `echo/`, `./echo`, embedded
  NUL, `echo\r`, non-breaking space, emoji variants) under an
  `echo=allow` rule all fell to Ask timeout, never executed. The
  same under `echo=deny` also Asked rather than executing. Unknown
  tools Ask. An early `allow` inside the half-second grace is
  ignored with the stated message. While an Ask pends or a call
  runs, further calls get the busy error at once, not a queue.
  `tools/list` stays responsive during a running call.
- Malformed calls: missing or non-object params, numeric or array
  name, non-object arguments all answer `-32602` without executing.
  An empty-string name is treated as an (unknown) Ask tool, not a
  bypass. Duplicate `name` keys answer `-32602`; duplicate
  `arguments` keys take the last value; duplicate JSON-RPC `id`
  answers 400. Extra top-level fields and `_meta` are ignored.
- Batching and notifications: every batch shape tested (mixed,
  duplicate calls, single-element, empty, garbage members) answers
  400 `-32600` and executes nothing. A `tools/call` sent as a
  notification (no `id`) answers 202 and does not execute.
- Methods and protocol: `ping` answers; `resources/list`,
  `prompts/list`, `logging/setLevel`, `completion/complete`,
  `roots/list`, `sampling/createMessage`, unknown and
  case/space-varied method names all answer `-32601` echoing the
  method. `initialize` echoes the requested version for
  2025-11-25, 2025-06-18, 2025-03-26, and 2024-11-05, and falls
  back to 2025-11-25 for future or unknown values including empty.
  A mismatched `MCP-Protocol-Version` header on `initialize`
  answers 400 naming both values; an unknown header version on
  other calls answers 400. No `initialize` is required before
  `tools/list` or `tools/call` (stateless by design). Method plus
  path combinations (`GET`/`DELETE`/`PUT`/`OPTIONS`/`HEAD /mcp`
  with a session) answer 405.
- Media types (rerun cleanly with single headers): missing or
  single-type `Accept` answers 406 ("must accept both
  application/json and text/event-stream", which includes
  rejecting `*/*`); duplicate `Accept` headers merge, so
  json-then-sse across two headers works. Missing, empty, or
  non-JSON `Content-Type` answers 415; charset parameters and case
  variations pass; duplicate types answer as the first one. None
  of these variations changed authentication: an unauthenticated
  `tools/call` with permissive media types still answers 401.
- Routing and headers: 18 path variants (`/mcp/`, `//mcp`,
  percent-encoded, dot segments, uppercase, suffixes) never
  reached the MCP service; with a session they answer 404, without
  one 401. Exact `/register` reaches its handler with any auth
  state; a query string on the exact path is fine. A hostile
  `Host` (`evil.example`, `localhost.evil.example`), hostile or
  `null` `Origin`, and `X-Forwarded-Host` are all ignored, and an
  empty `Host` answers 400. Host allowlisting is disabled on
  purpose (the tunnel rewrites Host); the boundary that held in
  every trial is loopback bind plus the session key, and a browser
  cross-origin caller still needs a preflight it will not get and
  a key it does not have.
- Bodies and concurrency: `/mcp` accepts bodies up to the 4 MiB
  cap (an echo round-trip just under the cap succeeded byte-exact;
  over the cap answers 413). `/register` rejects oversized bodies
  at 64 KiB. A 1 MiB `Authorization` header answers 431 quickly;
  duplicate `Content-Length` answers 400. Slow-dripped bodies
  complete correctly (see RT-12 for the timeout accounting).
  Pipelined requests on one connection are both answered. A 5 MB
  argument under an Ask rule was still not sent (approval timeout
  oracle), so size does not smuggle a call past approval.
- Disconnect paths: disconnecting during Ask cancels promptly
  ("approval cancelled, not sent"), a late `allow` finds nothing
  waiting, and the next call proceeds. Kick during Ask cancels
  the pending call; old session and join keys then answer 401 and
  the new join key differs.
- Keys at rest in code: generation is 32 bytes from `getrandom`,
  hex-encoded; comparison is constant-time over the full token;
  `Key`'s `Debug` prints `Key(***)`. No key value was found in
  stderr tracing during the runs, and the TUI settings screen
  showed a BEL-bearing `--version` string sanitized to `?`.
- Hostile Studio, the parts that held: tool names with control
  characters execute only through their own rule or an approval
  (the raw name is what runs, per RT-03); a `tools/list` from
  Studio cannot grant itself Allow for anything.
- `cloudflared` discovery, the parts that held: plain current
  folder spellings (`PATH=.`, `<cwd>`, `<cwd>/`, empty entry,
  relative entries) never execute a planted binary (RT-08 covers
  the spelling variants that do).
- Rules file, the parts that held: corrupt JSON, unknown rule
  words, non-string rules, empty tool names, `version: 99` all
  leave everything at Ask with a `.corrupt` copy set aside. A
  symlinked `permissions.json` loads, and saves replace the link
  rather than writing through it (RT-14 covers the `.tmp` name).
- Updater, the parts that held: `http://` and userinfo-host asset
  URLs are rejected; the download-verify-stage order in code
  touches nothing on disk before the SHA-256 matches (phase 5
  unit tests cover the swap and rollback). Exploiting RT-13 needs
  more than a malformed string.

## Residual and untested

- Real Roblox Studio and a real tunnel were not used, by design.
  Two consequences: tool arguments in real life include the
  `studio_id` argument the docs describe, which passes through
  verbatim and is shown in approvals like any other argument; rules
  key on tool name only, so an admitted agent can address any
  Studio instance the connected identity can see. And genuine
  cloudflared output lines were approximated with planted lines.
- Windows-only paths (job object reaping, named mutex, the
  `CREATE_NEW_CONSOLE` fix above, real clipboard contents,
  `cloudflared.exe` discovery spellings) need a Windows pass.
  Several findings (RT-08, RT-14, RT-16) change weight there.
- The TUI approval rendering was sampled on a pty screen scrape;
  a by-eye pass on a real desktop may catch visual spoofs the
  scrape flattens (RT-03 formats).
- Library probes for RT-02, RT-07, RT-13, and RT-14 called the
  functions directly; each also has a live-path confirmation
  noted in its entry, except the updater staging symlink, which
  is probe-only.

## Close

Phase 6 asked for findings, not fixes. Nothing here was fixed
except the instructed `launch_new` console change. Phase 7 owns
the fixes; suggested order by severity is RT-01, RT-02, RT-03,
RT-04, RT-05, then the rest.
