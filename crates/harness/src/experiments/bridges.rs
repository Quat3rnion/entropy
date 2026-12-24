//! One-turn protocol bridges for model-only experiment turns.
//!
//! Each bridge drives exactly one model turn against an external agent
//! process that the parent already sandboxed:
//!
//! * `codex` speaks the Codex app-server JSON-RPC protocol over stdio
//!   (newline-delimited JSON without the `"jsonrpc"` header), following the
//!   current upstream schema: `initialize` + `initialized`, `model/list`,
//!   `thread/start`, `turn/start`, `item/*` and `turn/completed`
//!   notifications, and `turn/interrupt` for cancellation.
//! * `acp` speaks the Agent Client Protocol v1 over stdio with the
//!   `agent-client-protocol` schema types: `initialize`, `session/new`,
//!   model selection through `session/set_config_option` (or the legacy
//!   `session/set_model`), one `session/prompt` turn and `session/cancel`
//!   for fail-closed stops.
//!
//! The turn is model-only: no native tool, terminal, edit, approval or
//! permission is ever granted, and the requested model must be confirmed by
//! the agent; anything else fails the turn closed. Only the final response
//! text is returned; agent and provider error bodies are quoted briefly or
//! not at all. The parent owns the sandbox, the usage bound and the output
//! policy; the bridge owns bounded I/O, the deadline and cleanup.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::task::Poll;
use std::time::{Duration, Instant};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, Implementation, InitializeRequest, NewSessionRequest,
    PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionNotification, SetSessionConfigOptionRequest, TextContent,
};
use agent_client_protocol::{Agent, Client, Error, ErrorCode, Lines};
use futures_sink::Sink;
use serde_json::{json, Value};

/// Total stdout bytes the bridge reads for one turn.
const OUTPUT_LIMIT: u64 = 8 * 1024 * 1024;
/// Cancellation and deadline polling interval while waiting on the agent.
const POLL: Duration = Duration::from_millis(50);
/// Grace period for an acknowledged turn interruption before teardown.
const INTERRUPT_WAIT: Duration = Duration::from_secs(1);
/// Grace period for the agent process to exit after its stdin closed.
const TEARDOWN: Duration = Duration::from_secs(2);
/// Short pause before failing a turn after `session/cancel`.
const CANCEL_SETTLE: Duration = Duration::from_millis(100);
/// Longest agent-supplied detail quoted in an error.
const DETAIL_LIMIT: usize = 300;
/// Longest `model/list` pagination walk.
const MODEL_PAGES: usize = 20;

const CANCELLED: &str = "The experiment turn was cancelled.";

/// Run one model-only experiment turn against an external agent.
///
/// The command is already sandboxed and configured by the parent; the bridge
/// takes over its stdio and drives one turn of `protocol` (`"codex"` or
/// `"acp"`). Returns only the final response text.
pub(super) fn turn(
    mut command: Command,
    protocol: &str,
    model: &str,
    prompt: &str,
    seconds: u32,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    if cancelled() {
        return Err(CANCELLED.into());
    }
    check_inputs(model, prompt, seconds)?;
    // The bridge drives the agent over its stdio; stderr is discarded so a
    // chatty agent cannot fill a pipe and block the turn.
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    match protocol {
        "codex" => turn_codex(command, model, prompt, seconds, cancelled),
        "acp" => turn_acp(command, model, prompt, seconds, cancelled),
        other => Err(format!("Unknown experiment bridge protocol '{other}'.")),
    }
}

fn check_inputs(model: &str, prompt: &str, seconds: u32) -> Result<(), String> {
    if model.trim().is_empty() || model.contains('\0') {
        return Err("Select an experiment model.".into());
    }
    if prompt.trim().is_empty() || prompt.contains('\0') {
        return Err("The experiment prompt is empty.".into());
    }
    if seconds == 0 {
        return Err("The experiment turn deadline must be positive.".into());
    }
    Ok(())
}

/// Spawn the operator's already-sandboxed command; `turn` has already taken
/// over its stdio.
fn spawn_agent(
    mut command: Command,
) -> Result<(Child, std::process::ChildStdin, std::process::ChildStdout), String> {
    let mut child = command
        .spawn()
        .map_err(|err| format!("Could not start the experiment agent: {err}"))?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    Ok((child, stdin, stdout))
}

/// Bounded wait for the agent process to exit after its stdin closed.
fn wait_for_exit(child: &mut Child, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => return false,
        }
    }
}

/// Bound and trim agent-supplied detail so a provider body cannot leak into
/// an error.
fn detail(text: &str) -> String {
    let trimmed = text.trim();
    let end = trimmed
        .char_indices()
        .nth(DETAIL_LIMIT)
        .map(|(index, _)| index)
        .unwrap_or(trimmed.len());
    trimmed[..end].to_string()
}

/// Quote a JSON-RPC error briefly: never the full provider body.
fn jsonrpc_error(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown error");
    format!("The app-server reported an error: {}", detail(message))
}

/// The `error` notification carries the same shape as a JSON-RPC error.
fn error_notification(message: &Value) -> String {
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    jsonrpc_error(&params)
}

fn unreadable_message() -> String {
    format!("The app-server output exceeded the {OUTPUT_LIMIT} byte limit or was unreadable.")
}

// ---------------------------------------------------------------------------
// Codex app-server bridge
// ---------------------------------------------------------------------------

/// One event delivered by the codex reader thread.
enum ReadEvent {
    /// A parsed JSON object line from the agent.
    Line(Value),
    /// stdout reached EOF: the agent exited or hit the output limit.
    Eof,
    /// A line that is not a JSON object.
    Unreadable,
}

/// One outcome of a bounded wait on the agent.
enum Wait {
    Message(Value),
    Closed,
    Unreadable,
    Cancelled,
    Deadline,
}

/// Wait one polling slice for the next agent event, enforcing the deadline
/// and the cancellation callback between reads.
fn wait_event(
    events: &mpsc::Receiver<ReadEvent>,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Wait {
    loop {
        if cancelled() {
            return Wait::Cancelled;
        }
        if Instant::now() >= deadline {
            return Wait::Deadline;
        }
        match events.recv_timeout(POLL) {
            Ok(ReadEvent::Line(value)) => return Wait::Message(value),
            Ok(ReadEvent::Eof) => return Wait::Closed,
            Ok(ReadEvent::Unreadable) => return Wait::Unreadable,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Wait::Closed,
        }
    }
}

/// Why a codex turn stopped before producing final text.
enum Fail {
    Cancelled,
    Deadline(&'static str),
    Protocol(String),
}

fn fail_message(fail: Fail) -> String {
    match fail {
        Fail::Cancelled => CANCELLED.into(),
        Fail::Deadline(phase) => format!("The experiment turn timed out during {phase}."),
        Fail::Protocol(message) => message,
    }
}

struct CodexBridge<'a> {
    events: mpsc::Receiver<ReadEvent>,
    outbound: mpsc::Sender<String>,
    deadline: Instant,
    cancelled: &'a mut dyn FnMut() -> bool,
    next_id: i64,
}

impl CodexBridge<'_> {
    fn send(&self, message: Value) {
        let _ = self.outbound.send(message.to_string());
    }

    fn request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"method": method, "id": id, "params": params}));
        id
    }

    fn wait(&mut self) -> Wait {
        wait_event(&self.events, self.deadline, self.cancelled)
    }

    /// Deny a server-initiated request (approval, elicitation, tool call)
    /// with a JSON-RPC error.
    fn deny(&self, id: Value) {
        self.send(json!({
            "id": id,
            "error": {
                "code": -32601,
                "message": "The experiment bridge does not grant approvals or client requests.",
            },
        }));
    }

    /// Wait for the response to `id`. Server requests are denied and skipped;
    /// unrelated notifications are ignored, except the `error` notification.
    fn response(&mut self, id: i64, phase: &'static str) -> Result<Value, Fail> {
        loop {
            match self.wait() {
                Wait::Message(message) => {
                    if message.get("id").is_some() {
                        if message.get("method").is_some() {
                            // A server request during the handshake: deny it
                            // and keep waiting for our response.
                            let request_id = message.get("id").cloned().unwrap_or(Value::Null);
                            self.deny(request_id);
                            continue;
                        }
                        if message["id"].as_i64() != Some(id) {
                            return Err(Fail::Protocol(
                                "The app-server responded out of order.".into(),
                            ));
                        }
                        return Ok(message);
                    }
                    if message.get("method").and_then(Value::as_str) == Some("error") {
                        return Err(Fail::Protocol(error_notification(&message)));
                    }
                }
                Wait::Closed => {
                    return Err(Fail::Protocol(
                        "The app-server closed the connection.".into(),
                    ))
                }
                Wait::Unreadable => return Err(Fail::Protocol(unreadable_message())),
                Wait::Cancelled => return Err(Fail::Cancelled),
                Wait::Deadline => return Err(Fail::Deadline(phase)),
            }
        }
    }

    /// Send `turn/interrupt` and give the app-server a bounded moment to
    /// acknowledge it before teardown closes its stdin.
    fn interrupt(&mut self, thread_id: &str, turn_id: &str) {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({
            "method": "turn/interrupt",
            "id": id,
            "params": {"threadId": thread_id, "turnId": turn_id},
        }));
        let until = Instant::now() + INTERRUPT_WAIT;
        while Instant::now() < until {
            match self.events.recv_timeout(POLL) {
                Ok(ReadEvent::Line(message)) => {
                    if message.get("method").and_then(Value::as_str) == Some("turn/completed") {
                        return;
                    }
                }
                Ok(ReadEvent::Eof) | Ok(ReadEvent::Unreadable) => return,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn turn_codex(
    command: Command,
    model: &str,
    prompt: &str,
    seconds: u32,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    let (mut child, stdin, stdout) = spawn_agent(command)?;

    // The reader bounds total stdout and reports the stream ending once; the
    // writer turns channel messages into lines on the agent's stdin.
    let (event_tx, event_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut lines = BufReader::new(stdout.take(OUTPUT_LIMIT)).lines();
        while let Some(line) = lines.next() {
            let event = match line {
                Ok(line) => match serde_json::from_str::<Value>(&line) {
                    Ok(value) if value.is_object() => ReadEvent::Line(value),
                    _ => ReadEvent::Unreadable,
                },
                Err(_) => ReadEvent::Unreadable,
            };
            let fatal = matches!(event, ReadEvent::Unreadable);
            if event_tx.send(event).is_err() {
                return;
            }
            if fatal {
                return;
            }
        }
        let _ = event_tx.send(ReadEvent::Eof);
    });
    let (outbound_tx, outbound_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut stdin = stdin;
        while let Ok(line) = outbound_rx.recv() {
            if stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush())
                .is_err()
            {
                break;
            }
        }
    });

    let mut bridge = CodexBridge {
        events: event_rx,
        outbound: outbound_tx,
        deadline: Instant::now() + Duration::from_secs(u64::from(seconds)),
        cancelled,
        next_id: 0,
    };

    let outcome = run_codex_turn(&mut bridge, model, prompt);
    // Teardown: dropping the bridge drops the only stdin sender, which is the
    // app-server's shutdown signal. Give it a bounded moment, then kill it.
    drop(bridge);
    let exited = wait_for_exit(&mut child, TEARDOWN);
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
    }
    outcome.map_err(fail_message)
}

fn run_codex_turn(bridge: &mut CodexBridge, model: &str, prompt: &str) -> Result<String, Fail> {
    // 1. Handshake: initialize, then the initialized notification.
    let id = bridge.request(
        "initialize",
        json!({"clientInfo": {
            "name": "entropy",
            "title": "Entropy experiments",
            "version": env!("CARGO_PKG_VERSION"),
        }}),
    );
    let message = bridge.response(id, "initialize")?;
    if let Some(error) = message.get("error") {
        return Err(Fail::Protocol(jsonrpc_error(error)));
    }
    let result = message
        .get("result")
        .and_then(Value::as_object)
        .ok_or(Fail::Protocol(
            "The app-server returned no initialize result.".into(),
        ))?;
    if !result
        .get("userAgent")
        .and_then(Value::as_str)
        .is_some_and(|agent| !agent.is_empty())
    {
        return Err(Fail::Protocol(
            "The app-server did not complete the initialize handshake.".into(),
        ));
    }
    bridge.send(json!({"method": "initialized", "params": {}}));

    // 2. The requested model must be offered by the app-server.
    let mut offered = false;
    let mut catalog_exhausted = false;
    let mut cursor: Option<String> = None;
    for _ in 0..MODEL_PAGES {
        let mut params = json!({});
        if let Some(cursor) = &cursor {
            params["cursor"] = json!(cursor);
        }
        let id = bridge.request("model/list", params);
        let message = bridge.response(id, "model catalog")?;
        if let Some(error) = message.get("error") {
            return Err(Fail::Protocol(jsonrpc_error(error)));
        }
        let result = message.get("result").ok_or(Fail::Protocol(
            "The app-server returned no model catalog.".into(),
        ))?;
        let data = result
            .get("data")
            .and_then(Value::as_array)
            .ok_or(Fail::Protocol(
                "The app-server returned no model catalog.".into(),
            ))?;
        for entry in data {
            for key in ["model", "id"] {
                if entry.get(key).and_then(Value::as_str) == Some(model) {
                    offered = true;
                }
            }
        }
        match result.get("nextCursor").and_then(Value::as_str) {
            Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
            _ => {
                catalog_exhausted = true;
                break;
            }
        }
    }
    if !offered {
        return Err(Fail::Protocol(if catalog_exhausted {
            format!("Model '{model}' is not offered by this app-server.")
        } else {
            "The model catalog is too long to confirm the requested model.".into()
        }));
    }

    // 3. One ephemeral thread pinned to the requested model, with approvals
    //    denied up front.
    let id = bridge.request(
        "thread/start",
        json!({"model": model, "approvalPolicy": "never", "ephemeral": true}),
    );
    let message = bridge.response(id, "thread start")?;
    if let Some(error) = message.get("error") {
        return Err(Fail::Protocol(jsonrpc_error(error)));
    }
    let result = message
        .get("result")
        .ok_or(Fail::Protocol("The app-server returned no thread.".into()))?;
    let thread_id = result
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or(Fail::Protocol(
            "The app-server returned no thread id.".into(),
        ))?;
    if result.get("model").and_then(Value::as_str) != Some(model) {
        return Err(Fail::Protocol(
            "The app-server applied a different model than the experiment requested.".into(),
        ));
    }

    // 4. One turn carrying the prompt. The process is already sandboxed by
    //    the parent, so codex applies no sandbox of its own.
    let id = bridge.request(
        "turn/start",
        json!({
            "threadId": thread_id,
            "input": [{"type": "text", "text": prompt}],
            "sandboxPolicy": {"type": "externalSandbox", "networkAccess": "enabled"},
        }),
    );
    let message = bridge.response(id, "turn start")?;
    if let Some(error) = message.get("error") {
        return Err(Fail::Protocol(jsonrpc_error(error)));
    }
    let turn_id = message
        .get("result")
        .and_then(|result| result.get("turn"))
        .and_then(|turn| turn.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or(Fail::Protocol("The app-server returned no turn id.".into()))?;

    // 5. Stream notifications until the turn completes. Only completed agent
    //    messages count as response text; every other item type is a denied
    //    native tool.
    let mut text = String::new();
    loop {
        match bridge.wait() {
            Wait::Message(message) => {
                if message.get("id").is_some() && message.get("method").is_some() {
                    // A server request (approval, elicitation, tool call):
                    // deny it, interrupt the turn and fail closed.
                    let request_id = message.get("id").cloned().unwrap_or(Value::Null);
                    bridge.deny(request_id);
                    bridge.interrupt(thread_id, turn_id);
                    return Err(Fail::Protocol(
                        "The app-server requested client interaction, which the experiment denies."
                            .into(),
                    ));
                }
                match message.get("method").and_then(Value::as_str) {
                    Some("error") => {
                        return Err(Fail::Protocol(error_notification(&message)));
                    }
                    Some("item/started") | Some("item/completed") => {
                        let params = message.get("params").cloned().unwrap_or(Value::Null);
                        let item = params.get("item").cloned().unwrap_or(Value::Null);
                        let item_type = item
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        match item_type {
                            "agentMessage" => {
                                if message.get("method").and_then(Value::as_str)
                                    == Some("item/completed")
                                {
                                    if params.get("threadId").and_then(Value::as_str)
                                        != Some(thread_id)
                                        || params.get("turnId").and_then(Value::as_str)
                                            != Some(turn_id)
                                    {
                                        return Err(Fail::Protocol(
                                            "The app-server reported agent output from an unexpected turn.".into(),
                                        ));
                                    }
                                    match item.get("text").and_then(Value::as_str) {
                                        Some(chunk) => text.push_str(chunk),
                                        None => {
                                            return Err(Fail::Protocol(
                                                "The app-server completed an agent message without text.".into(),
                                            ));
                                        }
                                    }
                                }
                            }
                            "reasoning" | "plan" | "userMessage" => {}
                            other => {
                                bridge.interrupt(thread_id, turn_id);
                                return Err(Fail::Protocol(format!(
                                    "The model used the native tool '{}', which the experiment denies.",
                                    detail(other)
                                )));
                            }
                        }
                    }
                    Some("model/rerouted") => {
                        let params = message.get("params");
                        if params
                            .and_then(|params| params.get("toModel"))
                            .and_then(Value::as_str)
                            != Some(model)
                        {
                            bridge.interrupt(thread_id, turn_id);
                            return Err(Fail::Protocol(
                                "The app-server rerouted the model mid-turn.".into(),
                            ));
                        }
                    }
                    Some("turn/completed") => {
                        let params = message.get("params");
                        let turn = params.and_then(|params| params.get("turn"));
                        if params
                            .and_then(|params| params.get("threadId"))
                            .and_then(Value::as_str)
                            != Some(thread_id)
                            || turn.and_then(|turn| turn.get("id")).and_then(Value::as_str)
                                != Some(turn_id)
                        {
                            return Err(Fail::Protocol(
                                "The app-server completed an unexpected turn.".into(),
                            ));
                        }
                        match turn
                            .and_then(|turn| turn.get("status"))
                            .and_then(Value::as_str)
                        {
                            Some("completed") => {
                                if text.trim().is_empty() {
                                    return Err(Fail::Protocol(
                                        "The model returned no text.".into(),
                                    ));
                                }
                                return Ok(text);
                            }
                            Some("failed") => {
                                let message = turn
                                    .and_then(|turn| turn.get("error"))
                                    .and_then(|error| error.get("message"))
                                    .and_then(Value::as_str);
                                return Err(Fail::Protocol(match message {
                                    Some(message) => {
                                        format!("The model turn failed: {}", detail(message))
                                    }
                                    None => "The model turn failed.".into(),
                                }));
                            }
                            Some("interrupted") => {
                                return Err(Fail::Protocol(
                                    "The model turn was interrupted.".into(),
                                ));
                            }
                            _ => {
                                return Err(Fail::Protocol(
                                    "The app-server reported an unexpected turn status.".into(),
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Wait::Closed => {
                return Err(Fail::Protocol(
                    "The app-server closed the connection before the turn completed.".into(),
                ))
            }
            Wait::Unreadable => return Err(Fail::Protocol(unreadable_message())),
            Wait::Cancelled => {
                bridge.interrupt(thread_id, turn_id);
                return Err(Fail::Cancelled);
            }
            Wait::Deadline => {
                bridge.interrupt(thread_id, turn_id);
                return Err(Fail::Deadline("turn"));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Antigravity ACP bridge
// ---------------------------------------------------------------------------

type AgentConnection = agent_client_protocol::v1::ConnectionTo<Agent>;

/// Why the prompt turn stopped before a normal completion.
enum TurnStop {
    /// The agent reported a tool call.
    Tool,
    /// The agent requested a permission.
    Approval,
    /// The operator cancelled the turn.
    Cancelled,
    /// The turn deadline elapsed.
    Deadline,
    /// The agent exited before the turn completed.
    Gone,
}

fn acp_stop_message(stop: TurnStop) -> String {
    match stop {
        TurnStop::Tool => "The experiment denies tool use.".into(),
        TurnStop::Approval => "The experiment denies permission requests.".into(),
        TurnStop::Cancelled => CANCELLED.into(),
        TurnStop::Deadline => "The experiment turn timed out.".into(),
        TurnStop::Gone => "The ACP agent exited before the turn completed.".into(),
    }
}

/// Wrap a bridge failure as an internal protocol error.
fn acp_internal(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::INTERNAL_ERROR, message.into())
}

/// Quote an SDK error briefly so a provider body cannot leak.
fn acp_error(err: Error) -> String {
    detail(&err.to_string())
}

/// Run one handshake phase under the same bounded wait as the prompt turn.
async fn acp_phase<F>(
    future: F,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
    agent_gone: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<F::Output, TurnStop>
where
    F: std::future::Future,
{
    let mut future = std::pin::pin!(future);
    loop {
        if cancelled() {
            return Err(TurnStop::Cancelled);
        }
        if agent_gone.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(TurnStop::Gone);
        }
        if Instant::now() >= deadline {
            return Err(TurnStop::Deadline);
        }
        match tokio::time::timeout(POLL, &mut future).await {
            Ok(output) => return Ok(output),
            Err(_) => continue,
        }
    }
}

/// Run one SDK request phase: bounded like the prompt turn, with bridge
/// failures wrapped as internal protocol errors.
async fn acp_request<T>(
    future: impl std::future::Future<Output = Result<T, Error>>,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
    agent_gone: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<T, Error> {
    acp_phase(future, deadline, cancelled, agent_gone)
        .await
        .map_err(|stop| acp_internal(acp_stop_message(stop)))?
        .map_err(|err| acp_internal(acp_error(err)))
}

/// The agent's model selector resolved from `configOptions`, with the
/// grouped options flattened in group order.
struct ModelSelector {
    config_id: String,
    current: String,
    models: Vec<String>,
}

fn model_selector(options: &[SessionConfigOption]) -> Option<ModelSelector> {
    let option = options
        .iter()
        .find(|option| option.category == Some(SessionConfigOptionCategory::Model))?;
    let SessionConfigKind::Select(select) = &option.kind else {
        return None;
    };
    let models = match &select.options {
        SessionConfigSelectOptions::Ungrouped(flat) => {
            flat.iter().map(|model| model.value.to_string()).collect()
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .map(|model| model.value.to_string())
            .collect(),
        // The enum is non-exhaustive across protocol versions: an unknown
        // shape offers no selectable value.
        _ => Vec::new(),
    };
    Some(ModelSelector {
        config_id: option.id.to_string(),
        current: select.current_value.to_string(),
        models,
    })
}

/// The selectable model ids of the legacy `models.availableModels` object
/// that the typed schema drops.
fn legacy_model_ids(models: &Value) -> Option<Vec<String>> {
    let available = models.get("availableModels")?.as_array()?;
    let mut out = Vec::new();
    for model in available {
        if let Some(id) = model
            .get("modelId")
            .or_else(|| model.get("id"))
            .and_then(Value::as_str)
        {
            out.push(id.to_string());
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Text of a content block, when it is plain text. Other blocks (images,
/// resources) carry no chat text in a model-only turn.
fn text_of(block: agent_client_protocol::v1::schema::ContentBlock) -> Option<String> {
    match block {
        agent_client_protocol::v1::schema::ContentBlock::Text(text) => Some(text.text),
        _ => None,
    }
}

/// The SDK sink that writes one JSON-RPC line per `start_send` into the
/// agent's stdin through the writer thread. Dropping the sink ends the
/// channel; the writer thread then drops stdin, which is the ACP shutdown
/// signal for the agent.
struct StdinWriter {
    tx: mpsc::Sender<Option<String>>,
}

impl Sink<String> for StdinWriter {
    type Error = io::Error;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: std::pin::Pin<&mut Self>, line: String) -> Result<(), Self::Error> {
        // StdinWriter is Unpin, so the pin can be dissolved for the send.
        self.get_mut()
            .tx
            .send(Some(line + "\n"))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the stdin writer is gone"))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        // The close marker is optional: dropping the sender has the same
        // effect. Either way the writer thread exits and stdin closes.
        let _ = self.get_mut().tx.send(None);
        Poll::Ready(Ok(()))
    }
}

/// Select the requested model through the protocol the agent actually
/// advertises and require confirmation before the prompt runs. Every failure
/// mode is closed: no catalog, an unoffered model, a rejected set or an
/// unconfirmed selection all fail the turn; there is no fallback.
#[allow(clippy::too_many_arguments)]
async fn select_acp_model(
    connection: &AgentConnection,
    session_id: agent_client_protocol::v1::schema::SessionId,
    options: &[SessionConfigOption],
    legacy: &std::sync::Arc<std::sync::Mutex<Option<Value>>>,
    model: &str,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
    agent_gone: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), Error> {
    if let Some(selector) = model_selector(options) {
        if !selector.models.iter().any(|offered| offered == model) {
            return Err(acp_internal(format!(
                "Model '{model}' is not offered by this agent."
            )));
        }
        let response = acp_request(
            connection
                .send_request(SetSessionConfigOptionRequest::new(
                    session_id,
                    selector.config_id.clone(),
                    SessionConfigOptionValue::value_id(model.to_string()),
                ))
                .block_task(),
            deadline,
            cancelled,
            agent_gone,
        )
        .await?;
        return match model_selector(&response.config_options) {
            Some(selector) if selector.current == model => Ok(()),
            _ => Err(acp_internal(
                "The agent did not confirm the model selection.",
            )),
        };
    }
    // A legacy agent exposes `models.availableModels`, which the typed schema
    // drops; the reader tees the wire copy for exactly this path.
    let catalog = legacy
        .lock()
        .unwrap()
        .clone()
        .and_then(|models| legacy_model_ids(&models))
        .ok_or_else(|| acp_internal("The ACP agent offers no model selection."))?;
    if !catalog.iter().any(|offered| offered == model) {
        return Err(acp_internal(format!(
            "Model '{model}' is not offered by this agent."
        )));
    }
    let request = agent_client_protocol::UntypedMessage::new(
        "session/set_model",
        json!({"sessionId": session_id.to_string(), "modelId": model}),
    )
    .map_err(|err| acp_internal(format!("encode session/set_model: {err}")))?;
    let response = acp_request(
        connection.send_request(request).block_task(),
        deadline,
        cancelled,
        agent_gone,
    )
    .await?;
    // An acknowledgment that restates the models must confirm the choice; an
    // empty acknowledgment counts as success.
    match response
        .get("models")
        .and_then(|models| models.get("currentModelId"))
    {
        None => Ok(()),
        Some(current) if current.as_str() == Some(model) => Ok(()),
        _ => Err(acp_internal(
            "The agent did not confirm the model selection.",
        )),
    }
}

fn turn_acp(
    command: Command,
    model: &str,
    prompt: &str,
    seconds: u32,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    // ACP session/new requires an absolute cwd; the agent runs wherever the
    // parent placed it, so that is the only honest choice.
    let session_cwd = match command.get_current_dir() {
        Some(dir) => dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()),
        None => std::env::current_dir()
            .map_err(|err| format!("resolve the working directory: {err}"))?,
    };
    let (mut child, stdin, stdout) = spawn_agent(command)?;

    // The writer thread turns channel messages into lines on the agent's
    // stdin; closing the channel drops stdin, the ACP shutdown signal.
    let (writer_tx, writer_rx) = mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        let mut stdin = stdin;
        while let Ok(Some(line)) = writer_rx.recv() {
            if stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.flush())
                .is_err()
            {
                break;
            }
        }
    });

    // The reader feeds the SDK line transport and reports the stream ending
    // once; it also tees the legacy `models` object the typed schema drops.
    let agent_gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (line_tx, line_rx) = futures_channel::mpsc::unbounded::<io::Result<String>>();
    let legacy = std::sync::Arc::new(std::sync::Mutex::new(None::<Value>));
    let legacy_for_reader = legacy.clone();
    let agent_gone_for_reader = agent_gone.clone();
    std::thread::spawn(move || {
        let mut lines = BufReader::new(stdout.take(OUTPUT_LIMIT)).lines();
        loop {
            match lines.next() {
                Some(Ok(line)) => {
                    if line.contains("availableModels") {
                        if let Ok(value) = serde_json::from_str::<Value>(&line) {
                            if let Some(models) = value.get("result").and_then(|r| r.get("models"))
                            {
                                *legacy_for_reader.lock().unwrap() = Some(models.clone());
                            }
                        }
                    }
                    if line_tx.unbounded_send(Ok(line)).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        agent_gone_for_reader.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let tool_denied = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let approval_denied = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let live_session = std::sync::Arc::new(std::sync::OnceLock::<String>::new());

    // Every tool call denies the turn; every permission request is answered
    // with the canonical cancelled outcome and denies the turn.
    let notification_text = text.clone();
    let notification_session = live_session.clone();
    let notification_tools = tool_denied.clone();
    let builder = Client.v1().on_receive_notification(
        async move |notification: SessionNotification, _cx| {
            let live = match notification_session.get() {
                Some(session) => *session == notification.session_id.to_string(),
                None => false,
            };
            if live {
                match notification.update {
                    agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(chunk) => {
                        if let Some(chunk_text) = text_of(chunk.content) {
                            if let Ok(mut collected) = notification_text.lock() {
                                collected.push_str(&chunk_text);
                            }
                        }
                    }
                    agent_client_protocol::v1::schema::SessionUpdate::ToolCall(_)
                    | agent_client_protocol::v1::schema::SessionUpdate::ToolCallUpdate(_) => {
                        notification_tools.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    _ => {}
                }
            }
            Ok(())
        },
        agent_client_protocol::on_receive_notification!(),
    );
    let permission_session = live_session.clone();
    let permission_denied = approval_denied.clone();
    let builder = builder.on_receive_request(
        async move |request: RequestPermissionRequest, responder, _cx| {
            let live = match permission_session.get() {
                Some(session) => *session == request.session_id.to_string(),
                None => false,
            };
            if live {
                permission_denied.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            responder.respond(RequestPermissionResponse::new(
                RequestPermissionOutcome::Cancelled,
            ))
        },
        agent_client_protocol::on_receive_request!(),
    );

    let bridge = Lines::new(StdinWriter { tx: writer_tx }, line_rx);
    let deadline = Instant::now() + Duration::from_secs(u64::from(seconds));

    let text_for_turn = text.clone();
    let session_for_turn = live_session.clone();
    let tools_for_turn = tool_denied.clone();
    let approvals_for_turn = approval_denied.clone();
    let gone_for_turn = agent_gone.clone();
    let legacy_for_turn = legacy.clone();
    let outcome = {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("build the ACP runtime: {err}"))?;
        runtime.block_on(
            builder.connect_with(bridge, move |connection: AgentConnection| {
                let text = text_for_turn.clone();
                let live_session = session_for_turn.clone();
                let tool_denied = tools_for_turn.clone();
                let approval_denied = approvals_for_turn.clone();
                let agent_gone = gone_for_turn.clone();
                let legacy = legacy_for_turn.clone();
                async move {
                    // 1. initialize, pinned to protocol version 1.
                    let mut initialize = InitializeRequest::new(ProtocolVersion::V1);
                    initialize.client_info =
                        Some(Implementation::new("entropy", env!("CARGO_PKG_VERSION")));
                    let initialized = acp_request(
                        connection.send_request(initialize).block_task(),
                        deadline,
                        cancelled,
                        &agent_gone,
                    )
                    .await?;
                    if initialized.protocol_version != ProtocolVersion::V1 {
                        return Err(acp_internal(
                            "The ACP agent selected an unsupported protocol version.",
                        ));
                    }

                    // 2. One session, rooted where the parent placed the agent.
                    let created = acp_request(
                        connection
                            .send_request(NewSessionRequest::new(session_cwd))
                            .block_task(),
                        deadline,
                        cancelled,
                        &agent_gone,
                    )
                    .await?;
                    let _ = live_session.set(created.session_id.to_string());

                    // 3. The requested model must be offered and confirmed.
                    select_acp_model(
                        &connection,
                        created.session_id.clone(),
                        created.config_options.as_deref().unwrap_or(&[]),
                        &legacy,
                        model,
                        deadline,
                        cancelled,
                        &agent_gone,
                    )
                    .await?;

                    // 4. Exactly one prompt turn, polled so cancellation, the
                    // deadline, denied tool use and a dead agent all stop it.
                    let mut turn = std::pin::pin!(connection
                        .send_request(PromptRequest::new(
                            created.session_id.clone(),
                            vec![ContentBlock::Text(TextContent::new(prompt))],
                        ))
                        .block_task());
                    let stop = loop {
                        if tool_denied.load(std::sync::atomic::Ordering::SeqCst) {
                            break TurnStop::Tool;
                        }
                        if approval_denied.load(std::sync::atomic::Ordering::SeqCst) {
                            break TurnStop::Approval;
                        }
                        if cancelled() {
                            break TurnStop::Cancelled;
                        }
                        if agent_gone.load(std::sync::atomic::Ordering::SeqCst) {
                            break TurnStop::Gone;
                        }
                        if Instant::now() >= deadline {
                            break TurnStop::Deadline;
                        }
                        match tokio::time::timeout(POLL, &mut turn).await {
                            Ok(Ok(response)) => {
                                use agent_client_protocol::v1::schema::StopReason;
                                match response.stop_reason {
                                    StopReason::EndTurn | StopReason::Refusal => {
                                        let collected = text
                                            .lock()
                                            .map(|collected| collected.clone())
                                            .unwrap_or_default();
                                        if collected.trim().is_empty() {
                                            return Err(acp_internal(
                                                "The model returned no text.",
                                            ));
                                        }
                                        return Ok(collected);
                                    }
                                    StopReason::MaxTokens => {
                                        return Err(acp_internal(
                                            "The model response was truncated at the token limit.",
                                        ));
                                    }
                                    StopReason::MaxTurnRequests => {
                                        return Err(acp_internal(
                                            "The agent reached its request limit.",
                                        ));
                                    }
                                    _ => return Err(acp_internal(CANCELLED)),
                                }
                            }
                            Ok(Err(err)) => {
                                return Err(acp_internal(acp_error(err)));
                            }
                            Err(_) => continue,
                        }
                    };
                    // Fail-closed stop: cancel the turn so the agent can settle,
                    // then report the denial. A gone agent needs no cancellation.
                    if !matches!(stop, TurnStop::Gone) {
                        let _ = connection
                            .send_notification(CancelNotification::new(created.session_id.clone()));
                        tokio::time::sleep(CANCEL_SETTLE).await;
                    }
                    Err(acp_internal(acp_stop_message(stop)))
                }
            }),
        )
    };

    // Teardown: the connection already closed the agent's stdin when it shut
    // down; give it a bounded moment to exit, then kill and reap it.
    let exited = wait_for_exit(&mut child, TEARDOWN);
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
    }
    outcome.map_err(acp_error)
}

#[cfg(test)]
mod tests {
    use super::turn;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    const MODEL: &str = "fixture-model";
    const PROMPT: &str = "Answer with the fixture text.";
    const ANSWER: &str = "Fixture answer. Second part.";

    /// Scripted agent subprocesses: one JSON-RPC/ACP fixture speaks both
    /// protocols on demand. It receives the requested model and prompt
    /// through the environment and proves the bridge sent them unchanged.
    const FIXTURE: &str = r#"
import json
import os
import select
import sys
import time

MODE = sys.argv[1]
MODEL = os.environ.get("BRIDGE_FIXTURE_MODEL", "fixture-model")
PROMPT = os.environ.get("BRIDGE_FIXTURE_PROMPT", "fixture prompt")
OUT = os.environ.get("BRIDGE_FIXTURE_DIR", ".")

with open(os.path.join(OUT, "pid"), "w") as handle:
    handle.write(str(os.getpid()))


def send(message):
    # The ACP SDK requires the "jsonrpc": "2.0" member on every message.
    message = {"jsonrpc": "2.0", **message}
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def reply(request_id, result):
    send({"id": request_id, "result": result})


def mark(name, content="1"):
    with open(os.path.join(OUT, name), "w") as handle:
        handle.write(content)


def receive():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def drain():
    for _ in sys.stdin:
        pass


def codex_handshake():
    message = receive()
    assert message.get("method") == "initialize", message
    assert message.get("params", {}).get("clientInfo", {}).get("name"), message
    reply(message["id"], {
        "userAgent": "codex-app-server-fixture",
        "codexHome": "/codex-home",
        "platformFamily": "unix",
        "platformOs": "linux",
    })
    message = receive()
    assert message.get("method") == "initialized", message


def codex_models():
    message = receive()
    assert message.get("method") == "model/list", message
    if MODE == "codex-pagination":
        reply(message["id"], {
            "data": [{"id": "other", "model": "other-model"}],
            "nextCursor": "page-2",
        })
        message = receive()
        assert message.get("method") == "model/list", message
        assert message.get("params", {}).get("cursor") == "page-2", message
        reply(message["id"], {
            "data": [{"id": "wanted", "model": MODEL}],
            "nextCursor": None,
        })
    elif MODE == "codex-model-missing":
        reply(message["id"], {
            "data": [{"id": "other", "model": "other-model"}],
            "nextCursor": None,
        })
        follow = receive()
        if follow.get("method") == "thread/start":
            mark("thread-started")
        drain()
        sys.exit(0)
    else:
        reply(message["id"], {
            "data": [{"id": "wanted", "model": MODEL}],
            "nextCursor": None,
        })


def codex_thread():
    message = receive()
    assert message.get("method") == "thread/start", message
    params = message.get("params", {})
    assert params.get("model") == MODEL, params
    assert params.get("approvalPolicy") == "never", params
    assert params.get("ephemeral") is True, params
    applied = "other-model" if MODE == "codex-echo-mismatch" else MODEL
    reply(message["id"], {"thread": {"id": "thr_1"}, "model": applied})


def codex_turn():
    message = receive()
    assert message.get("method") == "turn/start", message
    params = message.get("params", {})
    assert params.get("threadId") == "thr_1", params
    assert params.get("input") == [{"type": "text", "text": PROMPT}], params
    assert params.get("sandboxPolicy") == {
        "type": "externalSandbox",
        "networkAccess": "enabled",
    }, params
    reply(message["id"], {"turn": {"id": "turn_1", "status": "inProgress"}})


def codex_interrupt_ack(limit=10.0):
    """Wait for turn/interrupt, acknowledge it, and report whether it arrived."""
    end = time.monotonic() + limit
    while True:
        remaining = end - time.monotonic()
        if remaining <= 0:
            return False
        ready, _, _ = select.select([sys.stdin], [], [], remaining)
        if not ready:
            return False
        line = sys.stdin.readline()
        if not line:
            return False
        message = json.loads(line)
        if message.get("method") == "turn/interrupt":
            mark("interrupted")
            send({
                "method": "turn/completed",
                "params": {
                    "threadId": "thr_1",
                    "turn": {"id": "turn_1", "status": "interrupted"},
                },
            })
            return True


def codex_answer():
    send({
        "method": "item/started",
        "params": {
            "threadId": "thr_1",
            "turnId": "turn_1",
            "item": {"id": "reason_1", "type": "reasoning"},
        },
    })
    send({
        "method": "item/completed",
        "params": {
            "threadId": "thr_1",
            "turnId": "turn_1",
            "item": {"id": "reason_1", "type": "reasoning", "summary": ["thinking"]},
        },
    })
    send({
        "method": "item/started",
        "params": {
            "threadId": "thr_1",
            "turnId": "turn_1",
            "item": {"id": "msg_1", "type": "agentMessage"},
        },
    })
    send({
        "method": "item/completed",
        "params": {
            "threadId": "thr_1",
            "turnId": "turn_1",
            "item": {"id": "msg_1", "type": "agentMessage", "text": "Fixture answer. "},
        },
    })
    send({
        "method": "item/completed",
        "params": {
            "threadId": "thr_1",
            "turnId": "turn_1",
            "item": {"id": "msg_2", "type": "agentMessage", "text": "Second part."},
        },
    })
    send({
        "method": "turn/completed",
        "params": {"threadId": "thr_1", "turn": {"id": "turn_1", "status": "completed"}},
    })


if MODE.startswith("codex"):
    codex_handshake()
    if MODE == "codex-unsupported":
        message = receive()
        assert message.get("method") == "thread/start", message
        send({"id": message["id"], "error": {"code": -32601, "message": "Method not found"}})
        drain()
        sys.exit(0)
    codex_models()
    codex_thread()
    if MODE == "codex-echo-mismatch":
        drain()
        sys.exit(0)
    codex_turn()
    if MODE in ("codex-ok", "codex-pagination"):
        codex_answer()
        drain()
    elif MODE == "codex-empty":
        send({
            "method": "item/completed",
            "params": {
                "threadId": "thr_1",
                "turnId": "turn_1",
                "item": {"id": "msg_1", "type": "agentMessage", "text": ""},
            },
        })
        send({
            "method": "turn/completed",
            "params": {"threadId": "thr_1", "turn": {"id": "turn_1", "status": "completed"}},
        })
        drain()
    elif MODE == "codex-tool":
        send({
            "method": "item/started",
            "params": {
                "threadId": "thr_1",
                "turnId": "turn_1",
                "item": {"id": "cmd_1", "type": "commandExecution"},
            },
        })
        codex_interrupt_ack()
        drain()
    elif MODE == "codex-approval":
        send({
            "id": 900,
            "method": "item/permissions/requestApproval",
            "params": {"threadId": "thr_1", "turnId": "turn_1"},
        })
        while True:
            message = receive()
            if message.get("id") == 900:
                mark("approval-response", json.dumps(message))
            if message.get("method") == "turn/interrupt":
                mark("interrupted")
                send({
                    "method": "turn/completed",
                    "params": {
                        "threadId": "thr_1",
                        "turn": {"id": "turn_1", "status": "interrupted"},
                    },
                })
                break
        drain()
    elif MODE == "codex-failed":
        send({
            "method": "turn/completed",
            "params": {
                "threadId": "thr_1",
                "turn": {
                    "id": "turn_1",
                    "status": "failed",
                    "error": {"message": "upstream said: " + "x" * 400 + "PROVIDERTAIL"},
                },
            },
        })
        drain()
    elif MODE == "codex-hang":
        time.sleep(120)
    elif MODE == "codex-cancel":
        mark("turn-started")
        if not codex_interrupt_ack():
            sys.exit(4)
        drain()
    elif MODE == "codex-closed":
        sys.exit(0)
    sys.exit(0)

MODEL_OPTION = {
    "id": "model",
    "name": "Model",
    "category": "model",
    "type": "select",
    "currentValue": "default-model",
    "options": [
        {"value": "default-model", "name": "Default model"},
        {"value": MODEL, "name": "Requested model"},
    ],
}


def acp_initialize():
    message = receive()
    assert message.get("method") == "initialize", message
    params = message.get("params", {})
    assert params.get("clientInfo", {}).get("name"), message
    assert params.get("clientCapabilities", {}).get("terminal") is not True, message
    version = 2 if MODE == "acp-version" else 1
    reply(message["id"], {
        "protocolVersion": version,
        "agentCapabilities": {"loadSession": False},
        "agentInfo": {"name": "fixture-agent", "version": "1.0"},
        "authMethods": [],
    })


def acp_session():
    message = receive()
    assert message.get("method") == "session/new", message
    assert os.path.isabs(message.get("params", {}).get("cwd", "")), message
    if MODE == "acp-no-catalog":
        reply(message["id"], {"sessionId": "sess_1"})
        drain()
        sys.exit(0)
    if MODE == "acp-legacy":
        reply(message["id"], {
            "sessionId": "sess_1",
            "models": {
                "currentModelId": MODEL,
                "availableModels": [{"modelId": MODEL, "name": "Requested model"}],
            },
        })
        return
    option = MODEL_OPTION
    if MODE == "acp-model-missing":
        option = {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "default-model",
            "options": [{"value": "default-model", "name": "Default model"}],
        }
    reply(message["id"], {"sessionId": "sess_1", "configOptions": [option]})


def acp_select():
    if MODE == "acp-legacy":
        message = receive()
        assert message.get("method") == "session/set_model", message
        params = message.get("params", {})
        assert params.get("modelId") == MODEL, params
        reply(message["id"], {"models": {"currentModelId": MODEL}})
        return
    message = receive()
    assert message.get("method") == "session/set_config_option", message
    params = message.get("params", {})
    assert params.get("configId") == "model", params
    assert params.get("value") == MODEL, params
    confirmed = json.loads(json.dumps(MODEL_OPTION))
    confirmed["currentValue"] = MODEL
    reply(message["id"], {"configOptions": [confirmed]})


def acp_prompt():
    message = receive()
    assert message.get("method") == "session/prompt", message
    params = message.get("params", {})
    assert params.get("sessionId") == "sess_1", params
    prompt = params.get("prompt", [])
    assert len(prompt) == 1 and prompt[0].get("type") == "text", params
    assert prompt[0].get("text") == PROMPT, params
    return message["id"]


def acp_wait_cancel(prompt_id, limit=10.0):
    """Wait for session/cancel and answer the prompt with the cancelled reason."""
    end = time.monotonic() + limit
    while True:
        remaining = end - time.monotonic()
        if remaining <= 0:
            return False
        ready, _, _ = select.select([sys.stdin], [], [], remaining)
        if not ready:
            return False
        line = sys.stdin.readline()
        if not line:
            return False
        message = json.loads(line)
        if message.get("method") == "session/cancel":
            mark("cancelled")
            reply(prompt_id, {"stopReason": "cancelled"})
            return True


if MODE.startswith("acp"):
    acp_initialize()
    acp_session()
    if MODE == "acp-model-missing":
        follow = receive()
        mark("set-config", str(follow.get("method", "")))
        drain()
        sys.exit(0)
    acp_select()
    if MODE == "acp-exit":
        sys.exit(0)
    prompt_id = acp_prompt()
    if MODE in ("acp-ok", "acp-legacy"):
        mark("turn-started")
        send({
            "method": "session/update",
            "params": {
                "sessionId": "sess_1",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": "thinking"},
                },
            },
        })
        send({
            "method": "session/update",
            "params": {"sessionId": "sess_1", "update": {"sessionUpdate": "plan", "entries": []}},
        })
        for chunk in ("Fixture answer. ", "Second part."):
            send({
                "method": "session/update",
                "params": {
                    "sessionId": "sess_1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": chunk},
                    },
                },
            })
        reply(prompt_id, {"stopReason": "end_turn"})
        drain()
    elif MODE == "acp-tool":
        mark("turn-started")
        send({
            "method": "session/update",
            "params": {
                "sessionId": "sess_1",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call_1",
                    "title": "Run a command",
                    "kind": "execute",
                    "status": "pending",
                },
            },
        })
        if not acp_wait_cancel(prompt_id):
            sys.exit(4)
        drain()
    elif MODE == "acp-permission":
        mark("turn-started")
        send({
            "id": 900,
            "method": "session/request_permission",
            "params": {
                "sessionId": "sess_1",
                "toolCall": {"toolCallId": "call_1", "kind": "execute", "status": "pending"},
                "options": [
                    {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"},
                ],
            },
        })
        while True:
            message = receive()
            if message.get("id") == 900:
                mark("permission-outcome", json.dumps(message.get("result") or {}))
            if message.get("method") == "session/cancel":
                mark("cancelled")
                reply(prompt_id, {"stopReason": "cancelled"})
                break
        drain()
    elif MODE == "acp-hang":
        mark("turn-started")
        time.sleep(120)
    elif MODE == "acp-cancel":
        mark("turn-started")
        if not acp_wait_cancel(prompt_id):
            sys.exit(4)
        drain()
    sys.exit(0)
"#;

    fn fixture_dir(name: &str) -> PathBuf {
        let dir = crate::types::scratch_root()
            .join("experiments-bridges")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        std::fs::write(dir.join("fixture.py"), FIXTURE).expect("write fixture script");
        dir
    }

    fn fixture_command(dir: &Path, mode: &str) -> Command {
        let mut command = Command::new("/usr/bin/python3");
        command
            .arg(dir.join("fixture.py"))
            .arg(mode)
            .env("BRIDGE_FIXTURE_MODEL", MODEL)
            .env("BRIDGE_FIXTURE_PROMPT", PROMPT)
            .env("BRIDGE_FIXTURE_DIR", dir);
        command
    }

    fn run(
        dir: &Path,
        mode: &str,
        protocol: &str,
        seconds: u32,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<String, String> {
        turn(
            fixture_command(dir, mode),
            protocol,
            MODEL,
            PROMPT,
            seconds,
            cancelled,
        )
    }

    fn marker(dir: &Path, name: &str) -> Option<String> {
        std::fs::read_to_string(dir.join(name)).ok()
    }

    fn wait_for_marker(dir: &Path, name: &str, limit: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            if dir.join(name).exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    }

    /// True once the fixture process is fully gone (killed and reaped).
    #[cfg(target_os = "linux")]
    fn process_gone(dir: &Path) -> bool {
        let pid = marker(dir, "pid").expect("fixture pid file");
        !Path::new(&format!("/proc/{}", pid.trim())).exists()
    }

    #[test]
    fn codex_returns_only_the_final_text() {
        let dir = fixture_dir("codex-ok");
        let result = run(&dir, "codex-ok", "codex", 30, &mut || false);
        assert_eq!(result.expect("a completed turn"), ANSWER);
    }

    #[test]
    fn codex_walks_the_model_catalog_pages() {
        let dir = fixture_dir("codex-pagination");
        let result = run(&dir, "codex-pagination", "codex", 30, &mut || false);
        assert_eq!(result.expect("a completed turn"), ANSWER);
    }

    #[test]
    fn codex_denies_tool_use() {
        let dir = fixture_dir("codex-tool");
        let error = run(&dir, "codex-tool", "codex", 30, &mut || false)
            .expect_err("tool use must fail the turn");
        assert!(error.contains("tool"), "{error}");
        assert!(
            wait_for_marker(&dir, "interrupted", TEST_WAIT),
            "the bridge must interrupt the turn it denies"
        );
    }

    #[test]
    fn codex_denies_client_requests() {
        let dir = fixture_dir("codex-approval");
        let error = run(&dir, "codex-approval", "codex", 30, &mut || false)
            .expect_err("an approval request must fail the turn");
        assert!(!error.is_empty());
        let response =
            marker(&dir, "approval-response").expect("the bridge must answer server requests");
        assert!(response.contains("error"), "{response}");
        assert!(
            wait_for_marker(&dir, "interrupted", TEST_WAIT),
            "the bridge must interrupt the turn it denies"
        );
    }

    #[test]
    fn codex_rejects_a_model_it_does_not_offer() {
        let dir = fixture_dir("codex-model-missing");
        let error = run(&dir, "codex-model-missing", "codex", 30, &mut || false)
            .expect_err("an unoffered model must fail the turn");
        assert!(error.contains(MODEL) || error.contains("model"), "{error}");
        assert!(
            !dir.join("thread-started").exists(),
            "a model mismatch must stop before thread/start"
        );
    }

    #[test]
    fn codex_rejects_a_model_echo_mismatch() {
        let dir = fixture_dir("codex-echo-mismatch");
        let error = run(&dir, "codex-echo-mismatch", "codex", 30, &mut || false)
            .expect_err("an applied model mismatch must fail the turn");
        assert!(error.contains("model"), "{error}");
    }

    #[test]
    fn codex_reports_an_unsupported_method_cleanly() {
        let dir = fixture_dir("codex-unsupported");
        let error = run(&dir, "codex-unsupported", "codex", 30, &mut || false)
            .expect_err("an unsupported method must fail the turn");
        assert!(
            error.contains("app-server") || error.contains("Method not found"),
            "{error}"
        );
    }

    #[test]
    fn codex_never_quotes_a_provider_body() {
        let dir = fixture_dir("codex-failed");
        let error = run(&dir, "codex-failed", "codex", 30, &mut || false)
            .expect_err("a failed turn must fail the bridge");
        assert!(!error.contains("PROVIDERTAIL"), "{error}");
        assert!(error.len() < 500, "unbounded error detail: {error}");
    }

    #[test]
    fn codex_rejects_an_empty_answer() {
        let dir = fixture_dir("codex-empty");
        let error = run(&dir, "codex-empty", "codex", 30, &mut || false)
            .expect_err("an empty answer must fail the turn");
        assert!(error.contains("text"), "{error}");
    }

    #[test]
    fn codex_deadline_kills_a_hung_app_server() {
        let dir = fixture_dir("codex-hang");
        let started = Instant::now();
        let error = run(&dir, "codex-hang", "codex", 1, &mut || false)
            .expect_err("a hung app-server must time out");
        assert!(
            error.contains("timed out") || error.contains("deadline"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(15));
        #[cfg(target_os = "linux")]
        assert!(
            process_gone(&dir),
            "the hung app-server must be killed and reaped"
        );
    }

    #[test]
    fn codex_detects_a_closed_connection() {
        let dir = fixture_dir("codex-closed");
        let started = Instant::now();
        let error = run(&dir, "codex-closed", "codex", 30, &mut || false)
            .expect_err("a closed connection must fail the turn");
        assert!(!error.is_empty());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn codex_cancellation_interrupts_the_turn() {
        let dir = fixture_dir("codex-cancel");
        let started = Instant::now();
        // Cancel only after the fixture confirms the turn started, so the
        // bridge has a turn to interrupt.
        let result = run(&dir, "codex-cancel", "codex", 30, &mut || {
            dir.join("turn-started").exists()
        });
        let error = result.expect_err("a cancelled turn must fail");
        assert!(error.contains("cancelled"), "{error}");
        assert!(
            wait_for_marker(&dir, "interrupted", TEST_WAIT),
            "cancellation must interrupt the turn"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn acp_returns_only_the_final_text() {
        let dir = fixture_dir("acp-ok");
        let result = run(&dir, "acp-ok", "acp", 30, &mut || false);
        assert_eq!(result.expect("a completed turn"), ANSWER);
    }

    #[test]
    fn acp_supports_legacy_model_selection() {
        let dir = fixture_dir("acp-legacy");
        let result = run(&dir, "acp-legacy", "acp", 30, &mut || false);
        assert_eq!(result.expect("a completed turn"), ANSWER);
    }

    #[test]
    fn acp_denies_tool_calls() {
        let dir = fixture_dir("acp-tool");
        let error = run(&dir, "acp-tool", "acp", 30, &mut || false)
            .expect_err("a tool call must fail the turn");
        assert!(error.contains("tool"), "{error}");
        assert!(
            wait_for_marker(&dir, "cancelled", TEST_WAIT),
            "the bridge must cancel the turn it denies"
        );
    }

    #[test]
    fn acp_denies_permission_requests() {
        let dir = fixture_dir("acp-permission");
        let error = run(&dir, "acp-permission", "acp", 30, &mut || false)
            .expect_err("a permission request must fail the turn");
        assert!(!error.is_empty());
        let outcome =
            marker(&dir, "permission-outcome").expect("the bridge must answer permission requests");
        assert!(outcome.contains("cancelled"), "{outcome}");
        assert!(
            wait_for_marker(&dir, "cancelled", TEST_WAIT),
            "the bridge must cancel the turn it denies"
        );
    }

    #[test]
    fn acp_rejects_a_model_it_does_not_offer() {
        let dir = fixture_dir("acp-model-missing");
        let error = run(&dir, "acp-model-missing", "acp", 30, &mut || false)
            .expect_err("an unoffered model must fail the turn");
        assert!(error.contains("model") || error.contains(MODEL), "{error}");
        assert!(
            !dir.join("set-config").exists(),
            "a model mismatch must stop before session/set_config_option"
        );
    }

    #[test]
    fn acp_rejects_a_missing_model_catalog() {
        let dir = fixture_dir("acp-no-catalog");
        let error = run(&dir, "acp-no-catalog", "acp", 30, &mut || false)
            .expect_err("a missing model catalog must fail the turn");
        assert!(
            error.contains("model") || error.contains("catalog"),
            "{error}"
        );
    }

    #[test]
    fn acp_rejects_an_unsupported_protocol_version() {
        let dir = fixture_dir("acp-version");
        let error = run(&dir, "acp-version", "acp", 30, &mut || false)
            .expect_err("a foreign protocol version must fail the turn");
        assert!(
            error.contains("version") || error.contains("protocol"),
            "{error}"
        );
    }

    #[test]
    fn acp_detects_an_agent_exit() {
        let dir = fixture_dir("acp-exit");
        let started = Instant::now();
        let error = run(&dir, "acp-exit", "acp", 30, &mut || false)
            .expect_err("an agent that exits mid-turn must fail the turn");
        assert!(!error.is_empty());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn acp_deadline_kills_a_hung_agent() {
        let dir = fixture_dir("acp-hang");
        let started = Instant::now();
        let error =
            run(&dir, "acp-hang", "acp", 1, &mut || false).expect_err("a hung agent must time out");
        assert!(
            error.contains("timed out") || error.contains("deadline"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(15));
        #[cfg(target_os = "linux")]
        assert!(
            process_gone(&dir),
            "the hung agent must be killed and reaped"
        );
    }

    #[test]
    fn acp_cancellation_cancels_the_turn() {
        let dir = fixture_dir("acp-cancel");
        let started = Instant::now();
        let result = run(&dir, "acp-cancel", "acp", 30, &mut || {
            dir.join("turn-started").exists()
        });
        let error = result.expect_err("a cancelled turn must fail");
        assert!(error.contains("cancelled"), "{error}");
        assert!(
            wait_for_marker(&dir, "cancelled", TEST_WAIT),
            "cancellation must reach the agent"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn bridge_rejects_unknown_protocols_and_empty_inputs() {
        let result = turn(
            Command::new("/bin/true"),
            "nope",
            MODEL,
            PROMPT,
            5,
            &mut || false,
        );
        assert!(result.is_err());
        let result = turn(
            Command::new("/bin/true"),
            "codex",
            " ",
            PROMPT,
            5,
            &mut || false,
        );
        assert!(result.is_err());
        let result = turn(Command::new("/bin/true"), "acp", MODEL, "", 5, &mut || {
            false
        });
        assert!(result.is_err());
        let result = turn(
            Command::new("/bin/true"),
            "codex",
            MODEL,
            PROMPT,
            0,
            &mut || false,
        );
        assert!(result.is_err());
    }

    #[test]
    fn bridge_honours_pre_cancellation() {
        let dir = fixture_dir("pre-cancelled");
        let started = Instant::now();
        let result = turn(
            fixture_command(&dir, "codex-ok"),
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || true,
        );
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(
            !dir.join("pid").exists(),
            "a pre-cancelled turn must not spawn the agent"
        );
    }
}
