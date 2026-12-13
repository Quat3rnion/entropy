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
use std::io::{BufRead, BufReader, Write};
// The worker child is a std process on Unix and a confined-process shim on
// Windows; both expose the same fields and methods the transport needs.
#[cfg(windows)]
use crate::windows_isolation::{ConfinedChild as Child, ConfinedChildStdin as ChildStdin};
#[cfg(not(windows))]
use std::process::{Child, ChildStdin};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

const VERSION: &str = "2025-11-25";
const TIMEOUT: Duration = Duration::from_secs(25);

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
    lines: Receiver<String>,
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl McpTransport for StdioTransport {
    fn exchange(&mut self, message: Value) -> Result<Option<Value>, String> {
        let wanted = message.get("id").cloned();
        let mut line = serde_json::to_string(&message).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("server closed its input: {e}"))?;
        let Some(wanted) = wanted else {
            return Ok(None);
        };
        loop {
            let raw = self
                .lines
                .recv_timeout(TIMEOUT)
                .map_err(|_| "server did not answer in time".to_string())?;
            let Ok(value) = serde_json::from_str::<Value>(&raw) else {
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
        let body = response.text().map_err(|e| e.to_string())?;
        if is_stream {
            for line in body.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    if let Ok(value) = serde_json::from_str::<Value>(data.trim()) {
                        if value.get("id") == Some(&wanted) {
                            return Ok(Some(value));
                        }
                    }
                }
            }
            return Err("server stream held no matching answer".to_string());
        }
        serde_json::from_str(&body)
            .map(Some)
            .map_err(|e| format!("server answer could not be read: {e}"))
    }
}

fn open_transport(
    config: &Value,
    worker: Option<(&crate::sandbox::Sandbox, &std::path::Path)>,
    credential: Option<&McpCredential>,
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
        let (child, plan) = sandbox.spawn(root, command, &args, &secrets)?;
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
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("could not start '{command}': {e}"))?;
        // On Windows both arms return one type; the probe child is wrapped
        // so the transport sees a single shape.
        #[cfg(windows)]
        let child = crate::windows_isolation::ConfinedChild::from_std(child)
            .map_err(|e| format!("could not start '{command}': {e}"))?;
        (child, None)
    };
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    Ok((
        Box::new(StdioTransport {
            child,
            stdin,
            lines: rx,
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
    let mut transport = match open_transport(config, None, credential) {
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
    call_tool_in(config, tool, arguments, None, credential).map(|(result, _)| result)
}

pub(crate) fn call_tool_in(
    config: &Value,
    tool: &str,
    arguments: &Value,
    worker: Option<(&crate::sandbox::Sandbox, &std::path::Path)>,
    credential: Option<&McpCredential>,
) -> Result<(Value, Option<String>), String> {
    if !arguments.is_object() {
        return Err("tool arguments must be an object".to_string());
    }
    let (mut transport, notice) = open_transport(config, worker, credential)?;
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
