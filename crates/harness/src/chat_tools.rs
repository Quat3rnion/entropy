//! Tool-calling inference against real providers, and the agent-loop adapter
//! built on it.
//!
//! `converse` sends one model turn with native tool schemas in the provider's
//! wire format (OpenAI-compatible, Anthropic, Gemini), streams reasoning and
//! answer text to a sink, and returns the turn's text and tool calls. A
//! provider that answers with a plain JSON body instead of an event stream is
//! read the same way, so non-streaming hosts still work.
//!
//! `ProviderAdapter` puts that behind the `ModelAdapter` trait, so the agent
//! loop (permissions, approvals, parallel calls, compaction) runs on a real
//! model exactly as it runs on the scripted one.

use crate::agent::{
    AgentError, InferenceRoute, ModelAdapter, ModelMessage, ModelResponse, ModelUsage, ToolCall,
};
use crate::chat_model::{
    join_url, read_sse_lines, status_error, Accumulator, ChatEvent, ChatModelError,
};
use crate::concurrency::{ConcurrencyGate, OwnedPermit};
use crate::model_routing::ModelTarget;
use crate::provider_config::{ProviderConfig, ProviderKind, ProviderProtocol, ProviderStore};
use crate::provider_oauth::{inference as oauth, Vendor};
use crate::usage::UsageSample;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::future::{poll_fn, Future};
use std::io::{self, Cursor, Read};
use std::sync::{mpsc, Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime};
use url::{Host, Url};

/// One model turn: answer text, reasoning, and the tools it asked to call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Turn {
    pub text: String,
    pub thinking: String,
    pub tool_calls: Vec<ToolCall>,
    pub sample: UsageSample,
    pub reasoning_tokens: u64,
    pub ttft_ms: Option<u64>,
    reported: ReportedUsage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct ReportedUsage {
    input: bool,
    cached: bool,
    output: bool,
}

impl ReportedUsage {
    fn observe(&mut self, input: &Value, cached: &Value, output: &Value) {
        self.input |= input.as_u64().is_some();
        self.cached |= cached.as_u64().is_some();
        self.output |= output.as_u64().is_some();
    }
}

struct FirstToken {
    started: Instant,
    elapsed: std::cell::Cell<Option<u64>>,
    streaming: bool,
}

impl FirstToken {
    fn new(started: Instant, response: &reqwest::Response) -> Self {
        Self {
            started,
            elapsed: std::cell::Cell::new(None),
            streaming: is_event_stream(response),
        }
    }

    fn mark(&self) {
        if self.streaming && self.elapsed.get().is_none() {
            self.elapsed
                .set(Some((self.started.elapsed().as_millis() as u64).max(1)));
        }
    }

    fn observe(&self, event: &ChatEvent) {
        if matches!(event, ChatEvent::Thinking(text) | ChatEvent::Delta(text) if !text.is_empty()) {
            self.mark();
        }
    }
}

/// Tool schemas in our neutral shape ({name, description, input_schema}) with
/// array properties given an item type, which Gemini requires.
fn normalized(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let mut tool = tool.clone();
            if let Some(properties) = tool["input_schema"]["properties"].as_object_mut() {
                for property in properties.values_mut() {
                    if property["type"] == "array" && property.get("items").is_none() {
                        property["items"] = json!({"type": "string"});
                    }
                }
            }
            tool
        })
        .collect()
}

fn system_text(messages: &[ModelMessage]) -> String {
    messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::System(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn parse_arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|_| json!({ "_raw": raw }))
}

fn is_event_stream(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

/// Providers can echo rejected request bodies. Do not return an upstream
/// error body when the request included image bytes.
fn request_status_error(
    io: &RequestIo<'_>,
    response: reqwest::Response,
    secret: Option<&str>,
    messages: &[ModelMessage],
) -> ChatModelError {
    let status = response.status().as_u16();
    if io.response_limit.is_some() {
        // Autonomous inference never reads or propagates an error body.
        return ChatModelError::Http(format!("HTTP {status}"));
    }
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .parse::<u64>()
                .ok()
                .map(Duration::from_secs)
                .or_else(|| {
                    httpdate::parse_http_date(value)
                        .ok()
                        .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
                })
        });
    let error = if messages
        .iter()
        .any(|message| matches!(message, ModelMessage::UserImages { .. }))
    {
        ChatModelError::Http(format!(
            "HTTP {status}: provider rejected a request containing images"
        ))
    } else {
        status_error(
            status,
            &io.run(|| response.text()).unwrap_or_default(),
            secret,
        )
    };
    match error {
        ChatModelError::Http(message)
            if matches!(status, 408 | 409 | 425 | 429 | 500 | 502 | 503 | 504) =>
        {
            ChatModelError::Transient {
                message,
                retry_after,
            }
        }
        other => other,
    }
}

/// A synchronous facade for the provider request and its body. Dropping the
/// selected I/O future on Stop closes our stream without abandoning a thread.
struct RequestIo<'a> {
    runtime: tokio::runtime::Runtime,
    client: reqwest::Client,
    cancellation: Option<&'a crate::subagents::Cancellation>,
    partial_usage: std::cell::RefCell<Option<UsageSample>>,
    response_limit: Option<usize>,
    unexpected_output: std::cell::Cell<bool>,
}

impl<'a> RequestIo<'a> {
    fn new(
        cancellation: Option<&'a crate::subagents::Cancellation>,
    ) -> Result<Self, ChatModelError> {
        Self::build(cancellation, Self::provider_client(), None)
    }

    fn provider_client() -> reqwest::ClientBuilder {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(900))
            .redirect(reqwest::redirect::Policy::none())
    }

    fn build(
        cancellation: Option<&'a crate::subagents::Cancellation>,
        client: reqwest::ClientBuilder,
        response_limit: Option<usize>,
    ) -> Result<Self, ChatModelError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| ChatModelError::Http(err.to_string()))?;
        Ok(Self {
            runtime,
            client: client.build().map_err(transport_error)?,
            cancellation,
            partial_usage: Default::default(),
            response_limit,
            unexpected_output: Default::default(),
        })
    }

    fn run<T, F: Future<Output = Result<T, reqwest::Error>>>(
        &self,
        request: impl FnOnce() -> F,
    ) -> Result<T, ChatModelError> {
        self.runtime.block_on(async {
            let request = request();
            let Some(token) = self.cancellation else {
                return request.await.map_err(transport_error);
            };
            let mut request = std::pin::pin!(request);
            let mut wake = tokio::time::interval(Duration::from_millis(50));
            poll_fn(|cx| {
                if let Some(reason) = token.reason() {
                    return Poll::Ready(Err(ChatModelError::Http(reason.into())));
                }
                // Tick again even when the socket has no new data to wake us.
                while wake.poll_tick(cx).is_ready() {}
                request
                    .as_mut()
                    .poll(cx)
                    .map(|result| result.map_err(transport_error))
            })
            .await
        })
    }

    fn text(&self, mut response: reqwest::Response) -> Result<String, ChatModelError> {
        let Some(limit) = self.response_limit else {
            return self.run(|| response.text());
        };
        let mut raw = Vec::new();
        while let Some(chunk) = self.run(|| response.chunk())? {
            if chunk.len() > limit - raw.len() {
                return Err(ChatModelError::Decode(
                    "Provider response is too large.".into(),
                ));
            }
            raw.extend_from_slice(&chunk);
        }
        String::from_utf8(raw)
            .map_err(|_| ChatModelError::Decode("Provider response is not UTF-8.".into()))
    }

    fn reject_output_if(&self, condition: bool) {
        if condition && self.response_limit.is_some() {
            self.unexpected_output.set(true);
        }
    }

    fn sse(
        &self,
        response: reqwest::Response,
        on_data: impl FnMut(Option<&str>, &str),
    ) -> Result<bool, ChatModelError> {
        struct ResponseRead<'a, 'b> {
            io: &'a RequestIo<'b>,
            response: reqwest::Response,
            pending: Cursor<Vec<u8>>,
            remaining: usize,
        }
        impl Read for ResponseRead<'_, '_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                loop {
                    let read = self.pending.read(buffer)?;
                    if read > 0 || buffer.is_empty() {
                        return Ok(read);
                    }
                    let Some(chunk) = self
                        .io
                        .run(|| self.response.chunk())
                        .map_err(io::Error::other)?
                    else {
                        return Ok(0);
                    };
                    self.remaining = self
                        .remaining
                        .checked_sub(chunk.len())
                        .ok_or_else(|| io::Error::other("Provider response is too large."))?;
                    self.pending = Cursor::new(chunk.to_vec());
                }
            }
        }
        read_sse_lines(
            io::BufReader::new(ResponseRead {
                io: self,
                response,
                pending: Cursor::default(),
                remaining: self.response_limit.unwrap_or(usize::MAX),
            }),
            on_data,
        )
    }

    fn capture_partial(&self, sample: &UsageSample) {
        if self
            .cancellation
            .is_some_and(|token| token.reason().is_some())
        {
            self.partial_usage.replace(Some(sample.clone()));
        }
    }
}

/// A single bounded text-only model request with no callbacks or follow-up.
pub(crate) struct ModelOnlyTurn(RequestIo<'static>);

#[derive(Debug)]
pub(crate) struct ModelOnlyRequestError;

pub(crate) struct ModelOnlyReply {
    pub(crate) text: Option<String>,
    pub(crate) sample: UsageSample,
    pub(crate) metrics: crate::agent::InferenceMeasurements,
}

pub(crate) enum ModelOnlyTargetError {
    HostedDenied,
    OfflineEndpoint,
    InvalidEndpoint,
    InvalidModel,
}

pub(crate) fn validate_model_only_target(
    provider: &ProviderConfig,
    offline: bool,
    local_only: bool,
) -> Result<(), ModelOnlyTargetError> {
    use ModelOnlyTargetError::*;
    if (offline || local_only) && provider.kind != ProviderKind::Local {
        return Err(HostedDenied);
    }
    let endpoint = provider
        .endpoint
        .as_deref()
        .and_then(|endpoint| Url::parse(endpoint).ok())
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or(InvalidEndpoint)?;
    let loopback = match endpoint.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if offline && !loopback {
        return Err(OfflineEndpoint);
    }
    if provider.model.trim().is_empty()
        || provider.model.starts_with("capability:")
        || provider.model.contains(char::is_control)
        || (provider.auth.oauth_preset() == Some("codex") && provider.model == "codex-auto-review")
    {
        return Err(InvalidModel);
    }
    Ok(())
}

impl ModelOnlyTurn {
    pub(crate) fn new(no_proxy: bool) -> Result<Self, ModelOnlyRequestError> {
        let mut client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(45))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        if no_proxy {
            client = client.no_proxy();
        }
        RequestIo::build(None, client, Some(256 * 1024))
            .map(Self)
            .map_err(|_| ModelOnlyRequestError)
    }

    /// Return usage but no text for a reply containing unrequested tools or
    /// a non-text stop. Never expose the unrequested calls to the caller.
    pub(crate) fn run(
        self,
        provider: &ProviderConfig,
        secret: Option<&str>,
        system: &str,
        data: String,
    ) -> Result<ModelOnlyReply, ModelOnlyRequestError> {
        let messages = [
            ModelMessage::System(system.into()),
            ModelMessage::User(data),
        ];
        let turn = converse_with(&self.0, provider, secret, &messages, &[], &mut |_| {})
            .map_err(|_| ModelOnlyRequestError)?;
        let text_only = !self.0.unexpected_output.get() && turn.tool_calls.is_empty();
        let mut sample = UsageSample::default();
        accumulate(&mut sample, &turn.sample, provider.protocol, true);
        Ok(ModelOnlyReply {
            text: text_only.then_some(turn.text),
            sample,
            metrics: crate::agent::InferenceMeasurements {
                requests: 1,
                reasoning_tokens: turn.reasoning_tokens,
                ttft_ms: turn.ttft_ms,
                ..Default::default()
            },
        })
    }
}

fn transport_error(err: reqwest::Error) -> ChatModelError {
    let retry = err.is_connect() || err.is_timeout();
    let message = err.without_url().to_string();
    if retry {
        ChatModelError::Transient {
            message,
            retry_after: None,
        }
    } else {
        ChatModelError::Http(message)
    }
}

fn check_stream(
    end: Result<bool, ChatModelError>,
    protocol_end: bool,
    has_content: bool,
) -> Result<(), ChatModelError> {
    if matches!(end, Ok(true)) || (protocol_end && matches!(end, Ok(false))) {
        return Ok(());
    }
    let mut message = "provider stream ended before a completion marker".to_string();
    if let Err(error) = end {
        message.push_str(&format!(" ({error})"));
    }
    if has_content {
        Err(ChatModelError::Decode(message))
    } else {
        Err(ChatModelError::Transient {
            message,
            retry_after: None,
        })
    }
}

/// Send one turn with tools. Reasoning and answer increments go to `sink`.
pub fn converse(
    provider: &ProviderConfig,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    converse_with(
        &RequestIo::new(None)?,
        provider,
        secret,
        messages,
        tools,
        sink,
    )
}

fn converse_with(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    if provider.auth.oauth_preset().is_some() && provider.model.trim().is_empty() {
        return Err(ChatModelError::MissingModel);
    }
    let endpoint = provider
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ChatModelError::MissingEndpoint)?;
    let tools = normalized(tools);
    let run = |sink: &mut dyn FnMut(ChatEvent)| {
        if oauth::vendor(provider) == Some(Vendor::Codex) {
            return codex(io, provider, endpoint, secret, messages, &tools, sink);
        }
        match provider.protocol {
            ProviderProtocol::OpenAI => {
                openai(io, provider, endpoint, secret, messages, &tools, sink)
            }
            ProviderProtocol::Anthropic => {
                anthropic(io, provider, endpoint, secret, messages, &tools, sink)
            }
            ProviderProtocol::Gemini => {
                gemini(io, provider, endpoint, secret, messages, &tools, sink)
            }
        }
    };
    let Some(secret) = secret.filter(|s| !s.is_empty() && provider.auth.oauth_preset().is_some())
    else {
        return run(sink);
    };
    // Hold OAuth response deltas until we can redact across chunk boundaries.
    // Do not let a credential echoed by a vendor into a tool argument reach
    // the agent or its transcript either.
    let mut turn = run(&mut |_| {}).map_err(|err| match err {
        ChatModelError::Decode(_) => ChatModelError::Decode("Invalid provider response.".into()),
        other => other,
    })?;
    // A scrubbed answer is not the exact verdict for a model-only request.
    io.reject_output_if(turn.text.contains(secret));
    let scrub = |text: &mut String| *text = text.replace(secret, "[redacted]");
    scrub(&mut turn.text);
    scrub(&mut turn.thinking);
    for call in &mut turn.tool_calls {
        scrub(&mut call.id);
        scrub(&mut call.name);
        oauth::scrub_values(&mut call.arguments, secret);
    }
    if !turn.thinking.is_empty() {
        sink(ChatEvent::Thinking(turn.thinking.clone()));
    }
    if !turn.text.is_empty() {
        sink(ChatEvent::Delta(turn.text.clone()));
    }
    Ok(turn)
}

// ---------------------------------------------------------------- OpenAI --

fn openai_messages(messages: &[ModelMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| match message {
            ModelMessage::System(text) => json!({"role": "system", "content": text}),
            ModelMessage::User(text) => json!({"role": "user", "content": text}),
            ModelMessage::UserImages { text, images } => {
                let mut content = vec![json!({"type":"text","text":text})];
                content.extend(images.iter().map(|image| json!({
                    "type":"image_url","image_url":{"url":format!("data:{};base64,{}", image.mime, image.data_base64)}
                })));
                json!({"role":"user","content":content})
            }
            ModelMessage::Assistant { text, tool_calls } => {
                let mut value = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { json!(text) },
                });
                if !tool_calls.is_empty() {
                    value["tool_calls"] = json!(tool_calls
                        .iter()
                        .map(|call| json!({
                            "id": call.id,
                            "type": "function",
                            "function": {
                                "name": call.name,
                                "arguments": call.arguments.to_string(),
                            }
                        }))
                        .collect::<Vec<_>>());
                }
                value
            }
            ModelMessage::ToolResult { id, output } => {
                json!({"role": "tool", "tool_call_id": id, "content": output})
            }
        })
        .collect()
}

fn openai(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    let mut body = json!({
        "model": provider.model,
        "messages": openai_messages(messages),
        "max_tokens": if io.response_limit.is_some() { 2048 } else { 4096 },
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if !tools.is_empty() {
        body["tools"] = json!(tools
            .iter()
            .map(|tool| json!({
                "type": "function",
                "function": {
                    "name": tool["name"],
                    "description": tool["description"],
                    "parameters": tool["input_schema"],
                }
            }))
            .collect::<Vec<_>>());
    }
    let started = Instant::now();
    let mut request = io.client.post(join_url(endpoint, "chat/completions"));
    if let Some(secret) = secret {
        request = oauth::authenticate_async(request, provider, secret);
    }
    let response = io.run(|| request.json(&body).send())?;
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret, messages));
    }
    let first = FirstToken::new(started, &response);
    let mut observe = |event| {
        first.observe(&event);
        sink(event);
    };
    let mut acc = Accumulator::new(&mut observe);
    let mut sample = UsageSample::default();
    let mut reasoning_tokens = 0;
    let mut reported = ReportedUsage::default();
    // index -> (id, name, arguments text)
    let mut calls: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
    let mut usage = |usage: &Value, sample: &mut UsageSample| {
        if usage.is_object() {
            reported.observe(
                &usage["prompt_tokens"],
                &usage["prompt_tokens_details"]["cached_tokens"],
                &usage["completion_tokens"],
            );
            sample.input_tokens = usage["prompt_tokens"].as_u64().unwrap_or(0);
            sample.output_tokens = usage["completion_tokens"].as_u64().unwrap_or(0);
            sample.cache_read_tokens = usage["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or(0);
            sample.cache_write_tokens = usage["prompt_tokens_details"]["cache_write_tokens"]
                .as_u64()
                .unwrap_or(0);
            reasoning_tokens = usage["completion_tokens_details"]["reasoning_tokens"]
                .as_u64()
                .unwrap_or(0);
            sample.cost = usage["cost"].as_f64().filter(|v| *v >= 0.0);
        }
    };
    if first.streaming {
        let mut stream_error = false;
        let mut complete = false;
        let end = io.sse(response, |event, data| {
            let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                io.reject_output_if(true);
                return;
            };
            if event == Some("error") || chunk["error"].is_object() {
                stream_error = true;
                return;
            }
            let choice = &chunk["choices"][0];
            io.reject_output_if(
                choice["finish_reason"]
                    .as_str()
                    .is_some_and(|reason| reason != "stop"),
            );
            complete |= choice["finish_reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty());
            let delta = &choice["delta"];
            io.reject_output_if(openai_non_text(delta));
            for key in ["reasoning_content", "reasoning"] {
                if let Some(text) = delta[key].as_str() {
                    acc.reasoning(text);
                }
            }
            if let Some(text) = delta["content"].as_str() {
                if !text.is_empty() {
                    first.mark();
                }
                acc.content(text);
            }
            for (position, call) in delta["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                first.mark();
                let index = call["index"].as_u64().unwrap_or(position as u64);
                let entry = calls.entry(index).or_default();
                if let Some(id) = call["id"].as_str() {
                    entry.0 = id.to_string();
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    entry.1.push_str(name);
                }
                if let Some(arguments) = call["function"]["arguments"].as_str() {
                    entry.2.push_str(arguments);
                }
            }
            usage(&chunk["usage"], &mut sample);
        });
        io.capture_partial(&sample);
        if stream_error {
            return Err(ChatModelError::Http(
                "provider returned an error in the stream".into(),
            ));
        }
        check_stream(end, complete, first.elapsed.get().is_some())?;
    } else {
        let raw = io.text(response)?;
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
        let choice = &parsed["choices"][0];
        let message = &choice["message"];
        io.reject_output_if(
            openai_non_text(message)
                || choice["finish_reason"]
                    .as_str()
                    .is_some_and(|reason| reason != "stop"),
        );
        for key in ["reasoning_content", "reasoning"] {
            if let Some(text) = message[key].as_str() {
                acc.reasoning(text);
            }
        }
        acc.content(message["content"].as_str().unwrap_or(""));
        for (index, call) in message["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            calls.insert(
                index as u64,
                (
                    call["id"].as_str().unwrap_or_default().to_string(),
                    call["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    call["function"]["arguments"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| call["function"]["arguments"].to_string()),
                ),
            );
        }
        usage(&parsed["usage"], &mut sample);
    }
    sample.latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let completion = acc.finish(sample);
    Ok(Turn {
        text: completion.text,
        thinking: completion.thinking,
        tool_calls: calls
            .into_values()
            .enumerate()
            .filter(|(_, (_, name, _))| !name.is_empty())
            .map(|(index, (id, name, arguments))| ToolCall {
                id: if id.is_empty() {
                    format!("call-{index}")
                } else {
                    id
                },
                name,
                arguments: parse_arguments(&arguments),
            })
            .collect(),
        sample: completion.sample,
        reasoning_tokens,
        ttft_ms: first.elapsed.get(),
        reported,
    })
}

fn openai_non_text(message: &Value) -> bool {
    !message["function_call"].is_null()
        || !message["refusal"].is_null()
        || (!message["tool_calls"].is_null()
            && !message["tool_calls"].as_array().is_some_and(Vec::is_empty))
}

fn codex(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    let mut input = Vec::new();
    for message in messages {
        match message {
            ModelMessage::System(_) => {}
            ModelMessage::User(text) => {
                input.push(json!({"role":"user","content":[{"type":"input_text","text":text}]}))
            }
            ModelMessage::UserImages { text, images } => {
                let mut parts = vec![json!({"type":"input_text","text":text})];
                parts.extend(images.iter().map(|image| json!({
                    "type":"input_image","image_url":format!("data:{};base64,{}", image.mime, image.data_base64)
                })));
                input.push(json!({"role":"user","content":parts}));
            }
            ModelMessage::Assistant { text, tool_calls } => {
                if !text.is_empty() {
                    input.push(
                        json!({"role":"assistant","content":[{"type":"output_text","text":text}]}),
                    );
                }
                input.extend(tool_calls.iter().map(|call| json!({
                    "type":"function_call","call_id":call.id,"name":call.name,"arguments":call.arguments.to_string()
                })));
            }
            ModelMessage::ToolResult { id, output } => input.push(json!({
                "type":"function_call_output","call_id":id,"output":output,
            })),
        }
    }
    let tools: Vec<Value> = tools.iter().map(|tool| json!({
        "type":"function","name":tool["name"],"description":tool["description"],"parameters":tool["input_schema"],
    })).collect();
    let mut body = json!({
        "model":provider.model,"instructions":system_text(messages),"input":input,
        "tools":tools,"tool_choice":"auto","parallel_tool_calls":true,"store":false,"stream":true,
    });
    if io.response_limit.is_some() {
        body["tool_choice"] = json!("none");
        body["parallel_tool_calls"] = json!(false);
    }
    let start = Instant::now();
    let mut request = io.client.post(join_url(endpoint, "responses"));
    if let Some(secret) = secret {
        request = oauth::authenticate_async(request, provider, secret);
    }
    let response = io.run(|| request.json(&body).send())?;
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret, messages));
    }
    let first = FirstToken::new(start, &response);
    let mut observe = |event| {
        first.observe(&event);
        sink(event);
    };
    let mut acc = Accumulator::new(&mut observe);
    let mut calls = Vec::new();
    let mut sample = UsageSample::default();
    let mut reported = ReportedUsage::default();
    let mut complete = false;
    let mut failed = false;
    let end = io.sse(response, |_, data| {
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            io.reject_output_if(true);
            return;
        };
        match event["type"].as_str() {
            Some("response.output_text.delta") => {
                acc.content(event["delta"].as_str().unwrap_or_default())
            }
            Some("response.reasoning_summary_text.delta") => {
                acc.reasoning(event["delta"].as_str().unwrap_or_default())
            }
            Some("response.output_item.added" | "response.output_item.done") => {
                let item = &event["item"];
                io.reject_output_if(!matches!(
                    item["type"].as_str(),
                    Some("message" | "reasoning")
                ));
                if event["type"] == "response.output_item.done" && item["type"] == "function_call" {
                    first.mark();
                    calls.push(ToolCall {
                        id: item["call_id"].as_str().unwrap_or_default().into(),
                        name: item["name"].as_str().unwrap_or_default().into(),
                        arguments: parse_arguments(item["arguments"].as_str().unwrap_or_default()),
                    });
                }
            }
            Some("response.completed") => {
                for item in event["response"]["output"].as_array().into_iter().flatten() {
                    io.reject_output_if(!matches!(
                        item["type"].as_str(),
                        Some("message" | "reasoning")
                    ));
                }
                let usage = &event["response"]["usage"];
                reported.observe(
                    &usage["input_tokens"],
                    &usage["input_tokens_details"]["cached_tokens"],
                    &usage["output_tokens"],
                );
                sample.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                sample.output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
                sample.cache_read_tokens = usage["input_tokens_details"]["cached_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                complete = true;
            }
            Some("response.refusal.delta" | "response.refusal.done") => io.reject_output_if(true),
            Some("response.failed" | "response.incomplete" | "error") => failed = true,
            _ => {}
        }
    });
    io.capture_partial(&sample);
    if failed {
        return Err(ChatModelError::Http(
            "Codex returned an error in the stream.".into(),
        ));
    }
    check_stream(end, complete, first.elapsed.get().is_some())?;
    io.reject_output_if(!complete);
    sample.latency_ms = start.elapsed().as_millis().max(1) as u64;
    let completion = acc.finish(sample);
    Ok(Turn {
        text: completion.text,
        thinking: completion.thinking,
        tool_calls: calls,
        sample: completion.sample,
        ttft_ms: first.elapsed.get(),
        reported,
        ..Default::default()
    })
}

// ------------------------------------------------------------- Anthropic --

fn anthropic_messages(messages: &[ModelMessage]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    // Anthropic requires alternating roles: consecutive same-role turns
    // (several tool results, or a result then a user note) merge.
    let mut push = |role: &str, blocks: Vec<Value>| {
        if let Some(last) = out.last_mut() {
            if last["role"] == role {
                if let Some(content) = last["content"].as_array_mut() {
                    content.extend(blocks);
                    return;
                }
            }
        }
        out.push(json!({"role": role, "content": blocks}));
    };
    for message in messages {
        match message {
            ModelMessage::System(_) => {}
            ModelMessage::User(text) => push("user", vec![json!({"type": "text", "text": text})]),
            ModelMessage::UserImages { text, images } => {
                let mut blocks = vec![json!({"type":"text","text":text})];
                blocks.extend(images.iter().map(|image| json!({
                    "type":"image","source":{"type":"base64","media_type":image.mime,"data":image.data_base64},
                })));
                push("user", blocks);
            }
            ModelMessage::Assistant { text, tool_calls } => {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for call in tool_calls {
                    blocks.push(json!({
                        "type": "tool_use", "id": call.id, "name": call.name,
                        "input": call.arguments,
                    }));
                }
                if !blocks.is_empty() {
                    push("assistant", blocks);
                }
            }
            ModelMessage::ToolResult { id, output } => push(
                "user",
                vec![json!({"type": "tool_result", "tool_use_id": id, "content": output})],
            ),
        }
    }
    out
}

fn anthropic(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    let mut body = json!({
        "model": provider.model,
        "system": system_text(messages),
        "messages": anthropic_messages(messages),
        "max_tokens": if io.response_limit.is_some() { 2048 } else { 4096 },
        "stream": true,
    });
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    let started = Instant::now();
    let mut request = io
        .client
        .post(join_url(endpoint, "v1/messages"))
        .header("anthropic-version", "2023-06-01");
    if let Some(secret) = secret {
        request = oauth::authenticate_async(request, provider, secret);
    }
    let response = io.run(|| request.json(&body).send())?;
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret, messages));
    }
    let first = FirstToken::new(started, &response);
    let mut observe = |event| {
        first.observe(&event);
        sink(event);
    };
    let mut acc = Accumulator::new(&mut observe);
    let mut sample = UsageSample::default();
    // block index -> (id, name, partial json)
    let mut reported = ReportedUsage::default();
    let mut calls: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
    if first.streaming {
        let mut stream_error = false;
        let mut complete = false;
        let end = io.sse(response, |name, data| {
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                io.reject_output_if(true);
                return;
            };
            let index = event["index"].as_u64().unwrap_or(0);
            if name == Some("error") || event["type"] == "error" {
                stream_error = true;
                return;
            }
            match event["type"].as_str() {
                Some("message_stop") => complete = true,
                Some("message_start") => {
                    let usage = &event["message"]["usage"];
                    reported.observe(
                        &usage["input_tokens"],
                        &usage["cache_read_input_tokens"],
                        &usage["output_tokens"],
                    );
                    sample.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                    sample.cache_read_tokens =
                        usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                    sample.cache_write_tokens =
                        usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                    sample.cost = usage["cost"].as_f64().filter(|v| *v >= 0.0);
                }
                Some("content_block_start") => {
                    let block = &event["content_block"];
                    io.reject_output_if(anthropic_non_text(block));
                    if block["type"] == "tool_use" {
                        first.mark();
                        calls.insert(
                            index,
                            (
                                block["id"].as_str().unwrap_or_default().to_string(),
                                block["name"].as_str().unwrap_or_default().to_string(),
                                String::new(),
                            ),
                        );
                    } else if block["type"] == "thinking" {
                        acc.reasoning(block["thinking"].as_str().unwrap_or(""));
                    } else if let Some(text) =
                        block["text"].as_str().filter(|text| !text.is_empty())
                    {
                        first.mark();
                        acc.content(text);
                    }
                }
                Some("content_block_delta") => {
                    let delta = &event["delta"];
                    match delta["type"].as_str() {
                        Some("thinking_delta") => {
                            acc.reasoning(delta["thinking"].as_str().unwrap_or(""))
                        }
                        Some("text_delta") => {
                            if let Some(text) =
                                delta["text"].as_str().filter(|text| !text.is_empty())
                            {
                                first.mark();
                                acc.content(text);
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(entry) = calls.get_mut(&index) {
                                entry
                                    .2
                                    .push_str(delta["partial_json"].as_str().unwrap_or(""));
                            }
                        }
                        _ => {}
                    }
                }
                Some("message_delta") => {
                    io.reject_output_if(anthropic_non_stop(&event["delta"]));
                    if let Some(output) = event["usage"]["output_tokens"].as_u64() {
                        sample.output_tokens = output;
                        reported.output = true;
                    }
                    if let Some(cost) = event["usage"]["cost"].as_f64().filter(|v| *v >= 0.0) {
                        sample.cost = Some(cost);
                    }
                }
                _ => {}
            }
        });
        io.capture_partial(&sample);
        if stream_error {
            return Err(ChatModelError::Http(
                "provider returned an error in the stream".into(),
            ));
        }
        check_stream(end, complete, first.elapsed.get().is_some())?;
    } else {
        let raw = io.text(response)?;
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
        io.reject_output_if(anthropic_non_stop(&parsed));
        for (index, block) in parsed["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            io.reject_output_if(anthropic_non_text(block));
            match block["type"].as_str() {
                Some("thinking") => acc.reasoning(block["thinking"].as_str().unwrap_or("")),
                Some("text") => acc.content(block["text"].as_str().unwrap_or("")),
                Some("tool_use") => {
                    calls.insert(
                        index as u64,
                        (
                            block["id"].as_str().unwrap_or_default().to_string(),
                            block["name"].as_str().unwrap_or_default().to_string(),
                            block["input"].to_string(),
                        ),
                    );
                }
                _ => {}
            }
        }
        let usage = &parsed["usage"];
        reported.observe(
            &usage["input_tokens"],
            &usage["cache_read_input_tokens"],
            &usage["output_tokens"],
        );
        sample.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
        sample.output_tokens = parsed["usage"]["output_tokens"].as_u64().unwrap_or(0);
        sample.cache_read_tokens = parsed["usage"]["cache_read_input_tokens"]
            .as_u64()
            .unwrap_or(0);
        sample.cache_write_tokens = parsed["usage"]["cache_creation_input_tokens"]
            .as_u64()
            .unwrap_or(0);
        sample.cost = parsed["usage"]["cost"].as_f64().filter(|v| *v >= 0.0);
    }
    sample.latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let completion = acc.finish(sample);
    Ok(Turn {
        text: completion.text,
        thinking: completion.thinking,
        tool_calls: calls
            .into_values()
            .filter(|(_, name, _)| !name.is_empty())
            .map(|(id, name, arguments)| ToolCall {
                id,
                name,
                arguments: parse_arguments(&arguments),
            })
            .collect(),
        sample: completion.sample,
        reasoning_tokens: 0,
        ttft_ms: first.elapsed.get(),
        reported,
    })
}

fn anthropic_non_text(block: &Value) -> bool {
    !matches!(
        block["type"].as_str(),
        Some("text" | "thinking" | "redacted_thinking")
    )
}

fn anthropic_non_stop(message: &Value) -> bool {
    message["stop_reason"]
        .as_str()
        .is_some_and(|reason| !matches!(reason, "end_turn" | "stop_sequence"))
}

// ---------------------------------------------------------------- Gemini --

fn gemini(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    let model = if provider.model.trim().is_empty() {
        "gemini-2.5-flash"
    } else {
        &provider.model
    };
    // Gemini answers function calls by name, not id: map ids from the calls
    // that precede each result.
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut contents: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            ModelMessage::System(_) => {}
            ModelMessage::User(text) => {
                contents.push(json!({"role": "user", "parts": [{"text": text}]}))
            }
            ModelMessage::UserImages { text, images } => {
                let mut parts = vec![json!({"text":text})];
                parts.extend(images.iter().map(|image| {
                    json!({
                        "inlineData":{"mimeType":image.mime,"data":image.data_base64}
                    })
                }));
                contents.push(json!({"role":"user","parts":parts}));
            }
            ModelMessage::Assistant { text, tool_calls } => {
                let mut parts = Vec::new();
                if !text.is_empty() {
                    parts.push(json!({"text": text}));
                }
                for call in tool_calls {
                    names.insert(call.id.clone(), call.name.clone());
                    parts
                        .push(json!({"functionCall": {"name": call.name, "args": call.arguments}}));
                }
                if !parts.is_empty() {
                    contents.push(json!({"role": "model", "parts": parts}));
                }
            }
            ModelMessage::ToolResult { id, output } => contents.push(json!({
                "role": "user",
                "parts": [{"functionResponse": {
                    "name": names.get(id).cloned().unwrap_or_default(),
                    "response": {"content": output},
                }}],
            })),
        }
    }
    let mut body = json!({
        "contents": contents,
        "systemInstruction": {"parts": [{"text": system_text(messages)}]},
        "generationConfig": {"maxOutputTokens": if io.response_limit.is_some() { 2048 } else { 4096 }},
    });
    if !tools.is_empty() {
        body["tools"] = json!([{"functionDeclarations": tools
            .iter()
            .map(|tool| json!({
                "name": tool["name"],
                "description": tool["description"],
                "parameters": tool["input_schema"],
            }))
            .collect::<Vec<_>>()}]);
    }
    let started = Instant::now();
    let (url, body) = oauth::gemini_request(provider, endpoint, model, body);
    let mut request = io.client.post(url);
    if let Some(secret) = secret {
        request = oauth::authenticate_async(request, provider, secret);
    }
    let response = io.run(|| request.json(&body).send())?;
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret, messages));
    }
    let raw = io.text(response)?;
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let parsed = oauth::gemini_response(provider, &parsed);
    io.reject_output_if(
        parsed["candidates"][0]["finishReason"]
            .as_str()
            .is_some_and(|reason| reason != "STOP"),
    );
    let mut acc = Accumulator::new(sink);
    let mut tool_calls = Vec::new();
    for part in parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        io.reject_output_if(!part["text"].is_string() || part.get("functionCall").is_some());
        if let Some(call) = part.get("functionCall") {
            tool_calls.push(ToolCall {
                id: format!("gemini-call-{}", uuid::Uuid::new_v4()),
                name: call["name"].as_str().unwrap_or_default().to_string(),
                arguments: call["args"].clone(),
            });
        } else if let Some(text) = part["text"].as_str() {
            if part["thought"].as_bool() == Some(true) {
                acc.reasoning(text);
            } else {
                acc.content(text);
            }
        }
    }
    let usage = &parsed["usageMetadata"];
    let mut reported = ReportedUsage::default();
    reported.observe(
        &usage["promptTokenCount"],
        &usage["cachedContentTokenCount"],
        &usage["candidatesTokenCount"],
    );
    let reasoning_tokens = usage["thoughtsTokenCount"].as_u64().unwrap_or(0);
    let sample = UsageSample {
        input_tokens: usage["promptTokenCount"].as_u64().unwrap_or(0),
        // Gemini candidate tokens exclude thoughts, but both are billed as
        // output. Canonical total output includes reasoning for all adapters.
        output_tokens: usage["candidatesTokenCount"]
            .as_u64()
            .unwrap_or(0)
            .saturating_add(reasoning_tokens),
        cache_read_tokens: usage["cachedContentTokenCount"].as_u64().unwrap_or(0),
        cost: usage["cost"].as_f64().filter(|v| *v >= 0.0),
        latency_ms: (started.elapsed().as_millis() as u64).max(1),
        ..UsageSample::default()
    };
    let completion = acc.finish(sample);
    Ok(Turn {
        text: completion.text,
        thinking: completion.thinking,
        tool_calls,
        sample: completion.sample,
        reasoning_tokens,
        ttft_ms: None,
        reported,
    })
}

// --------------------------------------------------------------- Adapter --

/// Local token estimate for one history message.
pub fn message_tokens(message: &ModelMessage) -> usize {
    match message {
        ModelMessage::System(text) | ModelMessage::User(text) => {
            crate::compaction::estimate_tokens(text)
        }
        ModelMessage::UserImages { text, images } => crate::compaction::estimate_tokens(text)
            .saturating_add(images.len().saturating_mul(crate::compaction::IMAGE_TOKENS)),
        ModelMessage::ToolResult { output, .. } => crate::compaction::estimate_tokens(output),
        ModelMessage::Assistant { text, tool_calls } => {
            crate::compaction::estimate_tokens(text)
                + crate::compaction::estimate_tokens(
                    &serde_json::to_string(tool_calls).unwrap_or_default(),
                )
        }
    }
}

/// Model turns allowed in one chat run before it is stopped.
pub const MAX_TURNS: usize = 25;

/// What the adapter observed across all turns of one run.
#[derive(Debug, Clone, Default)]
pub struct AdapterRecord {
    /// Answer text of the latest turn: the final answer when the loop ends.
    pub last_text: String,
    /// Reasoning across every turn, in order.
    pub thinking: String,
    pub sample: UsageSample,
    pub turns: usize,
    pub requests: u64,
    pub errors: u64,
    pub reasoning_tokens: u64,
    pub ttft_ms: Option<u64>,
    pub model: String,
    /// Context occupancy at the latest request (not a sum across turns).
    pub context_tokens: u64,
    pub context_estimated: bool,
    /// Times the loop compacted the history during this run.
    pub compactions: u64,
    /// Messages sent with the previous request; a shorter history means the
    /// loop compacted it.
    last_len: usize,
    meter: crate::turn_meter::Reading,
}

/// Where the adapter stores each context measurement.
pub struct ContextSink {
    pub ledger: Arc<crate::usage::UsageLedger>,
    pub scope: String,
    pub scope_id: String,
}

/// A real provider behind the agent loop's `ModelAdapter` trait.
pub struct ProviderAdapter {
    initial_route: InferenceRoute,
    active: Mutex<ActiveTarget>,
    fallback: Option<Failover>,
    fixed_target: Option<FixedTarget>,
    tools: Vec<Value>,
    events: Option<Mutex<mpsc::Sender<ChatEvent>>>,
    observer: Option<Arc<dyn Fn(ChatEvent) + Send + Sync>>,
    record: Arc<Mutex<AdapterRecord>>,
    context_sink: Option<ContextSink>,
    cancellation: Option<crate::subagents::Cancellation>,
    admitted_provider_store: Option<Arc<ProviderStore>>,
    transport_retries: bool,
    partial: Mutex<String>,
}

struct ActiveTarget {
    provider: ProviderConfig,
    secret: Option<String>,
    permit: Option<OwnedPermit>,
    remaining: VecDeque<ModelTarget>,
    usage: Vec<ModelUsage>,
}

pub(crate) struct Failover {
    pub providers: Arc<ProviderStore>,
    pub gate: Arc<ConcurrencyGate>,
    pub local_only: bool,
}

struct FixedTarget {
    gate: Arc<ConcurrencyGate>,
    no_proxy: bool,
}

fn label(provider: &ProviderConfig) -> String {
    format!("{}:{}", provider.name, provider.model)
}

fn accumulate(
    sample: &mut UsageSample,
    turn: &UsageSample,
    protocol: ProviderProtocol,
    first: bool,
) {
    sample.cost = if first {
        turn.cost
    } else {
        sample.cost.zip(turn.cost).map(|(a, b)| a + b)
    };
    sample.input_tokens += if protocol == ProviderProtocol::Anthropic {
        turn.input_tokens
    } else {
        turn.input_tokens
            .saturating_sub(turn.cache_read_tokens)
            .saturating_sub(turn.cache_write_tokens)
    };
    sample.output_tokens += turn.output_tokens;
    sample.cache_read_tokens += turn.cache_read_tokens;
    sample.cache_write_tokens += turn.cache_write_tokens;
    sample.latency_ms += turn.latency_ms;
}

fn empty_usage(provider: &ProviderConfig) -> ModelUsage {
    ModelUsage {
        provider: provider.clone(),
        sample: UsageSample::default(),
        metrics: Default::default(),
        turns: 0,
    }
}

impl ProviderAdapter {
    pub fn new(
        provider: ProviderConfig,
        secret: Option<String>,
        tools: Vec<Value>,
        events: Option<mpsc::Sender<ChatEvent>>,
    ) -> Self {
        let initial_route = Self::route_for(&provider);
        let usage = vec![empty_usage(&provider)];
        let model = label(&provider);
        Self {
            initial_route,
            active: Mutex::new(ActiveTarget {
                provider,
                secret,
                permit: None,
                remaining: VecDeque::new(),
                usage,
            }),
            fallback: None,
            fixed_target: None,
            tools,
            events: events.map(Mutex::new),
            record: Arc::new(Mutex::new(AdapterRecord {
                model,
                ..Default::default()
            })),
            context_sink: None,
            cancellation: None,
            admitted_provider_store: None,
            transport_retries: true,
            partial: Mutex::new(String::new()),
            observer: None,
        }
    }

    pub(crate) fn with_failover(
        mut self,
        permit: impl Into<Option<OwnedPermit>>,
        failover: Failover,
        remaining: Vec<ModelTarget>,
    ) -> Self {
        let active = self.active.get_mut().expect("new adapter");
        let mut seen = HashSet::from([(active.provider.id.clone(), active.provider.model.clone())]);
        active.remaining = remaining
            .into_iter()
            .filter(|target| seen.insert((target.provider_id.clone(), target.model.clone())))
            .collect();
        active.permit = permit.into();
        self.fallback = Some(failover);
        self.fixed_target = None;
        self
    }

    pub(crate) fn with_admitted_provider_check(mut self, providers: Arc<ProviderStore>) -> Self {
        self.admitted_provider_store = Some(providers);
        self
    }

    /// Keep the admitted target and credential for this automatic worker phase.
    /// Reacquire the same provider after a tool yields its slot; do not reload
    /// credentials, retry transport, or switch to a mutable alternate target.
    pub(crate) fn with_fixed_target(
        mut self,
        permit: OwnedPermit,
        gate: Arc<ConcurrencyGate>,
        no_proxy: bool,
    ) -> Self {
        let active = self.active.get_mut().expect("new adapter");
        active.remaining.clear();
        active.permit = Some(permit);
        self.fallback = None;
        self.fixed_target = Some(FixedTarget { gate, no_proxy });
        self.transport_retries = false;
        self
    }

    pub(crate) fn with_cancellation(
        mut self,
        cancellation: crate::subagents::Cancellation,
    ) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    pub(crate) fn with_observer(mut self, observer: Arc<dyn Fn(ChatEvent) + Send + Sync>) -> Self {
        self.observer = Some(observer);
        self
    }

    pub(crate) fn without_transport_retries(mut self) -> Self {
        // One actual request per budgeted model call. Retrying a child
        // requires a new, budget-checked card attempt.
        self.transport_retries = false;
        self
    }

    fn cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(|token| token.reason().is_some())
    }

    fn check_cancelled(&self) -> Result<(), AgentError> {
        if let Some(reason) = self.cancellation.as_ref().and_then(|token| token.reason()) {
            return Err(AgentError::Tool(reason.into()));
        }
        Ok(())
    }

    /// Persist each context measurement as the latest snapshot of a scope.
    pub fn with_context_sink(mut self, sink: ContextSink) -> Self {
        self.context_sink = Some(sink);
        self
    }

    /// Context window of the configured model, when known.
    pub fn window(&self) -> Option<u64> {
        let active = self.active.lock().ok()?;
        active.provider.context_window(&active.provider.model)
    }

    /// Shared view of the run; read it after the loop returns.
    pub fn record(&self) -> Arc<Mutex<AdapterRecord>> {
        Arc::clone(&self.record)
    }

    /// The loop route for this provider: local providers run on the host.
    pub fn route_for(provider: &ProviderConfig) -> InferenceRoute {
        match provider.kind {
            ProviderKind::Local => InferenceRoute::Local,
            _ => InferenceRoute::Hosted,
        }
    }
}

impl ModelAdapter for ProviderAdapter {
    fn route(&self) -> InferenceRoute {
        self.initial_route
    }

    fn take_partial(&self) -> String {
        self.partial
            .lock()
            .map(|mut text| std::mem::take(&mut *text))
            .unwrap_or_default()
    }

    fn yield_provider(&self) {
        if let Ok(mut active) = self.active.lock() {
            drop(active.permit.take());
        }
    }

    fn accepts_images(&self) -> bool {
        self.active
            .lock()
            .is_ok_and(|active| active.provider.accepts_images(&active.provider.model))
    }

    fn model_usage(&self) -> Option<Vec<ModelUsage>> {
        self.active.lock().ok().map(|active| active.usage.clone())
    }

    fn context_budget(&self) -> Option<usize> {
        Some(
            self.window()
                .map(|window| (window as usize).saturating_mul(3) / 4)
                .unwrap_or(96_000),
        )
    }

    fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
        let active = self.active.lock().ok()?;
        let provider = &active.provider;
        let tool_tokens =
            crate::compaction::estimate_tokens(&serde_json::to_string(&self.tools).ok()?);
        Some((
            provider.model.clone(),
            provider.context_window(&provider.model),
            tool_tokens,
        ))
    }

    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.infer_with_spending(messages, None)
    }

    fn records_requests(&self) -> bool {
        true
    }

    fn infer_with_spending(
        &self,
        messages: &[ModelMessage],
        spending: Option<&crate::spending::RunSpend<'_>>,
    ) -> Result<ModelResponse, AgentError> {
        self.check_cancelled()?;
        self.take_partial();
        // The agent loop has no turn limit of its own; a model that keeps
        // calling tools is stopped here with an honest error.
        if self
            .record
            .lock()
            .map(|record| record.turns >= MAX_TURNS)
            .unwrap_or(false)
        {
            return Err(AgentError::Tool(format!(
                "stopped after {MAX_TURNS} model turns without a final answer"
            )));
        }
        let events = self
            .events
            .as_ref()
            .and_then(|sender| sender.lock().ok().map(|sender| sender.clone()));
        let mut sink = |event: ChatEvent| {
            if self.cancelled() {
                return;
            }
            if let ChatEvent::Delta(text) = &event {
                if let Ok(mut partial) = self.partial.lock() {
                    partial.push_str(text);
                }
            }
            if let Some(sender) = &events {
                let _ = sender.send(event.clone());
            }
            if let Some(observer) = &self.observer {
                observer(event);
            }
        };
        let mut active = self
            .active
            .lock()
            .map_err(|err| AgentError::Tool(err.to_string()))?;
        let gate = self
            .fixed_target
            .as_ref()
            .map(|fixed| &fixed.gate)
            .or_else(|| self.fallback.as_ref().map(|failover| &failover.gate));
        if let Some(gate) = gate.filter(|_| active.permit.is_none()) {
            let deadline = Instant::now() + Duration::from_secs(45);
            loop {
                self.check_cancelled()?;
                let wait = deadline.saturating_duration_since(Instant::now());
                match gate.acquire_owned(&active.provider.id, wait.min(Duration::from_millis(100)))
                {
                    Ok(permit) => {
                        active.permit = Some(permit);
                        break;
                    }
                    Err(crate::concurrency::GateError::Busy { .. }) if !wait.is_zero() => continue,
                    Err(err) => return Err(AgentError::Tool(err.to_string())),
                }
            }
        }
        let mut retries = 0;
        let io = match &self.fixed_target {
            Some(fixed) => {
                let mut client = RequestIo::provider_client().retry(reqwest::retry::never());
                if fixed.no_proxy {
                    client = client.no_proxy();
                }
                RequestIo::build(self.cancellation.as_ref(), client, None)
            }
            None => RequestIo::new(self.cancellation.as_ref()),
        }
        .map_err(|err| AgentError::Tool(err.to_string()))?;
        let turn = loop {
            self.check_cancelled()?;
            if active.provider.auth.oauth_preset().is_some() {
                if let Some(failover) = &self.fallback {
                    active.secret = Some(
                        failover
                            .providers
                            .oauth_access(&active.provider)
                            .map_err(|err| AgentError::Tool(err.to_string()))?,
                    );
                }
            }
            let request_id = spending.map(|s| s.begin(&active.provider)).transpose()?;
            if let Some(providers) = &self.admitted_provider_store {
                if let Err(error) = providers.check_admitted_provider(&active.provider) {
                    if let Some((spending, id)) = spending.zip(request_id.as_deref()) {
                        spending.finish(
                            id,
                            &UsageSample {
                                cost: Some(0.0),
                                ..Default::default()
                            },
                            crate::agent::InferenceMeasurements {
                                requests: 1,
                                errors: 1,
                                ..Default::default()
                            },
                        )?;
                    }
                    drop(active.permit.take());
                    return Err(AgentError::Tool(error.to_string()));
                }
            }
            let record = |sample: &UsageSample, metrics: crate::agent::InferenceMeasurements| {
                if let Some((spending, id)) = spending.zip(request_id.as_deref()) {
                    let mut normalized = UsageSample::default();
                    accumulate(&mut normalized, sample, active.provider.protocol, true);
                    spending.finish(id, &normalized, metrics)?;
                }
                Ok::<_, AgentError>(())
            };
            let started = Instant::now();
            match converse_with(
                &io,
                &active.provider,
                active.secret.as_deref(),
                messages,
                &self.tools,
                &mut sink,
            ) {
                Ok(turn) => {
                    record(
                        &turn.sample,
                        crate::agent::InferenceMeasurements {
                            requests: 1,
                            reasoning_tokens: turn.reasoning_tokens,
                            ttft_ms: turn.ttft_ms,
                            ..Default::default()
                        },
                    )?;
                    break turn;
                }
                Err(_) if self.cancelled() => {
                    let latency = (started.elapsed().as_millis() as u64).max(1);
                    let mut partial = io.partial_usage.take().unwrap_or_default();
                    let estimated = partial.input_tokens == 0
                        && partial.cache_read_tokens == 0
                        && partial.cache_write_tokens == 0;
                    if estimated {
                        let prompt = messages.iter().map(message_tokens).sum::<usize>()
                            + crate::compaction::estimate_tokens(
                                &serde_json::to_string(&self.tools).unwrap_or_default(),
                            );
                        partial.input_tokens = prompt as u64;
                    }
                    partial.latency_ms = latency;
                    record(
                        &partial,
                        crate::agent::InferenceMeasurements {
                            requests: 1,
                            errors: 1,
                            estimated,
                            ..Default::default()
                        },
                    )?;
                    let protocol = active.provider.protocol;
                    let usage = active.usage.last_mut().expect("active model usage");
                    usage.metrics.requests += 1;
                    usage.metrics.estimated |= estimated;
                    accumulate(&mut usage.sample, &partial, protocol, usage.turns == 0);
                    usage.turns += 1;
                    drop(active.permit.take());
                    return Err(AgentError::Tool(
                        self.cancellation
                            .as_ref()
                            .and_then(|token| token.reason())
                            .unwrap_or("interrupted by the operator")
                            .into(),
                    ));
                }
                Err(error) => {
                    let latency = (started.elapsed().as_millis() as u64).max(1);
                    record(
                        &UsageSample {
                            latency_ms: latency,
                            ..Default::default()
                        },
                        crate::agent::InferenceMeasurements {
                            requests: 1,
                            errors: 1,
                            ..Default::default()
                        },
                    )?;
                    let usage = active.usage.last_mut().expect("active model usage");
                    usage.metrics.requests += 1;
                    usage.metrics.errors += 1;
                    usage.sample.latency_ms += latency;
                    if let Ok(mut record) = self.record.lock() {
                        record.requests += 1;
                        record.errors += 1;
                        record.sample.latency_ms += latency;
                    }
                    if let (true, ChatModelError::Transient { retry_after, .. }) =
                        (self.transport_retries, &error)
                    {
                        let requested = retry_after.unwrap_or_default();
                        if retries < 2 && requested <= Duration::from_secs(30) {
                            let backoff = Duration::from_millis(100 * (1 << retries));
                            let deadline = Instant::now() + requested.max(backoff);
                            while Instant::now() < deadline {
                                self.check_cancelled()?;
                                std::thread::sleep(
                                    deadline
                                        .saturating_duration_since(Instant::now())
                                        .min(Duration::from_millis(100)),
                                );
                            }
                            retries += 1;
                            continue;
                        }
                        if let Some(failover) = &self.fallback {
                            // Release A before acquiring B, including when the
                            // next model uses the same provider's only slot.
                            drop(active.permit.take());
                            let images = messages
                                .iter()
                                .any(|message| matches!(message, ModelMessage::UserImages { .. }));
                            while let Some(target) = active.remaining.pop_front() {
                                let Ok(Some(mut provider)) =
                                    failover.providers.get(&target.provider_id)
                                else {
                                    continue;
                                };
                                provider.model = target.model;
                                if !provider.enabled
                                    || !provider
                                        .endpoint
                                        .as_deref()
                                        .is_some_and(|url| !url.trim().is_empty())
                                    || (failover.local_only && provider.kind != ProviderKind::Local)
                                    || (images && !provider.accepts_images(&provider.model))
                                {
                                    continue;
                                }
                                let secret = match failover.providers.resolve_secret(&provider.id) {
                                    Ok(secret) => secret,
                                    Err(err) if provider.auth.oauth_preset().is_some() => {
                                        return Err(AgentError::Tool(err.to_string()))
                                    }
                                    Err(_) => continue,
                                };
                                if provider.auth != crate::provider_config::AuthSource::None
                                    && !secret
                                        .as_deref()
                                        .is_some_and(|secret| !secret.trim().is_empty())
                                {
                                    continue;
                                }
                                let Ok(permit) = failover.gate.try_acquire_owned(&provider.id)
                                else {
                                    continue;
                                };
                                let from = label(&active.provider);
                                let to = label(&provider);
                                // Only bounded, redacted provider errors enter
                                // the transcript, trace and SSE.
                                let reason = crate::traces::TraceStore::redact(&error.to_string())
                                    .chars()
                                    .take(400)
                                    .collect();
                                active.usage.push(empty_usage(&provider));
                                active.provider = provider;
                                active.secret = secret;
                                active.permit = Some(permit);
                                if let Ok(mut record) = self.record.lock() {
                                    record.model = to.clone();
                                }
                                return Ok(ModelResponse::ModelSwitched { from, to, reason });
                            }
                        }
                    }
                    return Err(AgentError::Tool(error.to_string()));
                }
            }
        };
        let protocol = active.provider.protocol;
        let window = active.provider.context_window(&active.provider.model);
        let usage = active.usage.last_mut().expect("active model usage");
        if usage.turns == 0 {
            usage.metrics.ttft_ms = turn.ttft_ms;
        }
        usage.metrics.requests += 1;
        usage.metrics.reasoning_tokens += turn.reasoning_tokens;
        accumulate(&mut usage.sample, &turn.sample, protocol, usage.turns == 0);
        usage.turns += 1;
        // Context occupancy of this request. Providers that report usage give
        // the real prompt size; otherwise count locally and say so.
        let (context_tokens, estimated) = if turn.sample.input_tokens > 0
            || turn.sample.output_tokens > 0
            || turn.sample.cache_read_tokens > 0
            || turn.sample.cache_write_tokens > 0
        {
            (
                // OpenAI's prompt_tokens already include cached tokens;
                // Anthropic reports cache reads apart from input_tokens.
                turn.sample.input_tokens
                    + if protocol == ProviderProtocol::Anthropic {
                        turn.sample.cache_read_tokens + turn.sample.cache_write_tokens
                    } else {
                        0
                    }
                    + turn.sample.output_tokens,
                false,
            )
        } else {
            let prompt: usize = messages.iter().map(message_tokens).sum::<usize>()
                + crate::compaction::estimate_tokens(
                    &serde_json::to_string(&self.tools).unwrap_or_default(),
                );
            let reply = crate::compaction::estimate_tokens(&turn.text)
                + crate::compaction::estimate_tokens(
                    &serde_json::to_string(&turn.tool_calls).unwrap_or_default(),
                );
            ((prompt + reply) as u64, true)
        };
        let compactions;
        {
            let mut record = self
                .record
                .lock()
                .map_err(|err| AgentError::Tool(err.to_string()))?;
            if record.last_len > 0 && messages.len() < record.last_len {
                record.compactions += 1;
            }
            record.last_len = messages.len();
            record.context_tokens = context_tokens;
            record.context_estimated = estimated;
            compactions = record.compactions;
        }
        sink(ChatEvent::Context {
            tokens: context_tokens,
            window,
            estimated,
            compactions,
        });
        if let Some(target) = &self.context_sink {
            let _ = target
                .ledger
                .record_context(&crate::usage::ContextSnapshot {
                    scope: target.scope.clone(),
                    scope_id: target.scope_id.clone(),
                    model: active.provider.model.clone(),
                    tokens: context_tokens,
                    window,
                    estimated,
                    compactions,
                    recorded_at: chrono::Utc::now(),
                });
        }
        {
            let mut record = self
                .record
                .lock()
                .map_err(|err| AgentError::Tool(err.to_string()))?;
            record.last_text = turn.text.clone();
            if !turn.thinking.is_empty() {
                if !record.thinking.is_empty() {
                    record.thinking.push_str("\n\n");
                }
                record.thinking.push_str(&turn.thinking);
            }
            let first_request = record.turns == 0;
            if first_request {
                record.ttft_ms = turn.ttft_ms;
            }
            record.requests += 1;
            record.reasoning_tokens += turn.reasoning_tokens;
            accumulate(&mut record.sample, &turn.sample, protocol, first_request);
            let sum = |prior: Option<u64>, value: u64, reported: bool| {
                if reported {
                    if first_request {
                        Some(value)
                    } else {
                        prior.map(|n| n.saturating_add(value))
                    }
                } else {
                    None
                }
            };
            let input = if protocol == ProviderProtocol::Anthropic {
                turn.sample
                    .input_tokens
                    .saturating_add(turn.sample.cache_read_tokens)
                    .saturating_add(turn.sample.cache_write_tokens)
            } else {
                turn.sample.input_tokens
            };
            record.meter = crate::turn_meter::Reading {
                context: Some(context_tokens),
                estimated,
                window,
                input: sum(record.meter.input, input, turn.reported.input),
                cached: sum(
                    record.meter.cached,
                    turn.sample.cache_read_tokens,
                    turn.reported.cached,
                ),
                output: sum(
                    record.meter.output,
                    turn.sample.output_tokens,
                    turn.reported.output,
                ),
                cost: record.sample.cost,
            };
            record.turns += 1;
        }
        Ok(if turn.tool_calls.is_empty() {
            ModelResponse::Text(turn.text)
        } else {
            ModelResponse::ToolCalls(turn.tool_calls)
        })
    }

    fn sample(&self) -> UsageSample {
        self.record
            .lock()
            .map(|record| record.sample.clone())
            .unwrap_or_default()
    }

    fn meter_reading(&self) -> crate::turn_meter::Reading {
        self.record
            .lock()
            .map(|record| record.meter)
            .unwrap_or_default()
    }
}
