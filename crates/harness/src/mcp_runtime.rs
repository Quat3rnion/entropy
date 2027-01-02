//! Real MCP connections for catalog servers.
//!
//! Two transports implement `plugins::McpTransport`: a child process speaking
//! newline-delimited JSON-RPC on stdio, and Streamable HTTP. The controller
//! only connects for a server an operator has trusted, and only calls tools an
//! operator classified as read-only. Without a stored credential binding,
//! environment values are read from the controller's own environment by
//! declared name; they are never stored. A managed binding (see
//! `crate::mcp_secrets`) replaces that path for HTTP servers: the stored
//! secret is delivered as its declared header to the exact approved endpoint,
//! without redirects and without host-environment fallback. Stdio delivery is
//! unchanged.

use crate::plugins::McpTransport;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
// The worker child is a std process on Unix and a confined-process shim on
// Windows; both expose the same fields and methods the transport needs.
#[cfg(windows)]
use crate::windows_isolation::{ConfinedChild as Child, ConfinedChildStdin as ChildStdin};
#[cfg(not(windows))]
use std::process::{Child, ChildStdin};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VERSION: &str = "2025-11-25";
/// One absolute deadline per exchange, never extended by unrelated output.
const TIMEOUT: Duration = Duration::from_secs(25);
/// Upper bound for one JSON-RPC answer: a single stdio line or one complete
/// HTTP body. An answer beyond it fails the exchange instead of growing
/// memory without bound.
const MESSAGE_LIMIT: usize = 8 * 1024 * 1024;
const MESSAGE_LIMIT_TEXT: &str = "8 MiB";
/// Upper bound for captured stderr appended to stdio startup/disconnect errors.
const STDERR_LIMIT: usize = 4 * 1024;

/// Names malformed lines skipped on the way to an answer, so a failure can
/// say how much of the stream was unreadable.
fn malformed_note(ignored: usize) -> String {
    if ignored == 0 {
        String::new()
    } else {
        format!(
            "; ignored {ignored} malformed line{}",
            if ignored == 1 { "" } else { "s" }
        )
    }
}

/// One capped line read: a line, an over-long line, or end of stream.
enum CappedLine {
    Line(Vec<u8>),
    TooLong,
    End,
}

/// Read one newline-terminated line, capped at `limit` bytes. A server that
/// never ends a line cannot grow memory without bound.
fn read_line_capped<R: BufRead>(reader: &mut R, limit: usize) -> std::io::Result<CappedLine> {
    // Leave subsequent lines in the shared buffer and count delimiters too.
    let mut line = Vec::new();
    let count = reader.take(limit as u64 + 1).read_until(b'\n', &mut line)?;
    Ok(match count {
        0 => CappedLine::End,
        n if n > limit => CappedLine::TooLong,
        _ => CappedLine::Line(line),
    })
}

/// Classify a failed body read: a deadline stays a deadline, anything else
/// is a disconnect. Never a clean answer.
fn read_failed(err: std::io::Error, ignored: usize) -> String {
    let text = err.to_string().to_ascii_lowercase();
    if err.kind() == std::io::ErrorKind::TimedOut
        || text.contains("timed out")
        || text.contains("timeout")
    {
        format!("server did not answer in time{}", malformed_note(ignored))
    } else {
        format!("server closed the stream before answering: {err}")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpProbe {
    pub ok: bool,
    pub protocol_version: Option<String>,
    pub server_name: Option<String>,
    pub tools: Vec<Value>,
    pub error: Option<String>,
}

impl McpProbe {
    fn failure(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            protocol_version: None,
            server_name: None,
            tools: Vec::new(),
            error: Some(error.into()),
        }
    }
}

struct StdioTransport {
    child: Child,
    stdin: ChildStdin,
    /// Reader-thread outcomes: a line, a bounded-read failure, or channel
    /// close when the server reaches end of output.
    lines: Receiver<Result<String, String>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_done: Option<Receiver<()>>,
    cancellation: Option<crate::subagents::Cancellation>,
    /// An unconfined server's session, with the helpers it started. A
    /// confined server's helpers end with its `--die-with-parent` launcher.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    session: Option<crate::resource_guard::process::Group>,
}

impl StdioTransport {
    fn check_cancelled(&self) -> Result<(), String> {
        if let Some(reason) = self.cancellation.as_ref().and_then(|c| c.reason()) {
            return Err(reason.to_string());
        }
        Ok(())
    }

    fn stderr_note(&self) -> String {
        if let Some(done) = &self.stderr_done {
            let _ = done.recv_timeout(Duration::from_millis(50));
        }
        let raw = self
            .stderr
            .lock()
            .map(|buf| buf.clone())
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&raw).trim().to_string();
        if text.is_empty() {
            String::new()
        } else {
            format!("; stderr: {}", crate::traces::TraceStore::redact(&text))
        }
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        // Before the reap below, while the leader still owns the session.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(session) = self.session.take() {
            crate::sandbox::stop_group(session, Duration::from_secs(5));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl McpTransport for StdioTransport {
    fn exchange(&mut self, message: Value) -> Result<Option<Value>, String> {
        self.check_cancelled()?;
        let wanted = message.get("id").cloned();
        let mut line = serde_json::to_string(&message).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("server closed its input: {e}{}", self.stderr_note()))?;
        let Some(wanted) = wanted else {
            return Ok(None);
        };
        // One absolute deadline for the whole exchange: unrelated and
        // malformed lines consume time, they never extend it.
        let deadline = Instant::now() + TIMEOUT;
        let mut ignored = 0usize;
        loop {
            self.check_cancelled()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            // recv_timeout(0) still delivers a queued message.
            if remaining.is_zero() {
                return Err(format!(
                    "server did not answer in time{}",
                    malformed_note(ignored)
                ));
            }
            let slice = remaining.min(Duration::from_millis(100));
            let raw = match self.lines.recv_timeout(slice) {
                Ok(Ok(line)) => line,
                Ok(Err(reason)) => return Err(reason),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "server closed its output before answering{}{}",
                        malformed_note(ignored),
                        self.stderr_note()
                    ));
                }
            };
            let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                ignored += 1;
                continue;
            };
            if value.get("id") == Some(&wanted) {
                return Ok(Some(value));
            }
        }
    }
}

struct HttpTransport {
    url: String,
    headers: Vec<(String, String)>,
    session: Option<String>,
    client: reqwest::blocking::Client,
}

/// A controller-approved credential for one trusted MCP server: the exact
/// header and value delivered to the exact approved endpoint. Managed
/// delivery never follows redirects and never falls back to host
/// environment values.
#[derive(Clone, Debug)]
pub struct McpCredential {
    pub header: String,
    pub value: String,
}

impl McpTransport for HttpTransport {
    fn exchange(&mut self, message: Value) -> Result<Option<Value>, String> {
        let wanted = message.get("id").cloned();
        let mut request = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", VERSION)
            .json(&message);
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session);
        }
        for (name, value) in &self.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request.send().map_err(|e| e.to_string())?;
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
        {
            self.session = Some(session.to_string());
        }
        let status = response.status().as_u16();
        let Some(wanted) = wanted else {
            return Ok(None);
        };
        if !(200..300).contains(&status) {
            return Err(format!("server returned HTTP {status}"));
        }
        let is_stream = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/event-stream"));
        let mut reader = BufReader::new(response);
        if is_stream {
            // Match events while they stream: a matching answer returns
            // before the stream closes, and no more than MESSAGE_LIMIT is
            // buffered.
            let mut seen = 0usize;
            let mut ignored = 0usize;
            loop {
                let line = match read_line_capped(&mut reader, MESSAGE_LIMIT - seen) {
                    Ok(CappedLine::Line(line)) => line,
                    Ok(CappedLine::TooLong) => {
                        return Err(format!(
                            "server answer exceeds the {MESSAGE_LIMIT_TEXT} limit"
                        ));
                    }
                    Ok(CappedLine::End) => break,
                    Err(err) => return Err(read_failed(err, ignored)),
                };
                seen += line.len();
                let text = String::from_utf8_lossy(&line);
                let Some(data) = text.strip_prefix("data:") else {
                    continue;
                };
                match serde_json::from_str::<Value>(data.trim()) {
                    Ok(value) if value.get("id") == Some(&wanted) => return Ok(Some(value)),
                    Ok(_) => {}
                    Err(_) => ignored += 1,
                }
            }
            return Err(format!(
                "server stream held no matching answer{}",
                malformed_note(ignored)
            ));
        }
        let mut body = Vec::new();
        match reader
            .by_ref()
            .take((MESSAGE_LIMIT + 1) as u64)
            .read_to_end(&mut body)
        {
            Ok(_) => {}
            Err(err) => return Err(read_failed(err, 0)),
        }
        if body.len() > MESSAGE_LIMIT {
            return Err(format!(
                "server answer exceeds the {MESSAGE_LIMIT_TEXT} limit"
            ));
        }
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|e| format!("server answer could not be read: {e}"))
    }
}

fn open_transport(
    config: &Value,
    worker: Option<(&crate::sandbox::Sandbox, &std::path::Path)>,
    credential: Option<&McpCredential>,
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<(Box<dyn McpTransport>, Option<String>), String> {
    if let Some(url) = config["url"].as_str().filter(|value| !value.is_empty()) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err("MCP url must start with http:// or https://".to_string());
        }
        let mut builder = reqwest::blocking::Client::builder().timeout(TIMEOUT);
        let headers = match credential {
            // Managed delivery: exactly the approved header, no redirect,
            // and no host-environment value for any declared name.
            Some(cred) => {
                builder = builder.redirect(reqwest::redirect::Policy::none());
                vec![(cred.header.clone(), cred.value.clone())]
            }
            None => {
                let mut headers = Vec::new();
                for name in config["env_names"].as_array().cloned().unwrap_or_default() {
                    if let Some(name) = name.as_str() {
                        if let Ok(value) = std::env::var(name) {
                            headers.push((header_for(name), value));
                        }
                    }
                }
                headers
            }
        };
        return Ok((
            Box::new(HttpTransport {
                url: url.to_string(),
                headers,
                session: None,
                client: builder.build().map_err(|e| e.to_string())?,
            }),
            None,
        ));
    }
    let command = config["command"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "MCP record has no command or url".to_string())?;
    let args = config["args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    let secrets = config["env_names"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|name| std::env::var(name).ok().map(|value| (name, value)))
        .collect::<Vec<_>>();
    let secrets = secrets
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect::<Vec<_>>();
    let (mut child, unconfined) = if let Some((sandbox, root)) = worker {
        let (child, plan) = sandbox.spawn_with_stderr(root, command, &args, &secrets)?;
        (child, plan.unconfined_reason().map(str::to_string))
    } else {
        // An explicit operator connection probe is not a worker invocation.
        let scratch = crate::types::scratch_root().join("mcp");
        std::fs::create_dir_all(&scratch).map_err(|err| err.to_string())?;
        let mut cmd = Command::new(command);
        cmd.args(args).env_clear();
        for name in ["PATH", "HOME"] {
            if let Ok(value) = std::env::var(name) {
                cmd.env(name, value);
            }
        }
        let child = cmd
            .envs(secrets)
            .current_dir(&scratch)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not start '{command}': {e}"))?;
        // On Windows both arms return one type; the probe child is wrapped
        // so the transport sees a single shape.
        #[cfg(windows)]
        let child = crate::windows_isolation::ConfinedChild::from_std(child)
            .map_err(|e| format!("could not start '{command}': {e}"))?;
        (child, None)
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let session = unconfined
        .is_some()
        .then(|| crate::resource_guard::process::Group::observe(child.id()).ok())
        .flatten();
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_done = child.stderr.take().map(|mut stderr| {
        let buf = stderr_buf.clone();
        let (done_tx, done_rx) = mpsc::sync_channel(0);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = buf.lock() {
                            let room = STDERR_LIMIT.saturating_sub(guard.len());
                            if room > 0 {
                                guard.extend_from_slice(&chunk[..n.min(room)]);
                            }
                        }
                    }
                }
            }
            drop(done_tx);
        });
        done_rx
    });
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_line_capped(&mut reader, MESSAGE_LIMIT) {
                Ok(CappedLine::Line(line)) => {
                    let line = String::from_utf8_lossy(&line).into_owned();
                    if tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Ok(CappedLine::TooLong) => {
                    let _ = tx.send(Err(format!(
                        "server answer exceeds the {MESSAGE_LIMIT_TEXT} limit"
                    )));
                    break;
                }
                Ok(CappedLine::End) => break,
                Err(err) => {
                    let _ = tx.send(Err(format!("server output could not be read: {err}")));
                    break;
                }
            }
        }
    });
    Ok((
        Box::new(StdioTransport {
            child,
            stdin,
            lines: rx,
            stderr: stderr_buf,
            stderr_done,
            cancellation: cancellation.cloned(),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            session,
        }),
        unconfined,
    ))
}

/// HTTP header name for a declared environment variable such as
/// `EXAMPLE_API_KEY`: the server's own variable name is not a valid header
/// contract, so only an explicit `Authorization` style name is forwarded.
fn header_for(name: &str) -> String {
    if name.eq_ignore_ascii_case("AUTHORIZATION") {
        "Authorization".to_string()
    } else {
        format!("X-{}", name.replace('_', "-"))
    }
}

fn rpc(
    transport: &mut dyn McpTransport,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let reply = transport
        .exchange(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?
        .ok_or_else(|| "server sent no answer".to_string())?;
    if let Some(error) = reply.get("error") {
        return Err(format!(
            "server refused {method}: {}",
            error["message"].as_str().unwrap_or("unknown error")
        ));
    }
    Ok(reply["result"].clone())
}

fn handshake(transport: &mut dyn McpTransport) -> Result<Value, String> {
    let init = rpc(
        transport,
        1,
        "initialize",
        json!({
            "protocolVersion": VERSION,
            "capabilities": {},
            "clientInfo": {"name": "entropy-harness", "version": env!("CARGO_PKG_VERSION")}
        }),
    )?;
    transport.exchange(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
    Ok(init)
}

fn list_tools(transport: &mut dyn McpTransport) -> Result<Vec<Value>, String> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for page in 0..16u64 {
        let params = match &cursor {
            Some(cursor) => json!({"cursor": cursor}),
            None => json!({}),
        };
        let result = rpc(transport, 10 + page, "tools/list", params)?;
        tools.extend(result["tools"].as_array().cloned().unwrap_or_default());
        match result["nextCursor"].as_str() {
            Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
            _ => return Ok(tools),
        }
    }
    Err("tool list exceeds 16 pages".to_string())
}

/// Connect, negotiate and list tools. Never calls a tool.
pub fn probe(config: &Value, credential: Option<&McpCredential>) -> McpProbe {
    let mut transport = match open_transport(config, None, credential, None) {
        Ok((transport, _)) => transport,
        Err(err) => return McpProbe::failure(err),
    };
    let init = match handshake(transport.as_mut()) {
        Ok(init) => init,
        Err(err) => return McpProbe::failure(err),
    };
    match list_tools(transport.as_mut()) {
        Ok(tools) => McpProbe {
            ok: true,
            protocol_version: init["protocolVersion"].as_str().map(str::to_string),
            server_name: init["serverInfo"]["name"].as_str().map(str::to_string),
            tools,
            error: None,
        },
        Err(err) => McpProbe::failure(err),
    }
}

/// Call one tool. The caller must already have checked trust and that an
/// operator classified the tool as read-only.
pub fn call_tool(
    config: &Value,
    tool: &str,
    arguments: &Value,
    credential: Option<&McpCredential>,
) -> Result<Value, String> {
    call_tool_in(config, tool, arguments, None, credential, None).map(|(result, _)| result)
}

pub(crate) fn call_tool_in(
    config: &Value,
    tool: &str,
    arguments: &Value,
    worker: Option<(&crate::sandbox::Sandbox, &std::path::Path)>,
    credential: Option<&McpCredential>,
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<(Value, Option<String>), String> {
    if !arguments.is_object() {
        return Err("tool arguments must be an object".to_string());
    }
    let (mut transport, notice) = open_transport(config, worker, credential, cancellation)?;
    let result = handshake(transport.as_mut()).and_then(|_| {
        rpc(
            transport.as_mut(),
            20,
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
        )
    });
    match result {
        Ok(result) => Ok((result, notice)),
        Err(err) => Err(notice
            .map(|why| format!("unconfined: {why}\n{err}"))
            .unwrap_or(err)),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod session_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn dropping_an_unconfined_server_ends_its_helpers() {
        let root = crate::types::scratch_root().join(format!("mcp-drop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let server = root.join("server.sh");
        std::fs::write(
            &server,
            "#!/bin/bash\nset -m\n(while [ -d \"$PWD\" ]; do echo x >> log; sleep 0.02; done) </dev/null >/dev/null 2>&1 &\ncat >/dev/null\n",
        )
        .unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut sandbox = crate::sandbox::Sandbox::default();
        sandbox.settings.sandbox.mode = crate::sandbox::Mode::Off;
        let (transport, unconfined) = open_transport(
            &json!({"command": server.to_str().unwrap()}),
            Some((&sandbox, &root)),
            None,
            None,
        )
        .unwrap();
        assert!(unconfined.is_some());
        let size = || {
            std::fs::metadata(root.join("log"))
                .map(|m| m.len())
                .unwrap_or(0)
        };
        while size() == 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(transport);
        let stopped = size();
        std::thread::sleep(Duration::from_millis(200));
        let after = size();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(after, stopped, "the helper still writes");
    }

    #[test]
    fn stdio_exchange_respects_cancellation() {
        let (cancellation, signals) = crate::subagents::Cancellation::detached_controlled();
        let config = json!({
            "command": "python3",
            "args": ["-c", "import sys, time\nsys.stdin.readline()\ntime.sleep(10)\n"],
            "env_names": []
        });
        let (mut transport, _) = open_transport(&config, None, None, Some(&cancellation)).unwrap();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            signals
                .stopped
                .store(true, std::sync::atomic::Ordering::Release);
        });
        let started = Instant::now();
        let err = transport
            .exchange(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
            .unwrap_err();
        let elapsed = started.elapsed();
        stopper.join().unwrap();
        assert!(err.contains("stopped"), "unexpected cancel error: {err}");
        assert!(
            elapsed < Duration::from_secs(5),
            "cancellation took too long: {elapsed:?}"
        );
    }
}
