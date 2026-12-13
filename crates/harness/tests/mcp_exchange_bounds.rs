//! Bounds for MCP exchanges (audit 6.08): one absolute deadline per
//! exchange, a size limit per answer, and distinct timeout, disconnect and
//! malformed classifications. Disposable loopback fixtures only.

use harness::mcp_runtime;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn stdio_config(script: &str) -> Value {
    json!({"command": "python3", "args": ["-c", script], "env_names": []})
}

/// Run a probe on its own thread; `None` means the watchdog fired first.
fn probe_within(config: &Value, seconds: u64) -> Option<mcp_runtime::McpProbe> {
    let config = config.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(mcp_runtime::probe(&config, None));
    });
    rx.recv_timeout(Duration::from_secs(seconds)).ok()
}

/// The deadline is absolute: unrelated answers never extend it.
#[test]
fn stdio_unrelated_lines_cannot_extend_the_deadline() {
    let script = r#"
import sys, json, time
while True:
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 999, "result": {}}) + "\n")
    sys.stdout.flush()
    time.sleep(0.2)
"#;
    let outcome = probe_within(&stdio_config(script), 30);
    let probe = outcome.expect("unrelated output extended the deadline");
    assert!(!probe.ok, "{:?}", probe.error);
    let error = probe.error.unwrap();
    assert!(
        error.contains("did not answer in time"),
        "timeout must be reported as a timeout, got: {error}"
    );
    assert!(
        !error.contains("closed"),
        "a deadline must not be reported as a disconnect, got: {error}"
    );
}

/// A server that exits without answering is a disconnect, not a timeout.
#[test]
fn stdio_disconnect_is_not_reported_as_a_timeout() {
    let probe = mcp_runtime::probe(&stdio_config("import sys\nsys.stdin.readline()\n"), None);
    assert!(!probe.ok);
    let error = probe.error.unwrap();
    assert!(
        error.contains("closed its output"),
        "a disconnect must be reported as a disconnect, got: {error}"
    );
    assert!(!error.contains("did not answer in time"), "got: {error}");
}

/// An oversized answer fails the size limit instead of buffering forever.
#[test]
fn stdio_oversized_answer_is_refused() {
    let script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" not in msg:
        continue
    if msg["id"] == 1:
        result = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}}, "serverInfo": {"name": "big"}}
    elif msg["id"] == 10:
        result = {"tools": [{"name": "x", "inputSchema": {"type": "object"}, "pad": "A" * (9 * 1024 * 1024)}]}
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#;
    let probe = mcp_runtime::probe(&stdio_config(script), None);
    assert!(!probe.ok, "the 9 MiB answer must exceed the limit");
    let error = probe.error.unwrap();
    assert!(error.contains("exceeds"), "got: {error}");
}

// --- HTTP fixtures over one raw loopback socket -------------------------

fn read_request(stream: &mut TcpStream) -> Option<Value> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let length: usize = head
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|line| line.split(':').nth(1))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// Serve handler-built responses on one loopback socket until the test ends.
fn spawn_raw_mock(handle: impl Fn(&Value) -> (Vec<u8>, bool) + Send + 'static) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            while let Some(message) = read_request(&mut stream) {
                let (response, hold) = handle(&message);
                if stream.write_all(&response).is_err() {
                    break;
                }
                let _ = stream.flush();
                if !hold {
                    break;
                }
                // Keep the stream open: drain until the peer closes it.
                let mut sink = [0u8; 256];
                while stream.read(&mut sink).unwrap_or(0) > 0 {}
                break;
            }
        }
    });
    url
}

fn json_response(id: &Value, result: Value) -> Vec<u8> {
    let body = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "result": result})).unwrap();
    let mut out = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(&body);
    out
}

fn accepted() -> Vec<u8> {
    b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".to_vec()
}

fn sse(events: &[String]) -> Vec<u8> {
    let mut out = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n".to_vec();
    for event in events {
        out.extend_from_slice(format!("data: {event}\n\n").as_bytes());
    }
    out
}

fn initialize_result() -> Value {
    json!({"protocolVersion": "2025-11-25", "capabilities": {"tools": {}}, "serverInfo": {"name": "remote-fake"}})
}

fn ping_tool() -> Value {
    json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]})
}

/// A matching SSE event returns while the stream is still open.
#[test]
fn http_matching_event_returns_before_stream_close() {
    let url = spawn_raw_mock(|message| match message["method"].as_str() {
        Some("initialize") => (json_response(&message["id"], initialize_result()), false),
        Some("tools/list") => (
            sse(&[
                json!({"jsonrpc":"2.0","method":"notifications/progress"}).to_string(),
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": message["id"],
                    "result": ping_tool()
                }))
                .unwrap(),
            ]),
            true,
        ),
        _ if message.get("id").is_none() => (accepted(), false),
        _ => (json_response(&message["id"], json!({})), false),
    });
    let outcome = probe_within(&json!({"url": url, "env_names": []}), 15);
    let probe = outcome.expect("the client waited for stream close instead of the matching event");
    assert!(probe.ok, "{:?}", probe.error);
    assert_eq!(probe.tools[0]["name"], "ping");
}

/// A body beyond the size limit fails instead of being buffered whole.
#[test]
fn http_oversized_answer_is_refused() {
    let url = spawn_raw_mock(|message| match message["method"].as_str() {
        Some("initialize") => (json_response(&message["id"], initialize_result()), false),
        Some("tools/list") => {
            let body = serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": message["id"],
                "result": {"tools": [{"name": "x", "pad": "A".repeat(9 * 1024 * 1024)}]}
            }))
            .unwrap();
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .into_bytes();
            out.extend_from_slice(&body);
            (out, false)
        }
        _ if message.get("id").is_none() => (accepted(), false),
        _ => (json_response(&message["id"], json!({})), false),
    });
    let probe = mcp_runtime::probe(&json!({"url": url, "env_names": []}), None);
    assert!(!probe.ok, "the 9 MiB answer must exceed the limit");
    let error = probe.error.unwrap();
    assert!(error.contains("exceeds"), "got: {error}");
}

/// A connection cut mid-body is a disconnect, not a timeout.
#[test]
fn http_disconnect_mid_body_is_not_reported_as_a_timeout() {
    let url = spawn_raw_mock(|message| match message["method"].as_str() {
        Some("initialize") => (json_response(&message["id"], initialize_result()), false),
        Some("tools/list") => (
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 10000\r\n\r\nxx"
                .to_vec(),
            false,
        ),
        _ if message.get("id").is_none() => (accepted(), false),
        _ => (json_response(&message["id"], json!({})), false),
    });
    let probe = mcp_runtime::probe(&json!({"url": url, "env_names": []}), None);
    assert!(!probe.ok);
    let error = probe.error.unwrap();
    assert!(
        error.contains("closed the stream"),
        "a cut connection must be reported as a disconnect, got: {error}"
    );
    assert!(!error.contains("did not answer in time"), "got: {error}");
}

/// Malformed stream events are counted and reported, not silently dropped.
#[test]
fn http_malformed_events_are_reported() {
    let url = spawn_raw_mock(|message| match message["method"].as_str() {
        Some("initialize") => (json_response(&message["id"], initialize_result()), false),
        Some("tools/list") => (sse(&["{oops".to_string(), "{oops".to_string()]), false),
        _ if message.get("id").is_none() => (accepted(), false),
        _ => (json_response(&message["id"], json!({})), false),
    });
    let probe = mcp_runtime::probe(&json!({"url": url, "env_names": []}), None);
    assert!(!probe.ok);
    let error = probe.error.unwrap();
    assert!(
        error.contains("malformed"),
        "malformed events must be reported, got: {error}"
    );
}
