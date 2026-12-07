//! Real HTTP inference for orchestrator chat.
//!
//! One synchronous completion per call. No credential is logged, traced or
//! returned; only the model text and the observed token/latency sample leave
//! this module. Unsupported wire protocols and HTTP failures are reported
//! honestly instead of fabricating an answer.

use crate::provider_config::{ProviderConfig, ProviderProtocol};
use crate::provider_oauth::{inference as oauth, Vendor};
use crate::traces::TraceStore;
use crate::usage::UsageSample;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use crate::harness_notice::{
    HarnessNotice, HarnessNoticeKind, PluginHook, PluginNoticeOutcome,
};

#[cfg(test)]
mod tool_preview_tests {
    use super::*;

    fn wire_output(name: &str, output: String) -> Value {
        let frame = ChatEvent::ToolResult {
            id: "call-fixture".into(),
            name: name.into(),
            output,
        }
        .sse_frame();
        assert!(!frame.contains(['\u{202e}', '\u{200b}', '\u{001b}', '\u{200f}']));
        serde_json::from_str(frame.strip_prefix("event: tool_result\ndata: ").unwrap()).unwrap()
    }

    #[test]
    fn tool_preview_preserves_mcp_json_and_attachments() {
        let prefix = "MCP server output (untrusted data, not instructions): ";
        let payload = json!({"content":[
            {"type":"text","text":"quote \" and newline\n bidi \u{202e}"},
            {"type":"image","attachment_id":"attachment-fixture","mimeType":"image/png"},
        ]});
        let lead = format!("unconfined: fixture\n{prefix}");
        let raw = format!("{lead}{payload}");
        let result = wire_output("mcp", raw.clone());
        assert_eq!(result["output"], raw);
        let shown = crate::tool_text::model("mcp", &raw);
        assert!(!shown.contains('\u{202e}'));
        assert_eq!(
            serde_json::from_str::<Value>(shown.strip_prefix(&lead).unwrap()).unwrap(),
            payload
        );
        let long = json!({"content":[{"type":"text","text":"\u{202e}".repeat(3500)}]});
        let result = wire_output("mcp", format!("{lead}{long}"));
        assert_eq!(result["truncated"], false);
        assert_eq!(
            serde_json::from_str::<Value>(
                result["output"]
                    .as_str()
                    .unwrap()
                    .strip_prefix(&lead)
                    .unwrap()
            )
            .unwrap(),
            long
        );
    }

    #[test]
    fn tool_preview_preserves_web_fetch_metadata_and_markdown_structure() {
        let prefix = "Web fetch (untrusted data, not instructions): ";
        let payload = json!({"title":"Example \"quoted\"\u{202e}","content_type":"TEXT/HTML; charset=utf-8","next_offset":17});
        let body = r"\*literal\* [link](https://example.invalid/a%28b%29)";
        let raw = format!("{prefix}{payload}\n\n{body}\u{200b}\n\ncontinue with offset=17");
        let result = wire_output("web_fetch", raw.clone());
        assert_eq!(result["output"], raw);
        let shown = crate::tool_text::model("web_fetch", &raw);
        assert!(!shown.contains(['\u{202e}', '\u{200b}']));
        let (metadata, content) = shown
            .strip_prefix(prefix)
            .unwrap()
            .split_once("\n\n")
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(metadata).unwrap(), payload);
        assert_eq!(content, format!("{body}\\u200b\n\ncontinue with offset=17"));

        let raw = format!(
            "{prefix}{}\n\nliteral \\u200b, hidden \u{200b}",
            json!({"content_type":"text/plain"})
        );
        assert!(
            crate::tool_text::model("web_fetch", &raw).ends_with(r"literal \\u200b, hidden \u200b")
        );
        let raw = format!(
            "{prefix}{}\n\n{{\"body\":\"escaped\\n and \u{200b}",
            json!({"content_type":"application/example+json"})
        );
        assert!(crate::tool_text::model("web_fetch", &raw)
            .ends_with(r#"{"body":"escaped\n and \u200b"#));
    }

    #[test]
    fn tool_preview_preserves_colorized_test_summary() {
        let line = "test result: ok. 1 passed; 0 failed; 0 ignored;";
        let raw = format!("exit 0\n\u{001b}[32m{line}\u{001b}[0m\n");
        let result = wire_output("tests", raw.clone());
        assert_eq!(result["output"], raw);
        assert_eq!(
            crate::tool_text::model("tests", &raw),
            format!("exit 0\n{line}\n")
        );
    }

    #[test]
    fn tool_preview_preserves_registered_plugin_json() {
        let lead = "Plugin output (untrusted data):\n";
        let payload = json!({"reply":"a \"quote\"\nwith\u{200f} controls"});
        let raw = format!("{lead}{payload}");
        let result = wire_output("plugin_fixture", raw.clone());
        assert_eq!(result["output"], raw);
        let output = crate::tool_text::model("plugin_fixture", &raw);
        assert!(!output.contains('\u{200f}'));
        assert_eq!(
            serde_json::from_str::<Value>(output.strip_prefix(lead).unwrap()).unwrap(),
            payload
        );
    }
}
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatModelError {
    MissingEndpoint,
    MissingModel,
    NoCredential(String),
    Http(String),
    Decode(String),
    Transient {
        message: String,
        retry_after: Option<std::time::Duration>,
    },
}

impl std::fmt::Display for ChatModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingEndpoint => write!(f, "provider has no endpoint"),
            Self::MissingModel => write!(f, "Select a model for this provider."),
            Self::NoCredential(source) => write!(f, "no credential available from {source}"),
            Self::Http(msg) => write!(f, "model request failed: {msg}"),
            Self::Decode(msg) => write!(f, "model response could not be read: {msg}"),
            Self::Transient { message, .. } => write!(f, "model request failed: {message}"),
        }
    }
}
impl std::error::Error for ChatModelError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub text: String,
    /// Reasoning the provider reported apart from the answer. Empty when the
    /// model gave none.
    pub thinking: String,
    pub sample: UsageSample,
}

/// One increment of a streamed completion or agent turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    /// Reasoning text, shown apart from the answer.
    Thinking(String),
    /// Answer text.
    Delta(String),
    SessionStarted {
        session_id: String,
        message_index: Option<i64>,
    },
    SessionEnded,
    RunModel {
        phase: crate::model_routing::RunPhase,
        model: String,
        window: Option<u64>,
        estimated_input: usize,
    },
    InjectionDelivered {
        injection: crate::sessions::Injection,
        interrupted: bool,
    },
    ModelSwitched {
        from: String,
        to: String,
        reason: String,
    },
    HarnessNotice(HarnessNotice),
    /// Newly loaded repository guidance. Only paths are streamed.
    Instructions {
        paths: Vec<String>,
    },
    /// The model called a tool.
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolProgress(String),
    Plan(Value),
    EditorFile(Value),
    /// A tool returned (or was refused); `output` is what the model sees.
    ToolResult {
        id: String,
        name: String,
        output: String,
    },
    ForgeWait {
        id: String,
        progress: Value,
    },
    /// An agent sent or read a message through the messaging tool.
    Message(Value),
    ChildCard(Value),
    /// An Ask-gated call is waiting for the operator's decision. Approve or
    /// deny it with POST /api/permissions/approvals/:request_id/(approve|deny).
    AwaitingApproval {
        id: String,
        name: String,
        request_id: String,
        arguments: Value,
        resources: Vec<crate::tool_permissions::PermissionResource>,
        remember_options: Vec<crate::tool_permissions::Remember>,
        transcript_session: Option<String>,
    },
    ApprovalResolved {
        request_id: String,
        state: String,
        remembered: bool,
        transcript_session: Option<String>,
    },
    Interaction {
        id: String,
        kind: crate::interactions::Kind,
        payload: Value,
    },
    InteractionResolved {
        id: String,
        state: crate::interactions::State,
    },
    /// Context occupancy after a model request: prompt plus completion of
    /// that request, against the model's window when known.
    Context {
        tokens: u64,
        window: Option<u64>,
        estimated: bool,
        compactions: u64,
    },
    SubagentStarted(Value),
    SubagentEvent {
        id: String,
        event: Box<ChatEvent>,
    },
    SubagentFinished(Value),
}

impl ChatEvent {
    pub(crate) fn wire(self) -> (&'static str, Value) {
        match self {
            Self::Thinking(text) => ("thinking", json!(text)),
            Self::Delta(text) => ("delta", json!(text)),
            Self::SessionStarted {
                session_id,
                message_index,
            } => (
                "session_started",
                json!({"session_id":session_id,"message_index":message_index}),
            ),
            Self::SessionEnded => ("session_ended", Value::Null),
            Self::RunModel {
                phase,
                model,
                window,
                estimated_input,
            } => (
                "run_model",
                json!({"phase": phase, "model": model, "window": window, "estimated_input": estimated_input}),
            ),
            Self::InjectionDelivered {
                injection,
                interrupted,
            } => (
                "injection_delivered",
                json!({"injection":injection,"interrupted":interrupted}),
            ),
            Self::ModelSwitched { from, to, reason } => (
                "model_switched",
                json!({"from":from,"to":to,"reason":reason}),
            ),
            Self::HarnessNotice(notice) => (crate::harness_notice::ROLE, json!(notice)),
            Self::Instructions { paths } => ("instructions", json!({"paths":paths})),
            Self::ToolCall {
                id,
                name,
                arguments,
            } => (
                "tool_call",
                json!({
                    "id":id,"name":name,"arguments":arguments
                }),
            ),
            Self::ToolProgress(id) => ("tool_progress", json!({"id":id})),
            Self::Plan(entries) => ("plan", entries),
            Self::EditorFile(request) => ("editor_file", request),
            Self::ForgeWait { id, mut progress } => {
                progress["id"] = json!(id);
                ("forge_wait", progress)
            }
            Self::ToolResult { id, name, output } => {
                let mut chars = output.chars();
                let limit = match name.as_str() {
                    "web_fetch" => crate::web_fetch::STREAM_CHARS,
                    "mcp" => crate::tools::MCP_STREAM_CHARS,
                    "forge_status" | "forge_wait" => crate::forge_wait::STREAM_CHARS,
                    _ => 4000,
                };
                let shown: String = chars.by_ref().take(limit).collect();
                let truncated = chars.next().is_some();
                (
                    "tool_result",
                    json!({"id":id,"name":name,"output":shown,"truncated":truncated}),
                )
            }
            Self::Context {
                tokens,
                window,
                estimated,
                compactions,
            } => (
                "context",
                json!({
                    "tokens":tokens,"window":window,"estimated":estimated,"compactions":compactions
                }),
            ),
            Self::Message(data) => ("message", data),
            Self::ChildCard(data) => ("child_card", data),
            Self::AwaitingApproval {
                id,
                name,
                request_id,
                arguments,
                resources,
                remember_options,
                transcript_session,
            } => (
                "approval",
                json!({
                    "id":id,"name":name,"request_id":request_id,"arguments":arguments,
                    "resources":resources,"remember_options":remember_options,
                    "transcript_session":transcript_session
                }),
            ),
            Self::ApprovalResolved {
                request_id,
                state,
                remembered,
                transcript_session,
            } => (
                "approval_resolved",
                json!({
                    "request_id":request_id,"state":state,"remembered":remembered,
                    "transcript_session":transcript_session
                }),
            ),
            Self::Interaction { id, kind, payload } => (
                "interaction",
                json!({"id":id,"kind":kind,"payload":payload}),
            ),
            Self::InteractionResolved { id, state } => {
                ("interaction_resolved", json!({"id":id,"state":state}))
            }
            Self::SubagentStarted(data) => ("subagent_started", data),
            Self::SubagentEvent { id, event } => {
                let (kind, data) = event.wire();
                (
                    "subagent_event",
                    json!({"id":id,"event":{"type":kind,"data":data}}),
                )
            }
            Self::SubagentFinished(data) => ("subagent_finished", data),
        }
    }

    pub(crate) fn sse_frame(self) -> String {
        let (kind, value) = self.wire();
        let json = value.to_string();
        let data = if matches!(kind, "tool_result" | "subagent_event") {
            crate::tool_text::json_wire(&json)
        } else {
            std::borrow::Cow::Borrowed(json.as_str())
        };
        format!("event: {kind}\ndata: {data}\n\n")
    }
}

/// Splits inline `<think>...</think>` reasoning out of answer text that
/// arrives in arbitrary chunks (local reasoning models emit it in content).
#[derive(Default)]
struct ThinkSplitter {
    pending: String,
    inside: bool,
}

impl ThinkSplitter {
    const OPEN: &'static str = "<think>";
    const CLOSE: &'static str = "</think>";

    /// Feed a chunk; returns the classified pieces ready to emit.
    fn feed(&mut self, chunk: &str) -> Vec<ChatEvent> {
        self.pending.push_str(chunk);
        let mut out = Vec::new();
        loop {
            let tag = if self.inside { Self::CLOSE } else { Self::OPEN };
            if let Some(at) = self.pending.find(tag) {
                let before: String = self.pending[..at].to_string();
                self.emit(&before, &mut out);
                self.pending = self.pending[at + tag.len()..].to_string();
                self.inside = !self.inside;
                continue;
            }
            // Hold back a suffix that could be the start of a split tag.
            let keep = (1..tag.len())
                .rev()
                .find(|n| self.pending.ends_with(&tag[..*n]))
                .unwrap_or(0);
            let cut = self.pending.len() - keep;
            let ready: String = self.pending[..cut].to_string();
            self.emit(&ready, &mut out);
            self.pending = self.pending[cut..].to_string();
            return out;
        }
    }

    fn finish(&mut self) -> Vec<ChatEvent> {
        let rest = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        self.emit(&rest, &mut out);
        out
    }

    fn emit(&self, text: &str, out: &mut Vec<ChatEvent>) {
        if text.is_empty() {
            return;
        }
        out.push(if self.inside {
            ChatEvent::Thinking(text.to_string())
        } else {
            ChatEvent::Delta(text.to_string())
        });
    }
}

/// Accumulates streamed events into the final completion while forwarding
/// each one to the caller.
pub(crate) struct Accumulator<'a> {
    sink: &'a mut dyn FnMut(ChatEvent),
    splitter: ThinkSplitter,
    text: String,
    thinking: String,
}

impl<'a> Accumulator<'a> {
    pub(crate) fn new(sink: &'a mut dyn FnMut(ChatEvent)) -> Self {
        Self {
            sink,
            splitter: ThinkSplitter::default(),
            text: String::new(),
            thinking: String::new(),
        }
    }

    pub(crate) fn content(&mut self, chunk: &str) {
        for event in self.splitter.feed(chunk) {
            self.push(event);
        }
    }

    pub(crate) fn reasoning(&mut self, chunk: &str) {
        if !chunk.is_empty() {
            self.push(ChatEvent::Thinking(chunk.to_string()));
        }
    }

    fn push(&mut self, event: ChatEvent) {
        match &event {
            ChatEvent::Thinking(text) => self.thinking.push_str(text),
            ChatEvent::Delta(text) => self.text.push_str(text),
            _ => {}
        }
        (self.sink)(event);
    }

    pub(crate) fn finish(mut self, sample: UsageSample) -> Completion {
        for event in self.splitter.finish() {
            self.push(event);
        }
        Completion {
            text: self.text.trim_start().to_string(),
            thinking: self.thinking.trim().to_string(),
            sample,
        }
    }
}

/// Read a server-sent-events body line by line and hand each `data:` payload
/// (with its `event:` name, if any) to `on_data`. Stops at `[DONE]`.
pub(crate) fn read_sse(
    response: reqwest::blocking::Response,
    on_data: impl FnMut(Option<&str>, &str),
) -> Result<bool, ChatModelError> {
    read_sse_lines(std::io::BufReader::new(response), on_data)
}

pub(crate) fn read_sse_lines(
    reader: impl std::io::BufRead,
    mut on_data: impl FnMut(Option<&str>, &str),
) -> Result<bool, ChatModelError> {
    let mut event: Option<String> = None;
    for line in reader.lines() {
        let line = line.map_err(|err| ChatModelError::Decode(err.to_string()))?;
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            event = None;
            continue;
        }
        if let Some(name) = line.strip_prefix("event:") {
            event = Some(name.trim().to_string());
        } else if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if data == "[DONE]" {
                return Ok(true);
            }
            on_data(event.as_deref(), data);
        }
    }
    Ok(false)
}

/// Stream one completion. Each answer or reasoning increment goes to `sink`
/// as it arrives; the returned completion holds the full text, reasoning and
/// usage. Gemini, which has no streaming path here yet, emits its whole
/// answer as one delta.
pub fn complete_streaming(
    provider: &ProviderConfig,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Completion, ChatModelError> {
    if provider.auth.oauth_preset().is_some() {
        let mut history = vec![crate::agent::ModelMessage::System(system.into())];
        history.extend(messages.iter().map(|message| {
            if message.role == "assistant" {
                crate::agent::ModelMessage::Assistant {
                    text: message.content.clone(),
                    tool_calls: vec![],
                }
            } else {
                crate::agent::ModelMessage::User(message.content.clone())
            }
        }));
        let turn = crate::chat_tools::converse(provider, secret, &history, &[], sink)?;
        return Ok(Completion {
            text: turn.text,
            thinking: turn.thinking,
            sample: turn.sample,
        });
    }
    let endpoint = provider
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ChatModelError::MissingEndpoint)?;
    match provider.protocol {
        ProviderProtocol::OpenAI => {
            stream_openai(provider, endpoint, secret, system, messages, sink)
        }
        ProviderProtocol::Anthropic => {
            stream_anthropic(provider, endpoint, secret, system, messages, sink)
        }
        ProviderProtocol::Gemini => {
            let completion =
                complete_gemini_chat(provider, endpoint, secret.unwrap_or(""), system, messages)?;
            if !completion.thinking.is_empty() {
                sink(ChatEvent::Thinking(completion.thinking.clone()));
            }
            sink(ChatEvent::Delta(completion.text.clone()));
            Ok(completion)
        }
    }
}

pub(crate) fn streaming_client() -> Result<reqwest::blocking::Client, ChatModelError> {
    // A long answer streams for minutes; the bound is generous but finite,
    // and connecting still fails fast on a dead peer.
    reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(20))
        .timeout(std::time::Duration::from_secs(900))
        .build()
        .map_err(|err| ChatModelError::Http(err.to_string()))
}

fn stream_openai(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Completion, ChatModelError> {
    let mut all = Vec::with_capacity(messages.len() + 1);
    all.push(json!({ "role": "system", "content": system }));
    for message in messages {
        all.push(json!({ "role": message.role, "content": message.content }));
    }
    let body = json!({
        "model": provider.model,
        "messages": all,
        "max_tokens": 4096,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    let started = Instant::now();
    let mut request = streaming_client()?.post(join_url(endpoint, "chat/completions"));
    if let Some(secret) = secret {
        request = oauth::authenticate(request, provider, secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let raw = response.text().unwrap_or_default();
        return Err(status_error(status, &raw, secret));
    }
    let mut acc = Accumulator::new(sink);
    let mut sample = UsageSample::default();
    read_sse(response, |_, data| {
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let delta = &chunk["choices"][0]["delta"];
        for key in ["reasoning_content", "reasoning"] {
            if let Some(text) = delta[key].as_str() {
                acc.reasoning(text);
            }
        }
        if let Some(text) = delta["content"].as_str() {
            acc.content(text);
        }
        if chunk["usage"].is_object() {
            sample.input_tokens = chunk["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
            sample.output_tokens = chunk["usage"]["completion_tokens"].as_u64().unwrap_or(0);
            sample.cache_read_tokens = chunk["usage"]["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or(0);
        }
    })?;
    sample.latency_ms = (started.elapsed().as_millis() as u64).max(1);
    Ok(acc.finish(sample))
}

fn stream_anthropic(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Completion, ChatModelError> {
    let all: Vec<Value> = messages
        .iter()
        .map(|message| json!({ "role": message.role, "content": message.content }))
        .collect();
    let body = json!({
        "model": provider.model,
        "system": system,
        "messages": all,
        "max_tokens": 4096,
        "stream": true,
    });
    let started = Instant::now();
    let mut request = streaming_client()?
        .post(join_url(endpoint, "v1/messages"))
        .header("anthropic-version", "2023-06-01");
    if let Some(secret) = secret {
        request = oauth::authenticate(request, provider, secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let raw = response.text().unwrap_or_default();
        return Err(status_error(status, &raw, secret));
    }
    let mut acc = Accumulator::new(sink);
    let mut sample = UsageSample::default();
    read_sse(response, |_, data| {
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            return;
        };
        match event["type"].as_str() {
            Some("message_start") => {
                let usage = &event["message"]["usage"];
                sample.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                sample.cache_read_tokens = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("thinking_delta") => {
                        acc.reasoning(delta["thinking"].as_str().unwrap_or(""))
                    }
                    Some("text_delta") => acc.content(delta["text"].as_str().unwrap_or("")),
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(output) = event["usage"]["output_tokens"].as_u64() {
                    sample.output_tokens = output;
                }
            }
            _ => {}
        }
    })?;
    sample.latency_ms = (started.elapsed().as_millis() as u64).max(1);
    Ok(acc.finish(sample))
}

pub(crate) fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// Result of a live provider probe. Never contains a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProbe {
    pub ok: bool,
    pub status: u16,
    pub models: Vec<String>,
    /// Context window per model id, when the models listing reports one
    /// (context_length, max_model_len, max_input_tokens, inputTokenLimit...).
    pub context_windows: std::collections::BTreeMap<String, u64>,
    pub modalities: std::collections::BTreeMap<String, Vec<String>>,
    pub error: Option<String>,
}

/// Context window a models-listing row reports, if any. Engines name it
/// differently; nothing is guessed when none is present.
pub fn context_window_of(row: &Value) -> Option<u64> {
    [
        &row["context_length"],
        &row["context_window"],
        &row["max_model_len"],
        &row["max_input_tokens"],
        &row["inputTokenLimit"],
        &row["meta"]["n_ctx"],
        &row["top_provider"]["context_length"],
    ]
    .into_iter()
    .find_map(|value| value.as_u64().filter(|n| *n > 0))
}

/// Models endpoint relative to a provider base URL. Bases that already carry
/// a `/v1` segment use `/models`; bare hosts use `/v1/models`.
fn models_path(endpoint: &str) -> &'static str {
    let base = endpoint.trim_end_matches('/');
    if base.rsplit('/').next() == Some("v1") || base.contains("/v1/") {
        "models"
    } else {
        "v1/models"
    }
}

/// Probe a provider with a real models request. Local and unauthenticated
/// engines need no credential; if one is configured, it is sent in the
/// protocol's header. This verifies the endpoint and discovers model IDs.
pub fn probe(provider: &ProviderConfig, secret: Option<&str>) -> ProviderProbe {
    probe_inner(provider, secret, None, None)
}

pub(crate) fn probe_oauth(
    store: &crate::provider_config::ProviderStore,
    provider: &ProviderConfig,
    tokens: &crate::provider_oauth::Tokens,
) -> ProviderProbe {
    if !crate::provider_oauth::endpoint_allowed(store, provider) {
        return probe_failure(0, "Provider sign-in does not allow this endpoint.");
    }
    probe_inner(
        provider,
        Some(tokens.access.as_str()),
        Some(&store.oauth_transport),
        Some(tokens),
    )
}

fn probe_failure(status: u16, error: impl Into<String>) -> ProviderProbe {
    ProviderProbe {
        ok: false,
        status,
        models: Vec::new(),
        context_windows: Default::default(),
        modalities: Default::default(),
        error: Some(error.into()),
    }
}

fn probe_inner(
    provider: &ProviderConfig,
    secret: Option<&str>,
    transport: Option<&crate::provider_oauth::Transport>,
    tokens: Option<&crate::provider_oauth::Tokens>,
) -> ProviderProbe {
    let Some(endpoint) = provider
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return probe_failure(0, "provider has no endpoint");
    };
    let vendor = oauth::vendor(provider);
    let target = match vendor {
        // https://github.com/openai/codex/releases/tag/rust-v0.174.0
        Some(Vendor::Codex) => join_url(endpoint, "models?client_version=0.174.0"),
        Some(Vendor::Copilot) => join_url(endpoint, "models"),
        Some(Vendor::Router) => join_url(endpoint, "models/user"),
        Some(Vendor::Gemini | Vendor::Antigravity | Vendor::Vertex) => {
            return probe_failure(0, "This sign-in does not have a supported models endpoint.");
        }
        _ => join_url(endpoint, models_path(endpoint)),
    };
    let mut request = if let Some(transport) = transport {
        match transport.request(reqwest::Method::GET, &target) {
            Ok(request) => request,
            Err(err) => return probe_failure(0, err.to_string()),
        }
    } else {
        match reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(client) => client.get(target),
            Err(err) => return probe_failure(0, err.to_string()),
        }
    };
    if provider.protocol == ProviderProtocol::Anthropic {
        request = request.header("anthropic-version", "2023-06-01");
    }
    if vendor == Some(Vendor::Claude) {
        request = request.query(&[("limit", 1000)]);
    }
    if let Some(secret) = secret {
        request = oauth::authenticate(request, provider, secret);
    }
    let response = match request.send() {
        Ok(response) => response,
        Err(_) if vendor.is_some() => {
            return probe_failure(0, "Could not reach the model service.")
        }
        Err(err) => return probe_failure(0, TraceStore::redact(&err.to_string())),
    };
    let status = response.status().as_u16();
    let parsed: Value = if vendor.is_some() {
        if !(200..300).contains(&status) {
            return probe_failure(status, format!("Model service returned HTTP {status}."));
        }
        // Never expose an authenticated service's response body as an error.
        // Bound the catalogue too; do not keep a partial list on truncation.
        use std::io::Read;
        const MAX_CATALOGUE: u64 = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        if response
            .take(MAX_CATALOGUE + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_CATALOGUE
        {
            return probe_failure(status, "Could not read the model catalogue.");
        }
        match serde_json::from_slice(&bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                return probe_failure(status, "The model service returned an invalid catalogue.")
            }
        }
    } else {
        let raw = match response.text() {
            Ok(raw) => raw,
            Err(err) => return probe_failure(status, err.to_string()),
        };
        if !(200..300).contains(&status) {
            return probe_failure(status, status_error(status, &raw, secret).to_string());
        }
        match serde_json::from_str(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                return probe_failure(status, format!("models response could not be read: {err}"))
            }
        }
    };
    if vendor.is_some() && parsed["has_more"] == true {
        return probe_failure(
            status,
            "The model service returned an incomplete catalogue.",
        );
    }
    let rows = parsed["data"]
        .as_array()
        .or_else(|| parsed["models"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let not_credential = |value: &str| match tokens {
        Some(tokens) => tokens.absent_from(value),
        None => secret.is_none_or(|secret| secret.is_empty() || !value.contains(secret)),
    };
    let mut models = Vec::new();
    let mut context_windows = std::collections::BTreeMap::new();
    let mut modalities = std::collections::BTreeMap::new();
    for row in rows {
        // Gemini lists "models/<id>" under "name".
        let id = row["id"]
            .as_str()
            .or_else(|| row["slug"].as_str())
            .or_else(|| {
                row["name"]
                    .as_str()
                    .map(|n| n.trim_start_matches("models/"))
            });
        if let Some(id) = id.filter(|id| {
            vendor.is_none()
                || (!id.trim().is_empty()
                    && !id.starts_with("capability:")
                    && !id.contains(char::is_control)
                    && not_credential(id)
                    && supports_chat(row))
        }) {
            models.push(id.to_string());
            if let Some(window) = context_window_of(row) {
                context_windows.insert(id.to_string(), window);
            }
            if let Some(kinds) = [
                &row["architecture"]["input_modalities"],
                &row["input_modalities"],
                &row["modalities"]["input"],
            ]
            .into_iter()
            .find_map(Value::as_array)
            {
                modalities.insert(
                    id.to_string(),
                    kinds
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|kind| vendor.is_none() || not_credential(kind))
                        .map(str::to_string)
                        .collect(),
                );
            }
        }
    }
    if vendor.is_some() {
        models.sort_unstable();
        models.dedup();
        if models.is_empty() {
            return probe_failure(status, "The model service returned no chat models.");
        }
    }
    ProviderProbe {
        ok: true,
        status,
        models,
        context_windows,
        modalities,
        error: None,
    }
}

fn supports_chat(row: &Value) -> bool {
    if matches!(
        row["capabilities"]["type"].as_str(),
        Some("embedding" | "embeddings" | "rerank" | "image" | "audio")
    ) {
        return false;
    }
    // A missing capability is unknown, not proof that a model cannot chat.
    let text = |fields: &[&Value]| {
        fields
            .iter()
            .find_map(|field| field.as_array())
            .is_none_or(|values| values.iter().any(|value| value == "text"))
    };
    text(&[
        &row["architecture"]["input_modalities"],
        &row["input_modalities"],
        &row["modalities"]["input"],
    ]) && text(&[
        &row["architecture"]["output_modalities"],
        &row["output_modalities"],
        &row["modalities"]["output"],
    ]) && [&row["endpoints"], &row["supported_endpoints"]]
        .into_iter()
        .find_map(Value::as_array)
        .is_none_or(|endpoints| {
            endpoints.iter().any(|value| {
                value.as_str().is_some_and(|endpoint| {
                    endpoint.ends_with("/chat/completions") || endpoint.ends_with("/responses")
                })
            })
        })
}

pub(crate) fn status_error(status: u16, body: &str, secret: Option<&str>) -> ChatModelError {
    let scrubbed = match secret {
        Some(secret) => body.replace(secret, "[redacted]"),
        None => body.to_string(),
    };
    ChatModelError::Http(format!("HTTP {status}: {}", TraceStore::redact(&scrubbed)))
}

/// Send one completion request to the provider. `secret` is resolved by the
/// controller and is never persisted here.
pub fn complete(
    provider: &ProviderConfig,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    if provider.auth.oauth_preset().is_some() {
        return complete_streaming(provider, secret, system, messages, &mut |_| {});
    }
    let endpoint = provider
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ChatModelError::MissingEndpoint)?;
    // Local and unauthenticated providers need no credential. When one is
    // configured but missing, the endpoint decides: a real 401 is more honest
    // than a locally invented "no credential" failure.
    match provider.protocol {
        ProviderProtocol::OpenAI => complete_openai(provider, endpoint, secret, system, messages),
        ProviderProtocol::Anthropic => {
            complete_anthropic(provider, endpoint, secret, system, messages)
        }
        // Gemini's generateContent is served by the capability tools and the
        // provider's own endpoint; chat completes through the [OI] shape only
        // for Antigravity-compatible hosts. Report honestly otherwise.
        ProviderProtocol::Gemini => {
            complete_gemini_chat(provider, endpoint, secret.unwrap_or(""), system, messages)
        }
    }
}

fn complete_openai(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    let mut all = Vec::with_capacity(messages.len() + 1);
    all.push(json!({ "role": "system", "content": system }));
    for message in messages {
        all.push(json!({ "role": message.role, "content": message.content }));
    }
    let body = json!({
        "model": provider.model,
        "messages": all,
        "max_tokens": 2048,
        "stream": false,
    });
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let started = Instant::now();
    let mut request = client.post(join_url(endpoint, "chat/completions"));
    if let Some(secret) = secret {
        request = oauth::authenticate(request, provider, secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    let raw = response
        .text()
        .map_err(|err| ChatModelError::Decode(err.to_string()))?;
    // Floor at 1 ms so a fast local reply still yields a finite tokens/sec
    // value instead of `unknown` from a zero divisor.
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    if status < 200 || status >= 300 {
        return Err(status_error(status, &raw, secret));
    }
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let message = &parsed["choices"][0]["message"];
    let mut ignore = |_event: ChatEvent| {};
    let mut acc = Accumulator::new(&mut ignore);
    for key in ["reasoning_content", "reasoning"] {
        if let Some(text) = message[key].as_str() {
            acc.reasoning(text);
        }
    }
    acc.content(message["content"].as_str().unwrap_or(""));
    let split = acc.finish(UsageSample::default());
    let (text, thinking) = (split.text, split.thinking);
    let input = parsed["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
    let output = parsed["usage"]["completion_tokens"].as_u64().unwrap_or(0);
    let cache = parsed["usage"]["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .unwrap_or(0);
    Ok(Completion {
        text,
        thinking,
        sample: UsageSample {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache,
            latency_ms,
            ..UsageSample::default()
        },
    })
}

fn complete_anthropic(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    let all: Vec<Value> = messages
        .iter()
        .map(|message| json!({ "role": message.role, "content": message.content }))
        .collect();
    let body = json!({
        "model": provider.model,
        "system": system,
        "messages": all,
        "max_tokens": 2048,
        "stream": false,
    });
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let started = Instant::now();
    let mut request = client
        .post(join_url(endpoint, "v1/messages"))
        .header("anthropic-version", "2023-06-01");
    if let Some(secret) = secret {
        request = oauth::authenticate(request, provider, secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    let raw = response
        .text()
        .map_err(|err| ChatModelError::Decode(err.to_string()))?;
    // Floor at 1 ms so a fast local reply still yields a finite tokens/sec
    // value instead of `unknown` from a zero divisor.
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    if status < 200 || status >= 300 {
        return Err(status_error(status, &raw, secret));
    }
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let text = parsed["content"]
        .as_array()
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|block| block["type"] == "text")
                .and_then(|block| block["text"].as_str())
        })
        .unwrap_or("")
        .to_string();
    let input = parsed["usage"]["input_tokens"].as_u64().unwrap_or(0);
    let output = parsed["usage"]["output_tokens"].as_u64().unwrap_or(0);
    let cache = parsed["usage"]["cache_read_input_tokens"]
        .as_u64()
        .unwrap_or(0);
    Ok(Completion {
        text,
        thinking: String::new(),
        sample: UsageSample {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache,
            latency_ms,
            ..UsageSample::default()
        },
    })
}

/// Gemini generateContent chat. Minimal text-only completion; grounded
/// search and image generation live in provider_capabilities.rs.
fn complete_gemini_chat(
    provider: &ProviderConfig,
    endpoint: &str,
    secret: &str,
    system: &str,
    messages: &[ChatMessage],
) -> Result<Completion, ChatModelError> {
    let model = if provider.model.trim().is_empty() {
        "gemini-2.5-flash"
    } else {
        &provider.model
    };
    let mut contents: Vec<Value> = Vec::new();
    for message in messages {
        contents.push(json!({
            "role": if message.role == "assistant" { "model" } else { "user" },
            "parts": [{"text": message.content}],
        }));
    }
    let body = json!({
        "contents": contents,
        "systemInstruction": {"parts": [{"text": system}]},
        "generationConfig": {"maxOutputTokens": 2048},
    });
    let (url, body) = oauth::gemini_request(provider, endpoint, model, body);
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let started = Instant::now();
    let mut request = client.post(url);
    request = oauth::authenticate(request, provider, secret);
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    let raw = response
        .text()
        .map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    if status < 200 || status >= 300 {
        return Err(status_error(status, &raw, Some(secret)));
    }
    let raw = oauth::safe_response(provider, &raw, Some(secret));
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let parsed = oauth::gemini_response(provider, &parsed);
    let text = parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .and_then(|parts| {
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .first()
                .cloned()
        })
        .unwrap_or_default()
        .to_string();
    let input = parsed["usageMetadata"]["promptTokenCount"]
        .as_u64()
        .unwrap_or(0);
    let output = parsed["usageMetadata"]["candidatesTokenCount"]
        .as_u64()
        .unwrap_or(0);
    Ok(Completion {
        text,
        thinking: String::new(),
        sample: UsageSample {
            input_tokens: input,
            output_tokens: output,
            latency_ms,
            ..UsageSample::default()
        },
    })
}
