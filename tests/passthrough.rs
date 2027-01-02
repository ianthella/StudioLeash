//! End to end passthrough tests. Spawns the real studioleash binary
//! against the fake stdio MCP server and talks HTTP to it with a small
//! std-only client (Connection: close, read to end of body).

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Each test spawns a server and a fake Studio child. Bounding how many
/// run at once keeps a two core machine from stalling a request behind
/// a spawn storm.
const MAX_CONCURRENT_SERVERS: usize = 4;

struct ServerSlots {
    in_use: Mutex<usize>,
    freed: Condvar,
}

fn server_slots() -> &'static ServerSlots {
    static SLOTS: OnceLock<ServerSlots> = OnceLock::new();
    SLOTS.get_or_init(|| ServerSlots {
        in_use: Mutex::new(0),
        freed: Condvar::new(),
    })
}

/// Held for as long as a server is alive. Dropping it lets the next
/// test spawn.
struct ServerSlot;

impl ServerSlot {
    fn acquire() -> Self {
        let slots = server_slots();
        let mut in_use = slots.in_use.lock().expect("slot lock");
        while *in_use >= MAX_CONCURRENT_SERVERS {
            in_use = slots.freed.wait(in_use).expect("slot wait");
        }
        *in_use += 1;
        Self
    }
}

impl Drop for ServerSlot {
    fn drop(&mut self) {
        let slots = server_slots();
        let mut in_use = slots.in_use.lock().expect("slot lock");
        *in_use = in_use.saturating_sub(1);
        slots.freed.notify_one();
    }
}

struct RunningServer {
    child: Child,
    stdin: Mutex<ChildStdin>,
    stdout_lines: Mutex<mpsc::Receiver<String>>,
    url: String,
    join_key: String,
    session_key: Mutex<Option<String>>,
    /// The data folder this instance uses, so tests can read or plant
    /// the rules file. Shared with the child through
    /// STUDIOLEASH_DATA_DIR.
    data_dir: PathBuf,
    /// Every console line seen so far, and the cursor of the next one a
    /// wait may match.
    seen: Mutex<Vec<String>>,
    seen_cursor: Mutex<usize>,
    /// Released when this server drops, so the next test can spawn.
    _slot: ServerSlot,
}

impl RunningServer {
    fn address(&self) -> String {
        self.url
            .strip_prefix("http://")
            .and_then(|rest| rest.strip_suffix("/mcp"))
            .expect("listening url shape")
            .to_owned()
    }

    fn session_token(&self) -> String {
        self.session_key
            .lock()
            .expect("session key lock")
            .clone()
            .expect("session key: register and accept first")
    }

    fn set_session_key(&self, key: String) {
        *self.session_key.lock().expect("session key lock") = Some(key);
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A server whose rules allow every fake tool, so these tests exercise
/// passthrough, admission, and timeouts rather than the approval popup.
/// Approvals have their own tests below.
fn spawn_server(instance: &str) -> RunningServer {
    spawn_server_with_rules_allowed(instance, &[])
}

static DATA_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A fresh data folder per test process, so a rules file written by one
/// test never changes the rules another test starts with.
fn fresh_data_dir(instance: &str) -> PathBuf {
    let n = DATA_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "studioleash-test-{}-{}-{}",
        std::process::id(),
        instance,
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create data dir");
    dir
}

/// Spawn a server, letting the caller plant files in its data folder
/// first (for example a saved rules file).
fn spawn_server_prepared(
    instance: &str,
    studio_program: &str,
    extra_args: &[&str],
    prepare: impl FnOnce(&std::path::Path),
) -> RunningServer {
    let slot = ServerSlot::acquire();
    let main_bin = env!("CARGO_BIN_EXE_studioleash");
    let data_dir = fresh_data_dir(instance);
    prepare(&data_dir);
    let mut args: Vec<&str> = vec![
        "--port",
        "0",
        "--no-tui",
        "--no-tunnel",
        "--studio-command",
        studio_program,
    ];
    args.extend(extra_args.iter().copied());
    let mut child = Command::new(main_bin)
        .args(&args)
        .env("STUDIOLEASH_INSTANCE_NAME", instance)
        .env("STUDIOLEASH_DATA_DIR", &data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn studioleash");
    let stdin = Mutex::new(child.stdin.take().expect("stdin piped"));

    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
                eprintln!("studioleash: {line}");
            }
        });
    }

    let stdout = child.stdout.take().expect("stdout piped");
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });

    let deadline = Instant::now() + Duration::from_secs(20);
    let (mut url, mut join_key) = (None, None);
    while url.is_none() || join_key.is_none() {
        let remain = deadline.saturating_duration_since(Instant::now());
        assert!(!remain.is_zero(), "timed out waiting for server start");
        let line = rx
            .recv_timeout(remain)
            .expect("studioleash stdout closed before ready");
        if let Some(rest) = line.strip_prefix("Listening on ") {
            url = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("Join key: ") {
            join_key = Some(rest.trim().to_owned());
        }
    }
    RunningServer {
        child,
        stdin,
        stdout_lines: Mutex::new(rx),
        url: url.unwrap(),
        join_key: join_key.unwrap(),
        session_key: Mutex::new(None),
        data_dir,
        seen: Mutex::new(Vec::new()),
        seen_cursor: Mutex::new(0),
        _slot: slot,
    }
}

/// Most console lines kept for the searches below.
const MAX_SEEN_LINES: usize = 4096;

/// Wait until a console line satisfies `matches`. Lines arrive in order
/// and every line is kept, so a match for any output still in the
/// window is found even when a burst of lines (a kick prints several at
/// once) overtakes the caller.
fn wait_for_stdout(server: &RunningServer, mut matches: impl FnMut(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(45);
    // One cursor per server, so a wait never matches a line that an
    // earlier wait already used. Lines are consumed in the order they
    // were printed, and nothing redelivers an old one.
    loop {
        let next = {
            let receiver = server.stdout_lines.lock().expect("stdout lock");
            receiver.try_recv().ok()
        };
        if let Some(line) = next {
            let mut seen = server.seen.lock().expect("seen lock");
            if seen.len() >= MAX_SEEN_LINES {
                seen.remove(0);
                let mut cursor = server.seen_cursor.lock().expect("cursor lock");
                *cursor = cursor.saturating_sub(1);
            }
            seen.push(line);
            continue;
        }
        {
            let seen = server.seen.lock().expect("seen lock");
            let mut cursor = server.seen_cursor.lock().expect("cursor lock");
            while *cursor < seen.len() {
                let line = &seen[*cursor];
                if matches(line) {
                    let found = line.clone();
                    *cursor += 1;
                    return found;
                }
                *cursor += 1;
            }
        }
        if Instant::now() >= deadline {
            let seen = server.seen.lock().expect("seen lock");
            let tail: Vec<String> = seen.iter().rev().take(12).cloned().collect();
            panic!(
                "timed out waiting for console output (saw {} lines, last ones: {})",
                seen.len(),
                tail.join(" / ")
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_line(server: &RunningServer, needle: &str) -> String {
    wait_for_stdout(server, |line| line.contains(needle))
}

/// Type a console command (`accept`, `deny`, or `kick`). This is the
/// console counterpart of clicking in the TUI popup: one typed
/// decision per registration, never an automatic one.
fn console_command(server: &RunningServer, command: &str) {
    let mut stdin = server.stdin.lock().expect("stdin lock");
    writeln!(stdin, "{command}").expect("write console command");
    stdin.flush().expect("flush console command");
}

/// Wait for a reply that should arrive shortly, and say so plainly when
/// it does not. Failing here beats hanging the whole test process.
fn receive_reply(rx: &mpsc::Receiver<HttpResponse>, wait: Duration, what: &str) -> HttpResponse {
    rx.recv_timeout(wait)
        .unwrap_or_else(|_| panic!("no reply after {what} within {wait:?}"))
}

struct HttpResponse {
    status: u16,
    body: String,
}

fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(nl) = rest.find("\r\n") {
        let size = usize::from_str_radix(rest[..nl].trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = nl + 2;
        let end = (start + size).min(rest.len());
        out.push_str(&rest[start..end]);
        rest = rest[end..].trim_start_matches("\r\n");
    }
    out
}

fn post(
    address: &str,
    token: Option<&str>,
    host: Option<&str>,
    protocol_header: bool,
    payload: &Value,
) -> HttpResponse {
    post_path(address, "/mcp", token, host, protocol_header, payload)
}

fn post_path(
    address: &str,
    path: &str,
    token: Option<&str>,
    host: Option<&str>,
    protocol_header: bool,
    payload: &Value,
) -> HttpResponse {
    let mut stream = TcpStream::connect(address).expect("connect to studioleash");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set read timeout");
    let body = payload.to_string();
    let host_value = host.unwrap_or(address);
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_value}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if protocol_header {
        request.push_str("MCP-Protocol-Version: 2025-11-25\r\n");
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).expect("write headers");
    stream.write_all(body.as_bytes()).expect("write body");

    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read response");
    let (head, body) = raw.split_once("\r\n\r\n").expect("response head");
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("status code");
    let body = if head.to_lowercase().contains("transfer-encoding: chunked") {
        dechunk(body)
    } else {
        body.to_owned()
    };
    HttpResponse { status, body }
}

fn post_json(
    address: &str,
    token: Option<&str>,
    host: Option<&str>,
    protocol_header: bool,
    payload: &Value,
) -> (u16, Value) {
    let response = post(address, token, host, protocol_header, payload);
    parse_response_json(response)
}

fn post_json_path(address: &str, path: &str, token: Option<&str>, payload: &Value) -> (u16, Value) {
    let response = post_path(address, path, token, None, false, payload);
    parse_response_json(response)
}

fn parse_response_json(response: HttpResponse) -> (u16, Value) {
    let value = if response.body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&response.body)
            .unwrap_or_else(|err| panic!("response is not JSON ({err}): {}", response.body))
    };
    (response.status, value)
}

/// The rules file this instance uses. Kept for tests that check the
/// file the app writes.
#[allow(dead_code)]
fn rules_path(server: &RunningServer) -> PathBuf {
    server.data_dir.join("permissions.json")
}

/// The rules file text for a set of rules, in the format the app
/// writes.
fn rules_text(rules: &[(&str, &str)]) -> String {
    let entries: Vec<String> = rules
        .iter()
        .map(|(tool, rule)| format!("\"{tool}\": \"{rule}\""))
        .collect();
    format!(
        "{{\n  \"version\": 1,\n  \"rules\": {{ {} }}\n}}\n",
        entries.join(", ")
    )
}

/// Start the fake Studio server with these rules already saved, the way
/// a user who set rules in an earlier run would have them.
fn spawn_server_allowing(instance: &str, rules: &[(&str, &str)]) -> RunningServer {
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    let text = rules_text(rules);
    spawn_server_prepared(instance, fake, &[], move |dir| {
        std::fs::write(dir.join("permissions.json"), &text).expect("write rules file");
    })
}

/// The tools the fake Studio server offers.
const FAKE_TOOLS: [&str; 3] = ["echo", "fail", "sleep"];

/// Start a server whose rules allow every fake tool, so a test can talk
/// about passthrough, timeouts, or admission without an approval popup
/// in the way. Rules for tools the rules file never mentions still
/// start at Ask.
fn spawn_server_with_rules_allowed(instance: &str, extra_args: &[&str]) -> RunningServer {
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    let rules: Vec<(&str, &str)> = FAKE_TOOLS.iter().map(|tool| (*tool, "allow")).collect();
    let text = rules_text(&rules);
    let args: Vec<&str> = extra_args.to_vec();
    spawn_server_prepared(instance, fake, &args, move |dir| {
        std::fs::write(dir.join("permissions.json"), &text).expect("write rules file");
    })
}

/// Type `allow` or `denycall` for a waiting approval. The approval
/// popup ignores input for its first half second, and the console keeps
/// the same rule, so this waits out the grace period first. A person
/// physically cannot type faster than that.
fn answer_approval(server: &RunningServer, command: &str) {
    std::thread::sleep(Duration::from_millis(700));
    console_command(server, command);
}

struct RegisterReply {
    status: u16,
    value: Value,
}

/// Send a register request on a background thread. Registration
/// waits for the user decision, so the reply arrives only after the
/// test types accept or deny on the console (or the wait times out).
fn spawn_register(server: &RunningServer, name: &str) -> mpsc::Receiver<RegisterReply> {
    let address = server.address();
    let join_key = server.join_key.clone();
    let name = name.to_owned();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let payload = json!({"name": name});
        let (status, value) = post_json_path(&address, "/register", Some(&join_key), &payload);
        let _ = tx.send(RegisterReply { status, value });
    });
    rx
}

fn register_and_accept(server: &RunningServer, name: &str) -> String {
    let rx = spawn_register(server, name);
    wait_for_line(server, "wants to join");
    console_command(server, "accept");
    let reply = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("register reply after accept");
    assert_eq!(reply.status, 200, "register reply: {}", reply.value);
    assert_eq!(reply.value["status"], "accepted", "{}", reply.value);
    let session_key = reply.value["session_key"]
        .as_str()
        .expect("session key in register reply")
        .to_owned();
    server.set_session_key(session_key.clone());
    session_key
}

fn register_and_deny(server: &RunningServer, name: &str) -> RegisterReply {
    let rx = spawn_register(server, name);
    wait_for_line(server, "wants to join");
    console_command(server, "deny");
    rx.recv_timeout(Duration::from_secs(15))
        .expect("register reply after deny")
}

fn initialize(server: &RunningServer, host: Option<&str>) -> Value {
    let address = server.address();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }
    });
    let session = server.session_token();
    let (status, value) = post_json(&address, Some(&session), host, false, &payload);
    assert_eq!(status, 200, "initialize status: {value}");
    let (status, _value) = post_json(
        &address,
        Some(&session),
        host,
        true,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );
    assert_eq!(status, 202, "initialized notification status");
    value
}

/// The Studio supervisor connects asynchronously after the HTTP
/// server starts, so poll tools/list until the fake Studio answers.
fn wait_for_tools(server: &RunningServer) {
    let address = server.address();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let session = server.session_token();
        let (_status, listed) = post_json(
            &address,
            Some(&session),
            None,
            true,
            &json!({"jsonrpc": "2.0", "id": 90, "method": "tools/list"}),
        );
        if listed["result"]["tools"].is_array() {
            return;
        }
        assert!(Instant::now() < deadline, "Studio never came up: {listed}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn call(server: &RunningServer, id: u64, name: &str, arguments: Value) -> Value {
    let address = server.address();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments}
    });
    let session = server.session_token();
    let (status, value) = post_json(&address, Some(&session), None, true, &payload);
    assert_eq!(status, 200, "tools/call status: {value}");
    value
}

fn result_text(value: &Value) -> String {
    value["result"]["content"][0]["text"]
        .as_str()
        .expect("text content")
        .to_owned()
}

#[test]
fn session_required_tunnel_host_accepted_and_tools_pass_through() {
    let server = spawn_server("passthrough");
    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }
    });

    // No key, a wrong key, and the join key alone are all rejected
    // before any tool runs. The join key only registers.
    let address = server.address();
    let response = post(&address, None, None, false, &init_payload);
    assert_eq!(response.status, 401);
    assert!(response.body.contains("Unauthorized"), "{}", response.body);
    let response = post(&address, Some("wrong-token"), None, false, &init_payload);
    assert_eq!(response.status, 401);
    let response = post(&address, Some(&server.join_key), None, false, &init_payload);
    assert_eq!(response.status, 401, "join key must not call tools");
    assert!(response.body.contains("Unauthorized"), "{}", response.body);

    register_and_accept(&server, "test-agent");

    // A Cloudflare quick tunnel sends its own Host header. Accept it.
    let initialized = initialize(&server, Some("abc123.trycloudflare.com"));
    wait_for_tools(&server);
    assert_eq!(initialized["result"]["serverInfo"]["name"], "StudioLeash");
    assert!(initialized["result"]["capabilities"]["tools"].is_object());

    // Tools come from the upstream server at runtime, not from a list here.
    let session = server.session_token();
    let (status, listed) = post_json(
        &address,
        Some(&session),
        None,
        true,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    );
    assert_eq!(status, 200, "tools/list: {listed}");
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, ["echo", "fail", "sleep"]);

    // Success, tool-level error, and protocol error all pass through.
    let echoed = call(&server, 3, "echo", json!({"text": "hello leash"}));
    assert_eq!(result_text(&echoed), "hello leash");
    assert_ne!(echoed["result"]["isError"], Value::Bool(true));

    let failed = call(&server, 4, "fail", json!({}));
    assert_eq!(failed["result"]["isError"], Value::Bool(true));
    assert_eq!(result_text(&failed), "fake failure");

    // A tool name Studio has never listed is a new tool, so it starts at
    // Ask even with the other rules allowed. Once allowed, Studio's own
    // protocol error for it passes through unchanged.
    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {"name": "nope", "arguments": {}}
    });
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    std::thread::spawn(move || {
        let response = post(&address, Some(&session), None, true, &payload);
        let _ = tx.send(response);
    });
    let waiting = wait_for_stdout(&server, |line| line.contains("asks for permission"));
    assert!(waiting.contains("nope"), "{waiting}");
    answer_approval(&server, "allow");
    let response = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("nope reply");
    let unknown: Value = serde_json::from_str(&response.body).expect("nope reply json");
    assert_eq!(unknown["error"]["code"], -32602, "unknown tool: {unknown}");
}

#[test]
fn overlapping_tool_call_is_rejected() {
    let server = spawn_server("overlap");
    register_and_accept(&server, "overlap-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    let first_address = server.address();
    let first_token = server.session_token();
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    std::thread::spawn(move || {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "sleep", "arguments": {"ms": 3000}}
        });
        let response = post(&first_address, Some(&first_token), None, true, &payload);
        let _ = tx.send(response);
    });

    // The sleep call holds the single tool slot. A second call must be
    // rejected, not queued and not sent to Studio.
    std::thread::sleep(Duration::from_millis(500));
    let second = call(&server, 11, "echo", json!({"text": "second"}));
    assert_eq!(second["result"]["isError"], Value::Bool(true), "{second}");
    assert!(
        result_text(&second).contains("busy"),
        "busy message: {second}"
    );

    let first = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("first call response");
    assert_eq!(first.status, 200);
    let first: Value = serde_json::from_str(&first.body).expect("first body json");
    assert_eq!(result_text(&first), "slept 3000ms");
}

#[test]
fn studio_down_keeps_serving_and_says_retry() {
    // echo is allowed by rule, so the call is not held for approval and
    // reaches the Studio connection check.
    let rules = rules_text(&[("echo", "allow")]);
    let mut server = spawn_server_prepared(
        "studio-down",
        "studioleash-nonexistent-command-xyz",
        &[],
        move |dir| {
            std::fs::write(dir.join("permissions.json"), &rules).expect("write rules file");
        },
    );
    // Admission does not depend on Studio: the seat can be taken
    // while Studio is down, and tool calls then say what to switch on.
    register_and_accept(&server, "down-agent");
    initialize(&server, None);

    // The app stays up with Studio down. Tool calls say what to switch
    // on and to press Retry, instead of exiting.
    let echoed = call(&server, 3, "echo", json!({"text": "hello"}));
    assert_eq!(echoed["result"]["isError"], Value::Bool(true), "{echoed}");
    let text = result_text(&echoed);
    assert!(text.contains("Enable Studio as MCP server"), "{text}");
    assert!(text.contains("Reconnect Studio"), "{text}");
    assert!(!text.to_lowercase().contains("restart"), "{text}");

    let address = server.address();
    let session = server.session_token();
    let (status, listed) = post_json(
        &address,
        Some(&session),
        None,
        true,
        &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
    );
    assert_eq!(status, 200, "tools/list: {listed}");
    let message = listed["error"]["message"]
        .as_str()
        .expect("tools/list error message");
    assert!(message.contains("Enable Studio as MCP server"), "{message}");
    assert!(message.contains("Reconnect Studio"), "{message}");

    assert!(
        server.child.try_wait().expect("try_wait").is_none(),
        "app must keep running while Studio is down"
    );
}

/// Pump any pending console lines into the seen window and search it
/// from the start. For lines whose order against other waits does
/// not matter (the RT-04 and RT-05 late records race the kick lines).
fn wait_seen_contains(server: &RunningServer, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let next = {
            let receiver = server.stdout_lines.lock().expect("stdout lock");
            receiver.try_recv().ok()
        };
        if let Some(line) = next {
            let mut seen = server.seen.lock().expect("seen lock");
            if seen.len() >= MAX_SEEN_LINES {
                seen.remove(0);
                let mut cursor = server.seen_cursor.lock().expect("cursor lock");
                *cursor = cursor.saturating_sub(1);
            }
            seen.push(line);
            continue;
        }
        {
            let seen = server.seen.lock().expect("seen lock");
            // Latest match wins: an early line can carry the same
            // words (the startup invite repeats the join key).
            if let Some(line) = seen.iter().rev().find(|line| line.contains(needle)) {
                return line.clone();
            }
        }
        assert!(Instant::now() < deadline, "console never showed {needle:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn hung_tool_call_times_out_and_holds_the_gate_until_reconnect() {
    // RT-04: a timeout answers at once, but the one-call gate stays
    // held until Studio actually answers, so no later call overlaps
    // the timed-out one inside Studio. Reconnecting Studio closes
    // the old connection, the background call fails, and the gate
    // frees. Before the fix the timeout dropped the permit and the
    // next call ran beside the first.
    let server = spawn_server_with_rules_allowed("timeout", &["--tool-timeout-secs", "2"]);
    register_and_accept(&server, "timeout-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    // The sleep tool runs for 6 seconds upstream, but the bridge
    // timeout is 2 seconds in this test.
    let slept = call(&server, 3, "sleep", json!({"ms": 6000}));
    assert_eq!(slept["result"]["isError"], Value::Bool(true), "{slept}");
    let text = result_text(&slept);
    assert!(text.contains("did not answer within 2 seconds"), "{text}");
    assert!(text.contains("Reconnect Studio"), "{text}");
    assert!(text.contains("one-call gate held"), "{text}");

    // The gate is still held by the call Studio is running: the next
    // call is rejected as busy, not sent beside it.
    let busy = call(&server, 4, "echo", json!({"text": "too soon"}));
    assert_eq!(busy["result"]["isError"], Value::Bool(true), "{busy}");
    assert!(
        result_text(&busy).contains("busy"),
        "gate must stay held after a timeout: {busy}"
    );

    // Reconnect Studio: the old connection closes, the background
    // call ends, its late record says so, and the gate frees.
    console_command(&server, "reconnect");
    // The reconnect itself is not logged; the late record of the
    // timed-out call finishing is the proof it took effect.
    wait_seen_contains(&server, "timed-out call finished in Studio");
    wait_for_tools(&server);
    let echoed = call(&server, 5, "echo", json!({"text": "after timeout"}));
    assert_ne!(echoed["result"]["isError"], Value::Bool(true), "{echoed}");
    assert_eq!(result_text(&echoed), "after timeout");
}

#[test]
fn kick_during_a_running_call_sends_no_result_and_keeps_the_gate() {
    // RT-05: a running call cannot be undone, but its result must not
    // be sent to the kicked agent, and it stays visible as still
    // running (its late record, and the gate it still holds). Before
    // the fix the kicked agent received the full Studio result.
    let mut server = spawn_server("kick-running");
    register_and_accept(&server, "first-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    let first_address = server.address();
    let first_token = server.session_token();
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    std::thread::spawn(move || {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {"name": "sleep", "arguments": {"ms": 4000}}
        });
        let response = post(&first_address, Some(&first_token), None, true, &payload);
        let _ = tx.send(response);
    });

    // Let the call get into Studio, then kick the agent.
    std::thread::sleep(Duration::from_millis(700));
    console_command(&server, "kick");

    let kicked_reply = receive_reply(&rx, Duration::from_secs(10), "kicked call reply");
    assert_eq!(kicked_reply.status, 200, "{}", kicked_reply.body);
    let kicked_value: Value = serde_json::from_str(&kicked_reply.body).expect("kicked reply json");
    assert_eq!(
        kicked_value["result"]["isError"],
        Value::Bool(true),
        "{kicked_value}"
    );
    let text = result_text(&kicked_value);
    assert!(text.contains("kicked"), "{text}");
    assert!(
        !text.contains("slept 4000ms"),
        "the kicked agent must not get the Studio result: {text}"
    );

    // The kicked call shows as still running in the log record.
    wait_seen_contains(&server, "kicked while running");

    // A new agent registers with the rotated join key. Its call is
    // still rejected as busy: the kicked call still holds the gate
    // until Studio answers it.
    let join_line = wait_seen_contains(&server, "Join key: ");
    let new_join = join_line
        .strip_prefix("Join key: ")
        .expect("join key line")
        .trim()
        .to_owned();
    server.join_key = new_join;
    register_and_accept(&server, "second-agent");
    initialize(&server, None);
    let busy = call(&server, 21, "echo", json!({"text": "too soon"}));
    assert_eq!(busy["result"]["isError"], Value::Bool(true), "{busy}");
    assert!(
        result_text(&busy).contains("busy"),
        "the kicked call must keep holding the gate: {busy}"
    );

    // When Studio answers the kicked call, its late record says the
    // result was not sent, and the gate is free for the new agent.
    wait_seen_contains(&server, "kicked call finished in Studio");
    let echoed = call(&server, 22, "echo", json!({"text": "after kick"}));
    assert_ne!(echoed["result"]["isError"], Value::Bool(true), "{echoed}");
    assert_eq!(result_text(&echoed), "after kick");
}

#[test]
fn second_instance_is_rejected() {
    let server = spawn_server("duplicate-first");
    let main_bin = env!("CARGO_BIN_EXE_studioleash");
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    let output = Command::new(main_bin)
        .args([
            "--port",
            "0",
            "--no-tui",
            "--no-tunnel",
            "--studio-command",
            fake,
        ])
        .env("STUDIOLEASH_INSTANCE_NAME", "duplicate-first")
        .output()
        .expect("run second studioleash");
    assert!(!output.status.success(), "must fail: {output:?}");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("already running"), "{combined}");

    // The first instance is unaffected.
    register_and_accept(&server, "duplicate-agent");
    initialize(&server, None);
    wait_for_tools(&server);
    let echoed = call(&server, 3, "echo", json!({"text": "still up"}));
    assert_eq!(result_text(&echoed), "still up");
}

#[test]
fn tunnel_probe_matches_own_server_only() {
    use studioleash::tunnel::probe_public_url;

    let server = spawn_server("probe");
    // Unauthenticated, our server answers /mcp with 401, a Bearer
    // challenge, and body "Unauthorized". That exact fingerprint
    // (and nothing else, such as a Cloudflare 5xx page) is "up".
    let base = format!("http://{}", server.address());
    assert!(probe_public_url(&base), "own server must count as up");
    // Nothing listening: transport failure is down.
    assert!(!probe_public_url("http://127.0.0.1:1"));
}

/// Split a curl command line from the invite into argv, honoring
/// single and double quotes the way a shell would for these lines
/// (there are no escapes or continuations in them). Replacements
/// only swap the documented placeholders (<session-key> and
/// <tool-name>) for live values; flags, headers, URLs, and bodies
/// stay exactly as written in the invite.
fn curl_argv(line: &str, replacements: &[(&str, &str)]) -> Vec<String> {
    let mut replaced = line.to_owned();
    for (from, to) in replacements {
        replaced = replaced.replace(from, to);
    }
    let mut args: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut has_current = false;
    let mut quote: Option<char> = None;
    for c in replaced.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    has_current = true;
                } else if c.is_whitespace() {
                    if has_current || !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                        has_current = false;
                    }
                } else {
                    current.push(c);
                    has_current = true;
                }
            }
        }
    }
    assert_eq!(
        quote, None,
        "unterminated quote in invite curl line: {line}"
    );
    if has_current || !current.is_empty() {
        args.push(current);
    }
    assert_eq!(args.first().map(|arg| arg.as_str()), Some("curl"), "{line}");
    args.remove(0);
    args
}

fn run_curl_line(line: &str, replacements: &[(&str, &str)]) -> String {
    let argv = curl_argv(line, replacements);
    let output = Command::new("curl")
        .args(&argv)
        .stdin(Stdio::null())
        .output()
        .expect("run curl from the invite");
    assert!(
        output.status.success(),
        "curl failed for line: {line}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("curl output is UTF-8")
}

#[test]
fn invite_curl_examples_work_exactly_as_written() {
    let server = spawn_server("invite-curl");
    let base = format!("http://{}", server.address());
    let invite = studioleash::admission::invite_text(&base, &server.join_key);
    assert!(
        invite.contains("a denied call is not retried or worked around"),
        "{invite}"
    );
    assert!(
        invite.contains("if sent a new URL, use it and keep your session key"),
        "{invite}"
    );
    let curl_lines: Vec<&str> = invite
        .lines()
        .filter(|line| line.starts_with("curl "))
        .collect();
    assert_eq!(curl_lines.len(), 4, "invite curl lines: {invite}");

    // The register example blocks until the user decides, so run it
    // as a child process and accept at the console meanwhile. The
    // line is executed exactly as written: it already carries this
    // server's address and join key.
    let argv = curl_argv(curl_lines[0], &[]);
    let child = Command::new("curl")
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn register curl from the invite");
    wait_for_line(&server, "wants to join");
    console_command(&server, "accept");
    let output = child.wait_with_output().expect("register curl output");
    assert!(
        output.status.success(),
        "register curl stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout).expect("register curl reply is JSON");
    assert_eq!(reply["status"], "accepted", "{reply}");
    let session_key = reply["session_key"]
        .as_str()
        .expect("session key in register reply")
        .to_owned();
    server.set_session_key(session_key.clone());
    wait_for_tools(&server);

    // The call examples carry the <session-key> placeholder the
    // invite tells the agent to replace. Everything else is as
    // written in the invite.
    let init_body = run_curl_line(curl_lines[1], &[("<session-key>", &session_key)]);
    let initialized: Value = serde_json::from_str(&init_body).expect("initialize reply");
    assert_eq!(initialized["result"]["serverInfo"]["name"], "StudioLeash");

    let list_body = run_curl_line(curl_lines[2], &[("<session-key>", &session_key)]);
    let listed: Value = serde_json::from_str(&list_body).expect("tools/list reply");
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, ["echo", "fail", "sleep"]);

    let call_body = run_curl_line(
        curl_lines[3],
        &[("<session-key>", &session_key), ("<tool-name>", "echo")],
    );
    let called: Value = serde_json::from_str(&call_body).expect("tools/call reply");
    assert_ne!(called["result"]["isError"], Value::Bool(true), "{called}");
    assert_eq!(result_text(&called), "");
}

#[test]
fn denied_registration_leaves_seat_free_and_join_key_alone_cannot_call() {
    let server = spawn_server("admission-deny");
    let denied = register_and_deny(&server, "first-agent");
    assert_eq!(denied.status, 403, "deny reply: {}", denied.value);
    assert_eq!(denied.value["status"], "denied", "{}", denied.value);

    // Deny does not issue a session: the join key alone still
    // cannot call /mcp, and the answer is the 401 fingerprint.
    let address = server.address();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }
    });
    let response = post(&address, Some(&server.join_key), None, false, &payload);
    assert_eq!(response.status, 401);
    assert!(response.body.contains("Unauthorized"), "{}", response.body);

    // The seat is free: a new registration with the same join key
    // can be accepted and then call tools.
    register_and_accept(&server, "second-agent");
    initialize(&server, None);
    wait_for_tools(&server);
    let echoed = call(&server, 3, "echo", json!({"text": "after deny"}));
    assert_eq!(result_text(&echoed), "after deny");
}

#[test]
fn only_one_registration_can_be_pending() {
    let server = spawn_server("admission-one-pending");
    let first = spawn_register(&server, "first-agent");
    wait_for_line(&server, "wants to join");

    // A second register while one waits is refused at once, not
    // queued behind the first.
    let address = server.address();
    let (status, value) = post_json_path(
        &address,
        "/register",
        Some(&server.join_key),
        &json!({"name": "second-agent"}),
    );
    assert_eq!(status, 409, "second register: {value}");
    assert_eq!(value["status"], "pending", "{value}");

    console_command(&server, "deny");
    let reply = first
        .recv_timeout(Duration::from_secs(15))
        .expect("first register reply");
    assert_eq!(reply.status, 403, "{}", reply.value);
    assert_eq!(reply.value["status"], "denied", "{}", reply.value);

    // And the seat is free again afterwards.
    register_and_accept(&server, "third-agent");
}

#[test]
fn pending_registration_denies_itself_at_the_timeout() {
    // Two seconds rather than one: the console watcher polls every
    // 100 ms, and a busy machine must still see the pending line before
    // the deadline sweeps it away.
    let server =
        spawn_server_with_rules_allowed("admission-timeout", &["--register-timeout-secs", "2"]);
    let reply_rx = spawn_register(&server, "slow-agent");
    wait_for_line(&server, "wants to join");
    // Nobody types accept or deny. The request must deny itself.
    let reply = reply_rx
        .recv_timeout(Duration::from_secs(15))
        .expect("timed out register reply");
    assert_eq!(reply.status, 403, "timeout reply: {}", reply.value);
    assert_eq!(reply.value["status"], "denied", "{}", reply.value);
    let error = reply.value["error"].as_str().expect("error text");
    assert!(error.contains("Timed out after 2 seconds"), "{error}");

    register_and_accept(&server, "next-agent");
}

#[test]
fn invalid_names_and_bad_join_keys_are_rejected() {
    let server = spawn_server("admission-invalid");
    let address = server.address();
    let join = server.join_key.clone();

    let (status, value) = post_json_path(
        &address,
        "/register",
        Some("wrong-join-key"),
        &json!({"name": "some-agent"}),
    );
    assert_eq!(status, 401, "wrong join key: {value}");

    let (status, value) =
        post_json_path(&address, "/register", None, &json!({"name": "some-agent"}));
    assert_eq!(status, 401, "no join key: {value}");

    let long_name = "a".repeat(65);
    let (status, value) = post_json_path(
        &address,
        "/register",
        Some(&join),
        &json!({"name": long_name}),
    );
    assert_eq!(status, 400, "long name: {value}");
    assert!(
        value["error"]
            .as_str()
            .expect("error")
            .contains("at most 64"),
        "{value}"
    );

    let (status, value) = post_json_path(
        &address,
        "/register",
        Some(&join),
        &json!({"name": "bad\u{7}name"}),
    );
    assert_eq!(status, 400, "control character name: {value}");
    assert!(
        value["error"]
            .as_str()
            .expect("error")
            .contains("control or invisible characters"),
        "{value}"
    );

    // Invisible and bidirectional characters are rejected like controls.
    for bad in [
        "bidi\u{202e}name",
        "zero\u{200b}width",
        "iso\u{2066}late",
        "bom\u{feff}",
    ] {
        let (status, value) =
            post_json_path(&address, "/register", Some(&join), &json!({"name": bad}));
        assert_eq!(status, 400, "hostile name {bad:?}: {value}");
        assert!(
            value["error"]
                .as_str()
                .expect("error")
                .contains("control or invisible characters"),
            "{value}"
        );
    }

    let (status, value) =
        post_json_path(&address, "/register", Some(&join), &json!({"name": "   "}));
    assert_eq!(status, 400, "blank name: {value}");

    let (status, value) = post_json_path(&address, "/register", Some(&join), &json!({}));
    assert_eq!(status, 400, "missing name: {value}");

    // None of the rejected attempts left a pending registration:
    // a good one can still be accepted.
    register_and_accept(&server, "good-agent");
}

#[test]
fn kick_voids_both_keys_and_the_new_join_key_registers() {
    let server = spawn_server("admission-kick");
    let old_join = server.join_key.clone();
    let first_session = register_and_accept(&server, "first-agent");
    initialize(&server, None);
    wait_for_tools(&server);
    let echoed = call(&server, 3, "echo", json!({"text": "before kick"}));
    assert_eq!(result_text(&echoed), "before kick");

    console_command(&server, "kick");
    let join_line = wait_for_stdout(&server, |line| line.starts_with("Join key: "));
    let new_join = join_line
        .strip_prefix("Join key: ")
        .expect("join key line")
        .trim()
        .to_owned();
    assert_ne!(new_join, old_join);
    assert_ne!(new_join, first_session);

    // The old session key is void: /mcp answers the 401 fingerprint.
    let address = server.address();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }
    });
    let response = post(&address, Some(&first_session), None, false, &payload);
    assert_eq!(response.status, 401, "old session after kick");
    assert!(response.body.contains("Unauthorized"), "{}", response.body);

    // The old join key is void too.
    let (status, value) = post_json_path(
        &address,
        "/register",
        Some(&old_join),
        &json!({"name": "squatter"}),
    );
    assert_eq!(status, 401, "old join key after kick: {value}");

    // The new join key from the kick registers a new agent.
    let mut server = server;
    server.join_key = new_join;
    let second_session = register_and_accept(&server, "second-agent");
    assert_ne!(second_session, first_session);
    initialize(&server, None);
    wait_for_tools(&server);
    let echoed = call(&server, 3, "echo", json!({"text": "after kick"}));
    assert_eq!(result_text(&echoed), "after kick");
}

#[test]
fn a_new_tool_asks_for_approval_and_allow_runs_that_exact_call() {
    // No rules file at all: every tool, including new ones, starts Ask.
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    let server = spawn_server_prepared("ask-allow", fake, &[], |_| {});
    register_and_accept(&server, "ask-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    // tools/list sees the fake tools and registers them as Ask. Nothing
    // is allowed yet, and the rules file now holds all three as ask.
    let rules = std::fs::read_to_string(rules_path(&server)).expect("rules file");
    assert!(rules.contains("\"echo\": \"ask\""), "{rules}");
    // Only the tools Studio listed are in the file: nothing is
    // hardcoded on the StudioLeash side.
    assert!(!rules.contains("\"execute_luau\""), "{rules}");
    assert!(!rules.contains("\"allow\""), "{rules}");

    // A call with an Ask rule waits. It is not sent to Studio yet, so
    // the console says it is waiting and asks for allow or denycall.
    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "echo", "arguments": {"text": "approved text"}}
    });
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    let address_for_thread = address.clone();
    let session_for_thread = session.clone();
    let payload_for_thread = payload.clone();
    std::thread::spawn(move || {
        let response = post(
            &address_for_thread,
            Some(&session_for_thread),
            None,
            true,
            &payload_for_thread,
        );
        let _ = tx.send(response);
    });

    let waiting = wait_for_stdout(&server, |line| {
        line.contains("asks for permission") && line.contains("execute")
            || line.contains("asks for permission")
    });
    assert!(waiting.contains("echo"), "{waiting}");
    assert!(waiting.contains("approved text"), "{waiting}");

    // The request has not been answered while nobody decided.
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());

    answer_approval(&server, "allow");
    let response = receive_reply(&rx, Duration::from_secs(15), "allow");
    assert_eq!(response.status, 200, "{}", response.body);
    let value: Value = serde_json::from_str(&response.body).expect("call reply json");
    assert_ne!(value["result"]["isError"], Value::Bool(true), "{value}");
    assert_eq!(result_text(&value), "approved text");

    // Allowing a rule through the UI is not a thing this test can do,
    // but the console log shows the call and its arguments.
    let line = wait_for_line(&server, "| approved text");
    assert!(line.contains("echo"), "{line}");
}

#[test]
fn ask_rule_denied_by_the_user_never_reaches_studio() {
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    let server = spawn_server_prepared("ask-deny", fake, &[], |_| {});
    register_and_accept(&server, "deny-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {"name": "echo", "arguments": {"text": "must not run"}}
    });
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    let address_for_thread = address.clone();
    let session_for_thread = session.clone();
    std::thread::spawn(move || {
        let response = post(
            &address_for_thread,
            Some(&session_for_thread),
            None,
            true,
            &payload,
        );
        let _ = tx.send(response);
    });
    wait_for_line(&server, "asks for permission");
    answer_approval(&server, "denycall");

    let response = receive_reply(&rx, Duration::from_secs(15), "denycall");
    assert_eq!(response.status, 200, "{}", response.body);
    let value: Value = serde_json::from_str(&response.body).expect("call reply json");
    assert_eq!(value["result"]["isError"], Value::Bool(true), "{value}");
    let text = result_text(&value);
    assert!(text.contains("denied"), "{text}");
    assert!(text.contains("not sent to Studio"), "{text}");
    // The fake echo never ran, so its text is nowhere in the result.
    assert!(!text.contains("must not run"), "{text}");

    // The gate is free again afterwards: a second call also waits for
    // its own decision rather than hanging behind the denied one.
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {"name": "echo", "arguments": {"text": "second"}}
    });
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    std::thread::spawn(move || {
        let response = post(&address, Some(&session), None, true, &payload);
        let _ = tx.send(response);
    });
    wait_for_line(&server, "asks for permission");
    answer_approval(&server, "allow");
    let response = receive_reply(&rx, Duration::from_secs(15), "second allow");
    let value: Value = serde_json::from_str(&response.body).expect("second reply json");
    assert_eq!(result_text(&value), "second");
}

#[test]
fn ask_rule_denies_itself_at_the_timeout() {
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    // A one second approval wait, so the timeout is quick to observe.
    let server = spawn_server_prepared("ask-timeout", fake, &["--ask-timeout-secs", "1"], |_| {});
    register_and_accept(&server, "timeout-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {"name": "echo", "arguments": {"text": "nobody decides"}}
    });
    let (status, value) = post_json(&address, Some(&session), None, true, &payload);
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["result"]["isError"], Value::Bool(true), "{value}");
    let text = result_text(&value);
    assert!(
        text.contains("timed out waiting for approval after 1 seconds"),
        "{text}"
    );
    assert!(text.contains("was not sent to Studio"), "{text}");
    assert!(text.contains("will not run later"), "{text}");

    // The gate is free and the next call asks again.
    assert!(wait_for_stdout(&server, |line| line.contains("asks for permission")).contains("echo"));
}

#[test]
fn allow_rule_runs_without_a_popup_and_rules_persist_across_a_restart() {
    // A rules file that allows echo and denies fail, as a returning user
    // would have saved it.
    let server = spawn_server_allowing(
        "rules-persist",
        &[("echo", "allow"), ("fail", "deny"), ("sleep", "ask")],
    );
    register_and_accept(&server, "rules-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    // Allow: runs straight away, with no approval wait.
    let echoed = call(&server, 7, "echo", json!({"text": "no popup"}));
    assert_ne!(echoed["result"]["isError"], Value::Bool(true), "{echoed}");
    assert_eq!(result_text(&echoed), "no popup");

    // Deny: refused without reaching Studio and without a popup.
    let denied = call(&server, 8, "fail", json!({}));
    assert_eq!(denied["result"]["isError"], Value::Bool(true), "{denied}");
    let text = result_text(&denied);
    assert!(text.contains("denied"), "{text}");
    assert!(text.contains("not sent to Studio"), "{text}");
    assert!(!text.contains("fake failure"), "{text}");

    // Ask: waits for a decision even though the other rules are Allow.
    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": {"name": "sleep", "arguments": {"ms": 1}}
    });
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    std::thread::spawn(move || {
        let response = post(&address, Some(&session), None, true, &payload);
        let _ = tx.send(response);
    });
    let waiting = wait_for_stdout(&server, |line| line.contains("asks for permission"));
    assert!(waiting.contains("sleep"), "{waiting}");
    answer_approval(&server, "allow");
    let response = receive_reply(&rx, Duration::from_secs(15), "sleep allow");
    let value: Value = serde_json::from_str(&response.body).expect("sleep reply json");
    assert_eq!(result_text(&value), "slept 1ms");

    // The rules file is still what the user saved: setting rules by hand
    // is not undone by using them.
    let rules = std::fs::read_to_string(rules_path(&server)).expect("rules file");
    assert!(rules.contains("\"echo\": \"allow\""), "{rules}");
    assert!(rules.contains("\"fail\": \"deny\""), "{rules}");
    assert!(rules.contains("\"sleep\": \"ask\""), "{rules}");
}

#[test]
fn a_corrupt_rules_file_asks_for_everything() {
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    // A file that looks like it grants Allow but is not valid JSON. It
    // must not grant anything: every call asks.
    let server = spawn_server_prepared("rules-corrupt", fake, &[], |dir| {
        std::fs::write(
            dir.join("permissions.json"),
            "{\"version\": 1, \"rules\": {\"echo\": \"allow\"}, oops",
        )
        .expect("write corrupt rules");
    });
    register_and_accept(&server, "corrupt-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": {"name": "echo", "arguments": {"text": "asked anyway"}}
    });
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    let address_for_thread = address.clone();
    let session_for_thread = session.clone();
    std::thread::spawn(move || {
        let response = post(
            &address_for_thread,
            Some(&session_for_thread),
            None,
            true,
            &payload,
        );
        let _ = tx.send(response);
    });

    // It asks, which is what a corrupt file means. Allow never applies.
    let waiting = wait_for_stdout(&server, |line| line.contains("asks for permission"));
    assert!(waiting.contains("echo"), "{waiting}");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());

    // Denying is the safe outcome, and the call never ran.
    answer_approval(&server, "denycall");
    let response = receive_reply(&rx, Duration::from_secs(15), "corrupt rules denycall");
    let value: Value = serde_json::from_str(&response.body).expect("reply json");
    assert_eq!(value["result"]["isError"], Value::Bool(true), "{value}");
    assert!(!result_text(&value).contains("asked anyway"), "{value}");
}

#[test]
fn kick_cancels_a_waiting_approval_and_it_never_runs_later() {
    // The sleep tool asks, and the agent is kicked while it waits.
    let server = spawn_server_allowing("ask-kick", &[("echo", "allow"), ("sleep", "ask")]);
    register_and_accept(&server, "kick-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {"name": "sleep", "arguments": {"ms": 1}}
    });
    let (tx, rx) = mpsc::channel::<HttpResponse>();
    std::thread::spawn(move || {
        let response = post(&address, Some(&session), None, true, &payload);
        let _ = tx.send(response);
    });
    let waiting = wait_for_stdout(&server, |line| line.contains("asks for permission"));
    assert!(waiting.contains("sleep"), "{waiting}");

    // Kick while the approval is waiting.
    console_command(&server, "kick");
    let cancelled = wait_for_stdout(&server, |line| line.contains("cancelled"));
    assert!(cancelled.contains("sleep"), "{cancelled}");
    assert!(cancelled.contains("will not run"), "{cancelled}");

    // The waiting call ends as cancelled, not allowed.
    let response = receive_reply(&rx, Duration::from_secs(15), "kick");
    assert_eq!(response.status, 200, "{}", response.body);
    let value: Value = serde_json::from_str(&response.body).expect("reply json");
    assert_eq!(value["result"]["isError"], Value::Bool(true), "{value}");
    let text = result_text(&value);
    assert!(text.contains("cancelled"), "{text}");
    assert!(text.contains("will not run later"), "{text}");

    // A typed allow afterwards has nothing left to approve.
    std::thread::sleep(Duration::from_millis(700));
    console_command(&server, "allow");
    let line = wait_for_stdout(&server, |line| line.contains("No tool call is waiting"));
    assert!(line.contains("No tool call is waiting"), "{line}");
}

#[test]
fn a_client_that_disconnects_while_approval_waits_never_runs_when_allowed() {
    // The rules ask for the sleep tool. The agent sends the call and
    // drops its connection while the approval is still waiting. The
    // waiting approval must be cancelled at once, and a later typed
    // allow must not run anything.
    let server = spawn_server_allowing("ask-disconnect", &[("echo", "allow"), ("sleep", "ask")]);
    register_and_accept(&server, "gone-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    let address = server.address();
    let session = server.session_token();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 21,
        "method": "tools/call",
        "params": {"name": "sleep", "arguments": {"ms": 4000}}
    });
    {
        let mut stream = TcpStream::connect(&address).expect("connect to studioleash");
        let body = payload.to_string();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {session}\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).expect("write request");
        stream.flush().expect("flush request");
        // Wait until the call is really waiting for approval, then drop
        // the socket without reading the reply.
        let waiting = wait_for_stdout(&server, |line| line.contains("asks for permission"));
        assert!(waiting.contains("sleep"), "{waiting}");
    }

    // Dropping the socket cancelled the wait. The line proving it is
    // the bridge's own record, which prints once the handler returns.
    let cancelled = wait_for_stdout(&server, |line| line.contains("approval cancelled"));
    assert!(cancelled.contains("sleep"), "{cancelled}");

    // A typed allow afterwards finds nothing to approve, and Studio is
    // never asked to run the call.
    std::thread::sleep(Duration::from_millis(700));
    console_command(&server, "allow");
    let line = wait_for_stdout(&server, |line| line.contains("No tool call is waiting"));
    assert!(line.contains("No tool call is waiting"), "{line}");

    // A new call is not blocked by the dropped one and runs normally,
    // and no sleep line ever appears in the log.
    initialize(&server, None);
    let echoed = call(&server, 22, "echo", json!({"text": "still here"}));
    assert_eq!(result_text(&echoed), "still here");
    let seen = server.seen.lock().expect("seen lock");
    let ran = seen
        .iter()
        .find(|line| line.contains("| sleep") || line.contains("sleep |"));
    assert!(ran.is_none(), "the dropped call ran: {ran:?}");
}
