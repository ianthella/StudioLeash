//! End to end passthrough tests. Spawns the real studioleash binary
//! against the fake stdio MCP server and talks HTTP to it with a small
//! std-only client (Connection: close, read to end of body).

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct RunningServer {
    child: Child,
    url: String,
    token: String,
}

impl RunningServer {
    fn address(&self) -> String {
        self.url
            .strip_prefix("http://")
            .and_then(|rest| rest.strip_suffix("/mcp"))
            .expect("listening url shape")
            .to_owned()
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
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn studioleash");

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
    let (mut url, mut token) = (None, None);
    while url.is_none() || token.is_none() {
        let remain = deadline.saturating_duration_since(Instant::now());
        assert!(!remain.is_zero(), "timed out waiting for server start");
        let line = rx
            .recv_timeout(remain)
            .expect("studioleash stdout closed before ready");
        if let Some(rest) = line.strip_prefix("Listening on ") {
            url = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("Bearer token: ") {
            token = Some(rest.trim().to_owned());
        }
    }
    RunningServer {
        child,
        url: url.unwrap(),
        token: token.unwrap(),
    }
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
    let mut stream = TcpStream::connect(address).expect("connect to studioleash");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set read timeout");
    let body = payload.to_string();
    let host_value = host.unwrap_or(address);
    let mut request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host_value}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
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
    let value = if response.body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&response.body)
            .unwrap_or_else(|err| panic!("response is not JSON ({err}): {}", response.body))
    };
    (response.status, value)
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
    let (status, value) = post_json(&address, Some(&server.token), host, false, &payload);
    assert_eq!(status, 200, "initialize status: {value}");
    let (status, _value) = post_json(
        &address,
        Some(&server.token),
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
        let (_status, listed) = post_json(
            &address,
            Some(&server.token),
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
    let (status, value) = post_json(&address, Some(&server.token), None, true, &payload);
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
fn bearer_required_tunnel_host_accepted_and_tools_pass_through() {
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

    // No token and wrong token are both rejected before any tool runs.
    let address = server.address();
    let response = post(&address, None, None, false, &init_payload);
    assert_eq!(response.status, 401);
    assert!(response.body.contains("Unauthorized"), "{}", response.body);
    let response = post(&address, Some("wrong-token"), None, false, &init_payload);
    assert_eq!(response.status, 401);

    // A Cloudflare quick tunnel sends its own Host header. Accept it.
    let initialized = initialize(&server, Some("abc123.trycloudflare.com"));
    wait_for_tools(&server);
    assert_eq!(initialized["result"]["serverInfo"]["name"], "StudioLeash");
    assert!(initialized["result"]["capabilities"]["tools"].is_object());

    // Tools come from the upstream server at runtime, not from a list here.
    let (status, listed) = post_json(
        &address,
        Some(&server.token),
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
    initialize(&server, None);
    wait_for_tools(&server);

    let first_address = server.address();
    let first_token = server.token.clone();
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
    let (status, listed) = post_json(
        &address,
        Some(&server.token),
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
