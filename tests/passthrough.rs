//! End to end passthrough tests. Spawns the real studioleash binary
//! against the fake stdio MCP server and talks HTTP to it with a small
//! std-only client (Connection: close, read to end of body).

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct RunningServer {
    child: Child,
    stdin: Mutex<ChildStdin>,
    stdout_lines: Mutex<mpsc::Receiver<String>>,
    url: String,
    join_key: String,
    session_key: Mutex<Option<String>>,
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

fn spawn_server(instance: &str) -> RunningServer {
    let fake = env!("CARGO_BIN_EXE_fake_studio_mcp");
    spawn_server_with(instance, fake, &[])
}

fn spawn_server_with(instance: &str, studio_program: &str, extra_args: &[&str]) -> RunningServer {
    let main_bin = env!("CARGO_BIN_EXE_studioleash");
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
    }
}

/// Wait until a console stdout line satisfies `matches`. Lines are
/// consumed in order, so callers wait for one event at a time.
fn wait_for_stdout(server: &RunningServer, mut matches: impl FnMut(&str) -> bool) -> String {
    let receiver = server.stdout_lines.lock().expect("stdout lock");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        assert!(!remain.is_zero(), "timed out waiting for console output");
        let line = receiver
            .recv_timeout(remain)
            .expect("studioleash stdout closed");
        if matches(&line) {
            return line;
        }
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

    let unknown = call(&server, 5, "nope", json!({}));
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
    let mut server = spawn_server_with("studio-down", "studioleash-nonexistent-command-xyz", &[]);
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
    assert!(text.contains("Retry"), "{text}");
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
    assert!(message.contains("Retry"), "{message}");

    assert!(
        server.child.try_wait().expect("try_wait").is_none(),
        "app must keep running while Studio is down"
    );
}

#[test]
fn hung_tool_call_times_out_and_frees_the_gate() {
    let server = spawn_server_with(
        "timeout",
        env!("CARGO_BIN_EXE_fake_studio_mcp"),
        &["--tool-timeout-secs", "1"],
    );
    register_and_accept(&server, "timeout-agent");
    initialize(&server, None);
    wait_for_tools(&server);

    // The sleep tool runs for 3 seconds upstream, but the bridge
    // timeout is 1 second in this test. The call must fail with a
    // clear timeout error instead of holding the gate forever.
    let slept = call(&server, 3, "sleep", json!({"ms": 3000}));
    assert_eq!(slept["result"]["isError"], Value::Bool(true), "{slept}");
    let text = result_text(&slept);
    assert!(text.contains("did not answer within 1 seconds"), "{text}");
    assert!(text.contains("Retry"), "{text}");

    // The gate is free again, so the next call goes through.
    let echoed = call(&server, 4, "echo", json!({"text": "after timeout"}));
    assert_ne!(echoed["result"]["isError"], Value::Bool(true), "{echoed}");
    assert_eq!(result_text(&echoed), "after timeout");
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
    let server = spawn_server_with(
        "admission-timeout",
        env!("CARGO_BIN_EXE_fake_studio_mcp"),
        &["--register-timeout-secs", "1"],
    );
    let reply_rx = spawn_register(&server, "slow-agent");
    wait_for_line(&server, "wants to join");
    // Nobody types accept or deny. The request must deny itself.
    let reply = reply_rx
        .recv_timeout(Duration::from_secs(15))
        .expect("timed out register reply");
    assert_eq!(reply.status, 403, "timeout reply: {}", reply.value);
    assert_eq!(reply.value["status"], "denied", "{}", reply.value);
    let error = reply.value["error"].as_str().expect("error text");
    assert!(error.contains("Timed out after 1 seconds"), "{error}");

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
            .contains("control characters"),
        "{value}"
    );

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
