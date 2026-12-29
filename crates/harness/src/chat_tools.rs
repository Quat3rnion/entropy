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

mod wire;

use crate::agent::{
    AgentError, InferenceRoute, ModelAdapter, ModelMessage, ModelResponse, ModelUsage, Phase,
    Reply, StopKind, ToolCall,
};
use crate::chat_model::{
    classify_failure, join_url, read_sse_lines, retry_stance, Accumulator, ChatEvent,
    ChatModelError, FailureKind,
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
    /// The provider ended this turn at its output-token limit. The text and
    /// any tool calls are partial and must not be treated as a usable reply.
    pub truncated: bool,
    pub stop: StopKind,
    reply: Reply,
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

/// Recursively normalize a JSON Schema node so array properties always declare
/// `items` and object nodes without `properties` declare an empty object map.
fn normalize_schema_node(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if obj.get("type").and_then(Value::as_str) == Some("array") && !obj.contains_key("items") {
        obj.insert("items".into(), json!({"type": "string"}));
    }
    if obj.get("type").and_then(Value::as_str) == Some("object")
        && !obj.contains_key("properties")
        && !obj.contains_key("additionalProperties")
    {
        obj.insert("properties".into(), json!({}));
    }
    if let Some(properties) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        for prop in properties.values_mut() {
            normalize_schema_node(prop);
        }
    }
    if let Some(items) = obj.get_mut("items") {
        normalize_schema_node(items);
    }
    for combiner in ["oneOf", "anyOf", "allOf"] {
        if let Some(list) = obj.get_mut(combiner).and_then(Value::as_array_mut) {
            for branch in list {
                normalize_schema_node(branch);
            }
        }
    }
}

/// Sanitize a JSON Schema for older Gemini `parameters` (OpenAPI 3.0 subset)
/// or strict grammar engines that reject union types, `oneOf`, or validation
/// keywords like `additionalProperties` / `default` / `maxLength`.
fn sanitize_plain_schema(node: &Value) -> Value {
    let Some(obj) = node.as_object() else {
        return node.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, value) in obj {
        match key.as_str() {
            "additionalProperties"
            | "default"
            | "minItems"
            | "maxItems"
            | "maxLength"
            | "minLength"
            | "minimum"
            | "maximum"
            | "oneOf"
            | "anyOf"
            | "allOf" => continue,
            "type" => {
                if let Some(types) = value.as_array() {
                    let chosen = if types.iter().any(|t| t == "string") {
                        "string"
                    } else {
                        types.first().and_then(Value::as_str).unwrap_or("string")
                    };
                    out.insert(key.clone(), json!(chosen));
                } else {
                    out.insert(key.clone(), value.clone());
                }
            }
            "properties" => {
                if let Some(props) = value.as_object() {
                    let sanitized: serde_json::Map<String, Value> = props
                        .iter()
                        .map(|(k, v)| (k.clone(), sanitize_plain_schema(v)))
                        .collect();
                    out.insert(key.clone(), Value::Object(sanitized));
                }
            }
            "items" => {
                out.insert(key.clone(), sanitize_plain_schema(value));
            }
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    if !out.contains_key("type") {
        if out.contains_key("properties") {
            out.insert("type".into(), json!("object"));
        } else if out.contains_key("items") {
            out.insert("type".into(), json!("array"));
        } else {
            out.insert("type".into(), json!("string"));
        }
    }
    Value::Object(out)
}

/// Tool schemas in our neutral shape ({name, description, input_schema}) with
/// nested array/object properties normalized for all providers.
fn normalized(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let mut tool = tool.clone();
            if let Some(schema) = tool.get_mut("input_schema") {
                normalize_schema_node(schema);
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

/// Parse streamed/returned tool call arguments, unwrapping markdown code
/// fences and double-encoded JSON strings that local models sometimes emit.
fn parse_arguments(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    let candidate = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.trim().strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    match serde_json::from_str::<Value>(candidate) {
        Ok(Value::String(inner)) => {
            let inner_trimmed = inner.trim();
            if inner_trimmed.starts_with('{') && inner_trimmed.ends_with('}') {
                serde_json::from_str::<Value>(inner_trimmed)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({ "_raw": raw }))
            } else {
                json!({ "_raw": raw })
            }
        }
        Ok(value) => value,
        Err(_) => json!({ "_raw": raw }),
    }
}

fn is_event_stream(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

/// Provider items go back only to the provider and model that made them.
fn replay_key(provider: &ProviderConfig) -> String {
    format!("{}\n{}", provider.id, provider.model)
}

/// The saved thinking level of the model. Bounded model-only requests keep
/// the provider default.
fn effort<'a>(io: &RequestIo<'_>, provider: &'a ProviderConfig) -> Option<&'a str> {
    let level = provider
        .reasoning_effort_for(&provider.model)
        .filter(|_| io.response_limit.is_none());
    // Protocols differ in their lowest and highest values.
    let level = level.map(|level| match (provider.protocol, level) {
        _ if oauth::vendor(provider) == Some(Vendor::Codex) => level,
        (ProviderProtocol::Anthropic, "none" | "minimal") => "low",
        (ProviderProtocol::Gemini, "none") => "minimal",
        (ProviderProtocol::Gemini, "max") => "xhigh",
        _ => level,
    });
    io.effort.replace(level.map(str::to_owned));
    level
}

/// A refusal that names the thinking level parameter, with the provider's own
/// reason.
fn effort_refusal(level: &str, body: &[u8], secret: Option<&str>) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let reason = [&body["error"]["message"], &body["detail"], &body["message"]]
        .into_iter()
        .find_map(Value::as_str)?;
    let param = body["error"]["param"].as_str().unwrap_or_default();
    [
        "reasoning_effort",
        "reasoning.effort",
        "output_config",
        "thinkingLevel",
        "thinking_level",
    ]
    .iter()
    .any(|name| param.contains(name) || reason.contains(name))
    .then(|| {
        let reason: String = redact_error(reason.as_bytes(), secret)
            .chars()
            .take(300)
            .collect();
        format!("HTTP 400: the provider refused the thinking level '{level}': {reason}")
    })
}

/// A refusal that names the context window or prompt length, reduced to a
/// canonical message so the agent loop can compact and retry once without
/// echoing any raw provider error body.
fn context_length_refusal(status: u16, body: &[u8]) -> Option<String> {
    if !matches!(status, 400 | 413 | 422) {
        return None;
    }
    let text =
        String::from_utf8_lossy(&body[..body.len().min(ERROR_SNIPPET_BYTES)]).to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "prompt too long",
        "prompt does not fit",
        "input is too long",
        "exceeds the maximum number of tokens",
        "too many tokens",
        "exceed_context_size_error",
        "request too large",
        "token count exceeds",
        "context window exceeded",
        "exceeds context",
    ]
    .iter()
    .any(|marker| text.contains(marker))
    .then(|| format!("HTTP {status}: context_length_exceeded"))
}

fn request_status_error(
    io: &RequestIo<'_>,
    mut response: reqwest::Response,
    secret: Option<&str>,
) -> ChatModelError {
    let status = response.status().as_u16();
    // Not a timeout, a conflict or a server or gateway error: after those the
    // request can have run.
    io.refused
        .set(matches!(status, 400..=404 | 413 | 422 | 429));
    let should_retry = retry_stance(response.headers());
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
    // Errors may echo credentials or input. Inspect only a short prefix for
    // classification, never include it in the resulting error.
    let mut snippet = io.peeked.take();
    if matches!(status, 400 | 402 | 403 | 413 | 422 | 429) || status >= 500 {
        read_snippet(io, &mut response, &mut snippet);
    }
    let message = format!("HTTP {status}");
    let kind = classify_failure(Some(status), &redact_error(&snippet, secret));
    // An explicit "do not retry" on a 5xx is a hard stop: the request may
    // have run, so the outcome is never re-sent, even before the first
    // event. A plain 500 stays transient and a gateway timeout stays Unknown
    // unless it states a Retry-After, which is carried into the delay below
    // (see classify_failure).
    if status >= 500 && should_retry == Some(false) {
        return ChatModelError::RetryRefused {
            status,
            rejected_before_inference: false,
        };
    }
    // The header forbids another request to this target. It does not hide
    // what the rejection means: quota and credential errors keep their kind,
    // so a fallback can take over or the card blocks with its real reason.
    if should_retry == Some(false)
        && matches!(
            kind,
            FailureKind::Transient | FailureKind::QuotaRateLimited(_) | FailureKind::Permanent
        )
    {
        return ChatModelError::RetryRefused {
            status,
            rejected_before_inference: matches!(kind, FailureKind::QuotaRateLimited(_))
                || status == 401
                || status == 402,
        };
    }
    match kind {
        FailureKind::Quota | FailureKind::QuotaRejected => ChatModelError::Quota {
            partial: false,
            rejected_before_inference: kind == FailureKind::QuotaRejected,
        },
        FailureKind::Auth => ChatModelError::Auth(status),
        // A gateway 5xx the client cannot prove did not run (502/504, or a
        // 5xx timeout_error body). Without a stated Retry-After it stays
        // Unknown; with one the delay must not be lost, but the request may
        // still have run: GatewayRetryAfter keeps that uncertainty explicit,
        // so the durable card-run adapter never re-sends it or fails it
        // over, exactly as it treated a plain Unknown. The streaming retry
        // loop, which re-sends only when nothing was received, still reads
        // the delay and refuses a wait beyond the budget.
        FailureKind::Unknown if status >= 500 => match retry_after {
            Some(retry_after) => ChatModelError::GatewayRetryAfter { retry_after },
            None => ChatModelError::Unknown,
        },
        FailureKind::Unknown => ChatModelError::Unknown,
        FailureKind::Policy => ChatModelError::Policy,
        FailureKind::QuotaRateLimited(provider_delay) => ChatModelError::Transient {
            message,
            retry_after: retry_after.max(provider_delay),
            rejected_before_inference: true,
        },
        FailureKind::Transient => ChatModelError::Transient {
            message,
            retry_after,
            rejected_before_inference: status == 402,
        },
        FailureKind::Permanent if should_retry == Some(true) => ChatModelError::Transient {
            message,
            retry_after,
            rejected_before_inference: false,
        },
        FailureKind::Permanent => ChatModelError::Http(
            (status == 400)
                .then(|| io.effort.borrow().clone())
                .flatten()
                .and_then(|level| effort_refusal(&level, &snippet, secret))
                .or_else(|| context_length_refusal(status, &snippet))
                .unwrap_or(message),
        ),
    }
}

const ERROR_SNIPPET_BYTES: usize = 4096;

fn read_snippet(io: &RequestIo<'_>, response: &mut reqwest::Response, snippet: &mut Vec<u8>) {
    let _ = io.run_cancellable(|| async {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while snippet.len() < ERROR_SNIPPET_BYTES {
                let Ok(Some(chunk)) = response.chunk().await else {
                    break;
                };
                snippet.extend_from_slice(
                    &chunk[..chunk.len().min(ERROR_SNIPPET_BYTES - snippet.len())],
                );
            }
        })
        .await;
        Ok(())
    });
}

/// The retry policy saved on one provider: extra attempts after the first and
/// the first backoff step. Unset means one attempt, the same reading every
/// other request path uses.
#[derive(Clone, Copy)]
struct RetryPolicy {
    max: u32,
    base: Duration,
}

impl RetryPolicy {
    fn of(provider: &ProviderConfig) -> Self {
        Self {
            max: provider.max_retries.unwrap_or(0),
            base: Duration::from_millis(provider.retry_base_delay_ms.unwrap_or(500)),
        }
    }
}

fn redact_error(data: &[u8], secret: Option<&str>) -> String {
    let text = String::from_utf8_lossy(&data[..data.len().min(ERROR_SNIPPET_BYTES)]);
    let text = match secret.filter(|secret| !secret.is_empty()) {
        Some(secret) => text.replace(secret, "[redacted]"),
        None => text.into_owned(),
    };
    crate::traces::TraceStore::redact(&text)
}

fn stream_failure(error: &Value, data: &str, secret: Option<&str>) -> ChatModelError {
    let status = error["code"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        .filter(|code| (400..600).contains(code));
    if let Some(message) = context_length_refusal(status.unwrap_or(400), data.as_bytes()) {
        return ChatModelError::Http(message);
    }
    match classify_failure(status, &redact_error(data.as_bytes(), secret)) {
        FailureKind::Quota | FailureKind::QuotaRejected => ChatModelError::Quota {
            partial: true,
            rejected_before_inference: false,
        },
        FailureKind::Policy => ChatModelError::Policy,
        _ => ChatModelError::StreamIncomplete,
    }
}

fn retry_delay(retry: u32, retry_after: Option<Duration>, policy: RetryPolicy) -> Duration {
    let backoff = crate::chat_model::retry_backoff(policy.base, retry + 1);
    let requested = retry_after.unwrap_or_default();
    requested.max(backoff)
}

fn transient_delay(error: &ChatModelError, retry: u32, policy: RetryPolicy) -> Option<Duration> {
    if retry >= policy.max {
        return None;
    }
    match error {
        ChatModelError::NotSent => Some(retry_delay(retry, None, policy)),
        ChatModelError::Transient { retry_after, .. }
            if retry_after.is_none_or(|delay| delay <= crate::chat_model::MAX_RETRY_AFTER) =>
        {
            Some(retry_delay(retry, *retry_after, policy))
        }
        _ => None,
    }
}

pub(crate) fn local_recovery_pinned(
    state: &std::path::Path,
    project: &str,
    provider: &ProviderConfig,
) -> bool {
    provider.kind == ProviderKind::Local
        && provider.protocol == ProviderProtocol::OpenAI
        && std::fs::read(state.join("worker-connection-recovery.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, String>>(&bytes).ok())
            .is_some_and(|pins| pins.get(project) == Some(&provider.id))
}

fn reconnect_delay(error: &ChatModelError, output: bool, retries: u32) -> Option<Duration> {
    if output || !matches!(error, ChatModelError::NotSent) {
        return None;
    }
    let wait = crate::chat_model::retry_backoff(Duration::from_secs(1), retries.saturating_add(1))
        .min(Duration::from_secs(10));
    Some(wait)
}

fn wait_for_retry(
    delay: Duration,
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<(), AgentError> {
    let deadline = Instant::now() + delay;
    loop {
        if let Some(reason) = cancellation.and_then(|token| token.reason()) {
            return Err(AgentError::Tool(reason.into()));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// The longest wait for the first byte of a stream and between two of them. A
/// local server can need long for a large prompt.
const STREAM_IDLE: Duration = Duration::from_secs(900);
/// Keep-alive lines reset the idle limit, so a stream has a total limit too.
const STREAM_TOTAL: Duration = Duration::from_secs(6 * 3600);
/// The total limit of a maintenance turn, which nothing can stop.
const ONE_SHOT_TOTAL: Duration = Duration::from_secs(30 * 60);

/// The client of a streamed reply. A long answer of a slow model needs an idle
/// limit per read and a wide total limit. A configured request timeout stays
/// the limit of the whole request.
fn stream_client(
    provider: Option<&ProviderConfig>,
    idle: Duration,
    total: Duration,
) -> reqwest::ClientBuilder {
    let configured = provider
        .and_then(|provider| provider.request_timeout_secs)
        .is_some_and(|secs| secs > 0);
    // `provider_client` puts the configured value in place of the default.
    let builder = provider_client(provider, Duration::from_secs(20), Some(total));
    if configured {
        builder
    } else {
        builder.read_timeout(idle)
    }
}

/// Build a provider HTTP client with the given connect timeout and default
/// whole-request timeout. A provider's `request_timeout_secs` and local-endpoint
/// TLS opt-in are applied on top; a provider that sets neither keeps the
/// defaults, so it is unchanged until configured. Callers that need `no_proxy`
/// apply it to the returned builder. This is the single place every inference
/// path selects its client, so a configured provider is honoured everywhere.
fn provider_client(
    provider: Option<&ProviderConfig>,
    connect: Duration,
    default: Option<Duration>,
) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    if let Some(default) = default {
        builder = builder.timeout(default);
    }
    if let Some(provider) = provider {
        if let Some(secs) = provider.request_timeout_secs.filter(|secs| *secs > 0) {
            builder = builder.timeout(Duration::from_secs(secs));
        }
        if provider.tls_skip_verify && provider.kind == ProviderKind::Local {
            builder = builder.danger_accept_invalid_certs(true);
        }
    }
    builder
}

// SSE repeats the provider's JSON envelope for each token. Allow up to
// 1 KiB per requested token on average, without relaxing the plain JSON cap.
const MODEL_ONLY_STREAM_BYTES: usize = 2 * 1024 * 1024;

/// A synchronous facade for the provider request and its body. Dropping the
/// selected I/O future on Stop closes our stream without abandoning a thread.
struct RequestIo<'a> {
    response_format: Option<Value>,
    runtime: tokio::runtime::Runtime,
    client: reqwest::Client,
    cancellation: Option<&'a crate::subagents::Cancellation>,
    partial_usage: std::cell::RefCell<Option<UsageSample>>,
    response_limit: Option<usize>,
    stream_limit_hit: std::cell::Cell<bool>,
    unexpected_output: std::cell::Cell<bool>,
    /// The last HTTP answer refused the request before a model worked on it.
    refused: std::cell::Cell<bool>,
    /// The thinking level of the request in flight.
    effort: std::cell::RefCell<Option<String>>,
    /// The provider refused replayed items: leave them out.
    no_replay: std::cell::Cell<bool>,
    /// Error text already read from the answer in hand.
    peeked: std::cell::RefCell<Vec<u8>>,
    /// The request form and state of the run that sends this request.
    wire: std::cell::RefCell<wire::Wire>,
}

impl<'a> RequestIo<'a> {
    /// The shared inference client: the provider's request timeout and
    /// local-endpoint TLS opt-in are applied; unset settings keep the
    /// streaming defaults, so no provider changes behaviour until configured.
    fn provider_client_for(provider: Option<&ProviderConfig>) -> reqwest::ClientBuilder {
        stream_client(provider, STREAM_IDLE, STREAM_TOTAL)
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
            response_format: None,
            client: client.build().map_err(transport_error)?,
            cancellation,
            partial_usage: Default::default(),
            response_limit,
            stream_limit_hit: Default::default(),
            unexpected_output: Default::default(),
            refused: Default::default(),
            effort: Default::default(),
            no_replay: Default::default(),
            peeked: Default::default(),
            wire: Default::default(),
        })
    }

    fn run<T, F: Future<Output = Result<T, reqwest::Error>>>(
        &self,
        request: impl FnOnce() -> F,
    ) -> Result<T, ChatModelError> {
        self.run_cancellable(|| async { request().await.map_err(transport_error) })
    }

    fn run_cancellable<T, F: Future<Output = Result<T, ChatModelError>>>(
        &self,
        request: impl FnOnce() -> F,
    ) -> Result<T, ChatModelError> {
        self.runtime.block_on(async {
            let request = request();
            let Some(token) = self.cancellation else {
                return request.await;
            };
            let mut request = std::pin::pin!(request);
            let mut wake = tokio::time::interval(Duration::from_millis(50));
            poll_fn(|cx| {
                if let Some(reason) = token.reason() {
                    return Poll::Ready(Err(ChatModelError::Http(reason.into())));
                }
                // Tick again even when the socket has no new data to wake us.
                while wake.poll_tick(cx).is_ready() {}
                request.as_mut().poll(cx)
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
        on_data: impl FnMut(Option<&str>, &str) -> Result<(), ChatModelError>,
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
                    self.remaining = self.remaining.checked_sub(chunk.len()).ok_or_else(|| {
                        // Protocol completion checks otherwise collapse read
                        // failures into a missing completion marker.
                        self.io.stream_limit_hit.set(true);
                        io::Error::other("Provider response is too large.")
                    })?;
                    self.pending = Cursor::new(chunk.to_vec());
                }
            }
        }
        read_sse_lines(
            io::BufReader::new(ResponseRead {
                io: self,
                response,
                pending: Cursor::default(),
                remaining: self
                    .response_limit
                    .map_or(usize::MAX, |_| MODEL_ONLY_STREAM_BYTES),
            }),
            on_data,
        )
    }

    fn capture_partial(&self, sample: &UsageSample) {
        self.partial_usage.replace(Some(sample.clone()));
    }
}

/// A single bounded text-only model request with no callbacks or follow-up.
/// The optional cancellation token guards the retry backoff only: a stopped
/// run ends the turn during the wait instead of sleeping through it.
pub(crate) struct ModelOnlyTurn {
    io: RequestIo<'static>,
    cancellation: Option<crate::subagents::Cancellation>,
    pub(crate) reconnect_unsent: bool,
}

#[derive(Debug)]
pub(crate) enum ModelOnlyRequestError {
    Unavailable,
    NotSent,
    RetryDenied,
    SpendingPaused,
    Accounting,
    Rejected(ChatModelError),
    /// The request may have run and was not retried. The category is safe to
    /// display; the provider body, URL, and token never are.
    Uncertain(ModelOnlyFailure, Option<UsageSample>),
}

/// A safe failure category for a request that may have run and was not
/// retried. It never carries the provider body, URL, or token: only the HTTP
/// status number may survive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelOnlyFailure {
    /// The provider answered an HTTP status. 5xx and above may have run
    /// server-side; the body stays hidden.
    HttpStatus(u16),
    /// The client stopped waiting; the request may have completed anyway.
    Timeout,
    /// The response stream ended before its completion marker.
    StreamIncomplete,
    StreamTooLarge,
    /// The response exceeded the size limit or could not be decoded.
    Response,
    /// The reply arrived but its usage could not be settled.
    Accounting,
    /// The failure kind is unknown; the request may have run.
    Unknown,
}

/// The HTTP status a bounded error message starts with, if any. Only the
/// status number survives; the rest of the message is a redacted snippet.
fn http_status_prefix(message: &str) -> Option<u16> {
    message
        .strip_prefix("HTTP ")?
        .split(':')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Map a post-send failure to a safe, displayable category.
fn failure_category(error: &ChatModelError) -> ModelOnlyFailure {
    use ChatModelError as C;
    match error {
        C::Timeout => ModelOnlyFailure::Timeout,
        C::Decode(_) => ModelOnlyFailure::Response,
        C::StreamIncomplete => ModelOnlyFailure::StreamIncomplete,
        C::Auth(status) | C::RetryRefused { status, .. } => ModelOnlyFailure::HttpStatus(*status),
        C::Http(message) | C::Transient { message, .. } => http_status_prefix(message)
            .map(ModelOnlyFailure::HttpStatus)
            .unwrap_or(ModelOnlyFailure::Unknown),
        _ => ModelOnlyFailure::Unknown,
    }
}

pub(crate) struct ModelOnlyReply {
    pub(crate) text: Option<String>,
    pub(crate) truncated: bool,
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
    pub(crate) fn with_json_schema(mut self, schema: Value) -> Self {
        self.io.response_format = Some(json!({
            "type":"json_schema",
            "json_schema":{"name":"triage_decision","strict":true,"schema":schema}
        }));
        self
    }

    pub(crate) fn new(
        no_proxy: bool,
        provider: &ProviderConfig,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<Self, ModelOnlyRequestError> {
        // Local models may need to load weights and finish reasoning before
        // returning text. Wait on the original request, never replay it.
        // Explicit provider timeouts still take precedence.
        let seconds = match provider.kind {
            ProviderKind::Local => 300,
            ProviderKind::Hosted => 45,
        };
        let mut client = provider_client(
            Some(provider),
            Duration::from_secs(5),
            Some(Duration::from_secs(seconds)),
        );
        if no_proxy {
            client = client.no_proxy();
        }
        let io = RequestIo::build(None, client, Some(256 * 1024))
            .map_err(|_| ModelOnlyRequestError::Unavailable)?;
        Ok(Self {
            io,
            cancellation: cancellation.cloned(),
            reconnect_unsent: false,
        })
    }

    /// Return usage but no text for a reply containing unrequested tools or
    /// a non-text stop. Never expose the unrequested calls to the caller.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(
        self,
        provider: &ProviderConfig,
        secret: Option<&str>,
        system: &str,
        data: String,
        gate: &Arc<ConcurrencyGate>,
        queue: &crate::provider_queue::ProviderQueue,
        mut permit: OwnedPermit,
        send_allowed: impl Fn(bool) -> bool,
        settle_unsent: impl Fn() -> Result<(), AgentError>,
        resume: impl Fn() -> Result<(), AgentError>,
    ) -> Result<ModelOnlyReply, ModelOnlyRequestError> {
        let messages = [
            ModelMessage::System(system.into()),
            ModelMessage::User(data),
        ];
        // This caller owns one durable request intent. Only a connector
        // failure proves that this intent still has not sent a request.
        let mut retries = 0;
        let turn = loop {
            // Admission and re-arm both wait on spending and the ledger.
            // Do not send if the claim or target changed while they waited.
            if !send_allowed(retries > 0) {
                settle_unsent().map_err(|_| ModelOnlyRequestError::Accounting)?;
                return Err(ModelOnlyRequestError::RetryDenied);
            }
            // Only a connector failure (NotSent) is ever re-sent on this
            // path and every other outcome reports as Uncertain, so the
            // provider-output signal has nothing to guard here.
            let mut provider_output = false;
            match converse_with(
                &self.io,
                provider,
                secret,
                &messages,
                &[],
                &mut |_| {},
                &mut provider_output,
            ) {
                Ok(turn) => break turn,
                Err(error @ ChatModelError::NotSent) if !provider_output => {
                    settle_unsent().map_err(|_| ModelOnlyRequestError::Accounting)?;
                    let delay = if self.reconnect_unsent {
                        reconnect_delay(&error, provider_output, retries)
                    } else {
                        transient_delay(&error, retries, RetryPolicy::of(provider))
                    }
                    .ok_or(ModelOnlyRequestError::NotSent)?;
                    drop(permit);
                    // The backoff yields to cancellation: a stop ends the
                    // turn here instead of sleeping through and re-sending.
                    wait_for_retry(delay, self.cancellation.as_ref())
                        .map_err(|_| ModelOnlyRequestError::RetryDenied)?;
                    permit = wait_provider_slot(gate, Some(queue), provider, || {
                        send_allowed(true).then_some(()).ok_or_else(|| {
                            AgentError::Tool("The request is no longer admitted.".into())
                        })
                    })
                    .map_err(|_| ModelOnlyRequestError::RetryDenied)?;
                    if !send_allowed(true) {
                        return Err(ModelOnlyRequestError::RetryDenied);
                    }
                    resume().map_err(|error| match error {
                        AgentError::SpendingPaused(_) => ModelOnlyRequestError::SpendingPaused,
                        _ => ModelOnlyRequestError::Accounting,
                    })?;
                    retries = retries.saturating_add(1);
                }
                Err(error) if error.rejected_before_inference() => {
                    settle_unsent().map_err(|_| ModelOnlyRequestError::Accounting)?;
                    return Err(ModelOnlyRequestError::Rejected(error));
                }
                Err(error) => {
                    let sample = self.io.partial_usage.take().map(|partial| {
                        let mut sample = UsageSample::default();
                        accumulate(&mut sample, &partial, provider.protocol, true);
                        sample
                    });
                    return Err(ModelOnlyRequestError::Uncertain(
                        if self.io.stream_limit_hit.get() {
                            ModelOnlyFailure::StreamTooLarge
                        } else {
                            failure_category(&error)
                        },
                        sample,
                    ));
                }
            }
        };
        let text_only = !self.io.unexpected_output.get() && turn.tool_calls.is_empty();
        let mut sample = UsageSample::default();
        accumulate(&mut sample, &turn.sample, provider.protocol, true);
        Ok(ModelOnlyReply {
            truncated: turn.truncated,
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

#[cfg(test)]
pub(crate) mod provider_recovery_tests {
    use super::*;

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    pub(crate) fn paused_listener() -> (tokio::net::TcpSocket, String) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let endpoint = format!("http://{}", socket.local_addr().unwrap());
        (socket, endpoint)
    }

    pub(crate) fn start_listener(socket: tokio::net::TcpSocket) -> tiny_http::Server {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime.block_on(async { socket.listen(16).unwrap().into_std().unwrap() });
        listener.set_nonblocking(false).unwrap();
        tiny_http::Server::from_listener(listener, None).unwrap()
    }

    #[test]
    fn reconnect_never_replays_uncertain_requests_and_has_no_cutoff() {
        for error in [
            ChatModelError::Timeout,
            ChatModelError::Unknown,
            ChatModelError::StreamIncomplete,
            ChatModelError::Transient {
                message: "HTTP 503".into(),
                retry_after: None,
                rejected_before_inference: false,
            },
        ] {
            assert_eq!(reconnect_delay(&error, false, 0), None);
        }
        assert_eq!(reconnect_delay(&ChatModelError::NotSent, true, 0), None);
        assert_eq!(
            reconnect_delay(&ChatModelError::NotSent, false, 0),
            Some(Duration::from_secs(1))
        );
        for retries in [6, 15, 400, u32::MAX] {
            assert_eq!(
                reconnect_delay(&ChatModelError::NotSent, false, retries),
                Some(Duration::from_secs(10))
            );
        }
    }

    #[test]
    fn pinned_worker_recovers_only_an_unsent_connection() {
        let (socket, endpoint) = paused_listener();
        let providers = Arc::new(ProviderStore::open_in_memory().unwrap());
        let provider = providers
            .create(
                "fixture",
                ProviderKind::Local,
                "model",
                Some(&endpoint),
                crate::provider_config::AuthSource::None,
            )
            .unwrap();
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        let id = provider.id.clone();
        let mut adapter = ProviderAdapter::new(provider, None, vec![], None)
            .with_fixed_target(
                permit,
                providers,
                gate.clone(),
                Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap()),
                true,
            )
            .with_send_validation(|| Ok(()));
        let state = crate::fixture::DisposableRepo::new("worker-recovery");
        state.write(
            "worker-connection-recovery.json",
            &json!({"project":id}).to_string(),
        );
        adapter = adapter.with_worker_recovery(&state.root, "other");
        assert!(!adapter.connection_recovery);
        adapter = adapter.with_worker_recovery(&state.root, "project");
        assert!(adapter.connection_recovery);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| adapter.infer(&[ModelMessage::User("hello".into())]));
            let deadline = Instant::now() + TEST_WAIT;
            while gate.status(&id).unwrap().in_flight != 0 && !worker.is_finished() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            let server = start_listener(socket);
            let req = server.recv_timeout(TEST_WAIT).unwrap().expect("reconnect");
            req.respond(tiny_http::Response::from_string(
                r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#,
            ))
            .unwrap();
            assert!(matches!(worker.join().unwrap(),Ok(ModelResponse::Text(text)) if text=="ok"));
            assert!(server.try_recv().unwrap().is_none());
        });
    }

    #[test]
    fn provider_recovery_stops_first_request_if_provider_was_disabled_after_admission() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let providers = Arc::new(ProviderStore::open_in_memory().unwrap());
        let mut provider = providers
            .create(
                "fixture",
                ProviderKind::Local,
                "model",
                Some(&endpoint),
                crate::provider_config::AuthSource::None,
            )
            .unwrap();
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        let adapter = ProviderAdapter::new(provider.clone(), None, vec![], None).with_fixed_target(
            permit,
            providers.clone(),
            gate.clone(),
            Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap()),
            true,
        );
        provider.enabled = false;
        providers.upsert(&provider).unwrap();

        let (result, received) = std::thread::scope(|scope| {
            let request = scope.spawn(|| adapter.infer(&[ModelMessage::User("hello".into())]));
            let received = server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .map(|mut req| {
                    std::io::copy(req.as_reader(), &mut std::io::sink()).unwrap();
                    req.respond(tiny_http::Response::from_string(
                        r#"{"choices":[{"message":{"content":"sent"}}]}"#,
                    ))
                    .unwrap();
                })
                .is_some();
            (request.join().unwrap(), received)
        });
        assert!(
            !received,
            "sent a request after the admitted provider was disabled"
        );
        assert!(
            matches!(result, Err(AgentError::Tool(error)) if error.contains("changed or was disabled"))
        );
        assert_eq!(gate.status(&provider.id).unwrap().in_flight, 0);
    }

    #[test]
    fn provider_recovery_oauth_refresh_keeps_the_admitted_sign_in_between_tool_turns() {
        for fixed in [false, true] {
            for same_sign_in in [true, false] {
                same_oauth_sign_in_fixture(fixed, same_sign_in);
            }
        }
    }

    fn same_oauth_sign_in_fixture(fixed: bool, same_sign_in: bool) {
        use crate::provider_config::AuthSource;
        use tiny_http::Response;
        let c = crate::controller::Controller::open_fixture(
            &crate::controller::Controller::scratch("provider-recovery-oauth"),
            1,
        )
        .unwrap();
        let providers = &c.providers;
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        crate::provider_oauth::use_mock(providers, &endpoint);
        let auth = AuthSource::OAuth {
            preset: "qwen_code".into(),
            context: None,
        };
        let provider = providers
            .create(
                "fixture",
                ProviderKind::Hosted,
                "model",
                Some(&endpoint),
                auth.clone(),
            )
            .unwrap();
        let initial = crate::provider_oauth::Tokens {
            access: "first-access".into(),
            refresh: Some("first-refresh".into()),
            expires_at: None,
        };
        providers
            .install_oauth_tokens(&provider, &endpoint, auth.clone(), &initial)
            .unwrap();
        let permit = c.gate.try_acquire_owned(&provider.id).unwrap();
        let credential = providers.admit_model_credential(&provider, !fixed).unwrap();
        let adapter = ProviderAdapter::new_admitted(provider.clone(), credential, vec![], None);
        let adapter = if fixed {
            adapter.with_fixed_target(
                permit,
                providers.clone(),
                c.gate.clone(),
                c.queue.clone(),
                true,
            )
        } else {
            adapter.with_failover(
                permit,
                Failover {
                    providers: providers.clone(),
                    gate: c.gate.clone(),
                    queue: c.queue.clone(),
                    local_only: false,
                },
                Vec::new(),
            )
        };
        std::thread::scope(|scope| {
            let first = scope.spawn(|| adapter.infer(&[ModelMessage::User("hello".into())]));
            let mut request = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            assert_eq!(request.url(), "/chat/completions");
            assert!(request.headers().iter().any(
                |h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer first-access"
            ));
            request.respond(Response::from_string(
                r#"{"choices":[{"message":{"tool_calls":[{"id":"call","type":"function","function":{"name":"glob","arguments":"{}"}}]}}]}"#,
            )).unwrap();
            assert!(matches!(
                first.join().unwrap(),
                Ok(ModelResponse::ToolCalls(_))
            ));

            if same_sign_in {
                providers.expire_oauth_fixture_token(&provider.id);
            } else {
                providers.clear_oauth_tokens(&provider.id).unwrap();
                // Even an identical access token must not re-admit a new sign-in.
                providers
                    .install_oauth_tokens(&provider, &endpoint, auth, &initial)
                    .unwrap();
            }
            let second = scope.spawn(|| {
                let result = adapter.infer(&[ModelMessage::ToolResult {
                    id: "call".into(),
                    output: "result".into(),
                }]);
                server.unblock();
                result
            });
            let mut paths = Vec::new();
            while let Some(mut request) = server.recv_timeout(TEST_WAIT).unwrap() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                paths.push(request.url().to_string());
                let reply = if request.url() == "/api/oauth/token" {
                    assert!(body.contains("refresh_token=first-refresh"));
                    r#"{"access_token":"renewed-access","refresh_token":"rotated-refresh","expires_in":3600}"#
                } else {
                    if same_sign_in {
                        assert!(request
                            .headers()
                            .iter()
                            .any(|h| h.field.equiv("Authorization")
                                && h.value.as_str() == "Bearer renewed-access"));
                    }
                    r#"{"choices":[{"message":{"content":"done"}}]}"#
                };
                request.respond(Response::from_string(reply)).unwrap();
                if paths.last().is_some_and(|path| path == "/chat/completions") {
                    break;
                }
            }
            let result = second.join().unwrap();
            if same_sign_in {
                assert_eq!(paths, ["/api/oauth/token", "/chat/completions"]);
                assert!(matches!(result, Ok(ModelResponse::Text(text)) if text == "done"));
            } else {
                assert!(paths.is_empty(), "{paths:?}");
                assert!(
                    matches!(result, Err(AgentError::Tool(message)) if message.contains("credential changed"))
                );
            }
        });
    }

    fn recovery_policy_fixture(
        max_retries: Option<u32>,
        retry_base_delay_ms: Option<u64>,
    ) -> ProviderConfig {
        let mut provider = ProviderStore::open_in_memory()
            .unwrap()
            .create(
                "fixture",
                ProviderKind::Local,
                "model",
                None,
                crate::provider_config::AuthSource::None,
            )
            .unwrap();
        provider.max_retries = max_retries;
        provider.retry_base_delay_ms = retry_base_delay_ms;
        provider
    }

    #[test]
    fn provider_recovery_honors_retry_after_or_skips_retry() {
        let policy = RetryPolicy::of(&recovery_policy_fixture(Some(4), Some(500)));
        for (seconds, expected) in [(39, Some(39)), (60, Some(60)), (121, None)] {
            let error = ChatModelError::Transient {
                message: "fixture throttle".into(),
                retry_after: Some(Duration::from_secs(seconds)),
                rejected_before_inference: true,
            };
            assert_eq!(
                transient_delay(&error, 0, policy),
                expected.map(Duration::from_secs)
            );
        }
        // The saved base delay and retry count decide when a connector
        // failure is re-sent: one attempt per step, doubling, then stop.
        let policy = RetryPolicy::of(&recovery_policy_fixture(Some(2), Some(7)));
        assert_eq!(
            transient_delay(&ChatModelError::NotSent, 0, policy),
            Some(Duration::from_millis(7))
        );
        assert_eq!(
            transient_delay(&ChatModelError::NotSent, 1, policy),
            Some(Duration::from_millis(14))
        );
        assert_eq!(transient_delay(&ChatModelError::NotSent, 2, policy), None);
        // An unknown outcome is never re-sent, whatever the budget.
        let budget = RetryPolicy::of(&recovery_policy_fixture(Some(4), Some(500)));
        assert!(transient_delay(&ChatModelError::Unknown, 0, budget).is_none());
        assert!(transient_delay(
            &ChatModelError::GatewayRetryAfter {
                retry_after: Duration::from_secs(1)
            },
            0,
            budget
        )
        .is_none());
    }

    #[test]
    fn stop_interrupts_retry_backoff() {
        let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
        let session = sessions.create("test", "project", "Retry").unwrap();
        let token = crate::subagents::Cancellation::new(&sessions, &session.id);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                sessions.stop(&session.id, None).unwrap();
            });
            let start = Instant::now();
            assert_eq!(
                wait_for_retry(Duration::from_secs(30), Some(&token)),
                Err(AgentError::Tool("session stopped".into()))
            );
            assert!(start.elapsed() < Duration::from_secs(20));
        });
    }

    #[test]
    fn model_only_turn_retries_a_refused_connection_before_its_only_request() {
        // Reserve this port without listening. The first connect must fail
        // until the fixture starts listening on the same socket.
        let (socket, endpoint) = paused_listener();
        let mut provider = ProviderStore::open_in_memory()
            .unwrap()
            .create(
                "fixture",
                ProviderKind::Local,
                "model",
                Some(&endpoint),
                crate::provider_config::AuthSource::None,
            )
            .unwrap();
        // One configured retry: the durable path only re-sends a refused
        // connection under the provider's saved policy. The base delay must
        // outlast the fixture's 200 ms listener start.
        provider.max_retries = Some(1);
        provider.retry_base_delay_ms = Some(300);
        let turn = ModelOnlyTurn::new(true, &provider, None).unwrap();
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        std::thread::scope(|scope| {
            let listener = scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let server = start_listener(socket);
                let request = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
                let reply =
                    r#"{"choices":[{"message":{"content":"ready"},"finish_reason":"stop"}]}"#;
                request
                    .respond(tiny_http::Response::from_string(reply))
                    .unwrap();
                assert!(server.try_recv().unwrap().is_none());
            });
            let reply = turn
                .run(
                    &provider,
                    None,
                    "system",
                    "data".into(),
                    &gate,
                    &crate::provider_queue::ProviderQueue::open_in_memory().unwrap(),
                    permit,
                    |_| true,
                    || Ok(()),
                    || Ok(()),
                )
                .unwrap();
            assert_eq!(reply.text.as_deref(), Some("ready"));
            listener.join().unwrap();
        });
    }

    /// The saved retry policy decides how many requests one turn sends: zero
    /// retries is exactly one request, N retries are one attempt plus N
    /// re-sends, and an unknown-outcome failure is never re-sent at any count.
    #[test]
    fn adapter_retry_requests_follow_the_saved_provider_policy() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for (status, max_retries, expected) in [
            (429u16, Some(0u32), 1usize),
            // An unset policy is the promise the settings UI makes for an
            // empty field: exactly one attempt, never a silent retry.
            (429, None, 1),
            (429, Some(2), 3),
            // 502 is an unknown outcome: the request may have run.
            (502, Some(2), 1),
        ] {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}", server.server_addr());
            let providers = Arc::new(ProviderStore::open_in_memory().unwrap());
            let mut provider = providers
                .create(
                    "fixture",
                    ProviderKind::Local,
                    "model",
                    Some(&endpoint),
                    crate::provider_config::AuthSource::None,
                )
                .unwrap();
            provider.max_retries = max_retries;
            provider.retry_base_delay_ms = Some(5);
            let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
            let permit = gate.try_acquire_owned(&provider.id).unwrap();
            let adapter = ProviderAdapter::new(provider.clone(), None, vec![], None)
                .with_fixed_target(
                    permit,
                    providers.clone(),
                    gate.clone(),
                    Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap()),
                    true,
                )
                .with_send_validation(|| Ok(()));
            let served = Arc::new(AtomicUsize::new(0));
            let counter = served.clone();
            std::thread::spawn(move || {
                while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let mut body = String::new();
                    let _ = request.as_reader().read_to_string(&mut body);
                    let mut response =
                        tiny_http::Response::from_string(r#"{"error":{"message":"slow down"}}"#)
                            .with_status_code(tiny_http::StatusCode(status));
                    if status == 429 {
                        response = response.with_header(
                            tiny_http::Header::from_bytes("retry-after", "0").unwrap(),
                        );
                    }
                    let _ = request.respond(response);
                }
            });
            let result = adapter.infer(&[ModelMessage::User("hello".into())]);
            assert!(
                result.is_err(),
                "a permanently failing endpoint must fail: {result:?}"
            );
            assert_eq!(
                served.load(Ordering::SeqCst),
                expected,
                "status {status}, max_retries {max_retries:?}"
            );
        }
    }

    /// A cancelled backoff ends the turn during the wait: the requested
    /// Retry-After still decides the delay, but a stop releases promptly and
    /// the request is never re-sent.
    #[test]
    fn provider_retry_backoff_stops_on_cancellation_without_resending() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let mut provider = recovery_policy_fixture(Some(1), Some(5));
        provider.endpoint = Some(endpoint);
        let served = Arc::new(AtomicUsize::new(0));
        let counter = served.clone();
        std::thread::spawn(move || {
            while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                counter.fetch_add(1, Ordering::SeqCst);
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let _ = request.respond(
                    tiny_http::Response::from_string(r#"{"error":{"message":"slow down"}}"#)
                        .with_status_code(tiny_http::StatusCode(429))
                        .with_header(tiny_http::Header::from_bytes("retry-after", "60").unwrap()),
                );
            }
        });
        let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
        let session = sessions.create("test", "project", "Retry").unwrap();
        let token = crate::subagents::Cancellation::new(&sessions, &session.id);
        let io = RequestIo::build(
            Some(&token),
            RequestIo::provider_client_for(Some(&provider)),
            None,
        )
        .unwrap();
        let start = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                sessions.stop(&session.id, None).unwrap();
            });
            converse_with_provider_retry(
                &io,
                &provider,
                None,
                &[ModelMessage::User("hello".into())],
                &[],
                &mut |_| {},
            )
        });
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "cancellation must interrupt the Retry-After wait, not sleep through it"
        );
        assert!(
            matches!(result, Err(ChatModelError::Http(_))),
            "a cancelled backoff must end the turn with the cancellation"
        );
        assert_eq!(
            served.load(Ordering::SeqCst),
            1,
            "a cancelled backoff must not re-send"
        );
    }

    /// The same guarantee for the durable model-only path: a stop during the
    /// connector backoff ends the turn without a second connect attempt.
    #[test]
    fn model_only_turn_backoff_stops_on_cancellation_without_resending() {
        // Reserve this port without listening: every connect attempt is
        // refused, so the only retry is the NotSent backoff.
        let (_socket, endpoint) = paused_listener();
        let mut provider = ProviderStore::open_in_memory()
            .unwrap()
            .create(
                "fixture",
                ProviderKind::Local,
                "model",
                Some(&endpoint),
                crate::provider_config::AuthSource::None,
            )
            .unwrap();
        provider.max_retries = Some(1);
        provider.retry_base_delay_ms = Some(60_000);
        let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
        let session = sessions.create("test", "project", "Model only").unwrap();
        let token = crate::subagents::Cancellation::new(&sessions, &session.id);
        let turn = ModelOnlyTurn::new(true, &provider, Some(&token)).unwrap();
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        let start = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                sessions.stop(&session.id, None).unwrap();
            });
            turn.run(
                &provider,
                None,
                "system",
                "data".into(),
                &gate,
                &crate::provider_queue::ProviderQueue::open_in_memory().unwrap(),
                permit,
                |_| true,
                || Ok(()),
                || Ok(()),
            )
        });
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "cancellation must interrupt the connector backoff, not sleep through it"
        );
        assert!(
            matches!(result, Err(ModelOnlyRequestError::RetryDenied)),
            "a cancelled backoff must end the turn without re-sending"
        );
    }

    /// Provider output blocks a replay even when the stream then fails: the
    /// partial turn stands and the error is returned.
    #[test]
    fn provider_retry_never_resends_after_provider_output() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let mut provider = recovery_policy_fixture(Some(2), Some(5));
        provider.endpoint = Some(endpoint);
        let served = Arc::new(AtomicUsize::new(0));
        let counter = served.clone();
        std::thread::spawn(move || {
            while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                counter.fetch_add(1, Ordering::SeqCst);
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                // One content delta, then the body ends without [DONE]: a
                // partial stream that must never be replayed.
                let _ = request.respond(
                    tiny_http::Response::from_string(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
                    )
                    .with_header(
                        tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                    ),
                );
            }
        });
        let io =
            RequestIo::build(None, RequestIo::provider_client_for(Some(&provider)), None).unwrap();
        let result = converse_with_provider_retry(
            &io,
            &provider,
            None,
            &[ModelMessage::User("hello".into())],
            &[],
            &mut |_| {},
        );
        assert!(
            matches!(result, Err(ChatModelError::StreamIncomplete)),
            "a stream that ended after its first delta must fail: {result:?}"
        );
        assert_eq!(
            served.load(Ordering::SeqCst),
            1,
            "provider output blocks any replay"
        );
    }
}

pub(crate) fn transport_error(err: reqwest::Error) -> ChatModelError {
    // A connect timeout can also satisfy is_connect(). Never treat a
    // timeout as proof that an inference request was not sent.
    if err.is_timeout() {
        ChatModelError::Timeout
    } else if err.is_connect() || err.is_dns() {
        ChatModelError::NotSent
    } else if err.is_request() || err.is_body() {
        // Reqwest's request errors also include a peer that consumed the
        // POST and closed before headers. We cannot prove it did not run.
        ChatModelError::Unknown
    } else {
        ChatModelError::Http("could not send or read the provider request".into())
    }
}

fn check_stream(
    end: Result<bool, ChatModelError>,
    protocol_end: bool,
) -> Result<(), ChatModelError> {
    match end {
        Ok(done) if done || protocol_end => Ok(()),
        // Explicit post-acceptance quota and policy errors remain actionable,
        // but cannot authorize another request.
        Err(error @ (ChatModelError::Quota { .. } | ChatModelError::Policy)) => Err(error),
        _ => Err(ChatModelError::StreamIncomplete),
    }
}

fn wait_provider_slot(
    gate: &Arc<ConcurrencyGate>,
    queue: Option<&crate::provider_queue::ProviderQueue>,
    provider: &ProviderConfig,
    check: impl Fn() -> Result<(), AgentError>,
) -> Result<OwnedPermit, AgentError> {
    use crate::concurrency::GateError;
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        check()?;
        match queue.map_or_else(
            || gate.try_acquire_owned(&provider.id).map(Some),
            |queue| queue.try_acquire_unqueued(gate, &provider.id),
        ) {
            Ok(Some(permit)) => return Ok(permit),
            Err(GateError::Busy { max: 0, .. }) => {
                return Err(AgentError::Tool(format!(
                    "Provider {} is paused.",
                    provider.name
                )));
            }
            Ok(None) | Err(GateError::Busy { .. }) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                return Err(AgentError::Tool(format!(
                    "Waiting for the {} provider queue timed out.",
                    provider.name
                )))
            }
            Err(error) => return Err(AgentError::Tool(error.to_string())),
        }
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
    let io = RequestIo::build(None, RequestIo::provider_client_for(Some(provider)), None)?;
    converse_with_provider_retry(&io, provider, secret, messages, tools, sink)
}

/// Retry a failed first attempt under the provider's retry policy, but only
/// while nothing has reached the sink and the provider has produced no
/// output: a connection reset, a 5xx before the first event or a stream that
/// ended before its first event has emitted nothing to the caller, so
/// re-sending cannot duplicate it. Any provider output counts — text deltas
/// the OAuth redaction hold keeps back and tool-call output items the
/// decoder accumulates: a stream that already produced output is never
/// replayed even though the caller saw nothing. A provider Retry-After wins
/// over the configured backoff; a response that forbids a retry is never
/// re-sent. Once an event has been emitted the partial turn stands and the
/// error is returned — a partial stream is never replayed. The wait itself
/// yields to cancellation: a stop ends the turn during the backoff without
/// a re-send. An unset retry policy means one attempt, the previous
/// behaviour.
fn converse_with_provider_retry(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    let max = provider.max_retries.unwrap_or(0);
    let base = Duration::from_millis(provider.retry_base_delay_ms.unwrap_or(500));
    let mut attempt = 0;
    loop {
        let mut emitted = false;
        // Provider progress inside the OAuth hold never reaches `emitted`:
        // redacted deltas are billable progress even when the caller saw
        // nothing, so they block a replay just the same.
        let mut provider_output = false;
        let result = {
            let mut counting = |event: ChatEvent| {
                emitted = true;
                sink(event);
            };
            converse_with(
                io,
                provider,
                secret,
                messages,
                tools,
                &mut counting,
                &mut provider_output,
            )
        };
        match result {
            Ok(turn) => return Ok(turn),
            Err(error)
                if attempt < max
                    && !emitted
                    && !provider_output
                    && retryable_before_first_event(&error) =>
            {
                attempt += 1;
                // A provider-requested Retry-After wins over the local
                // backoff: never re-send before the requested wait, as the
                // agent-loop retry budget already does. Waits beyond the
                // budget were refused by the predicate above.
                let mut delay = crate::chat_model::retry_backoff(base, attempt);
                let requested = match &error {
                    ChatModelError::Transient {
                        retry_after: Some(requested),
                        ..
                    }
                    | ChatModelError::GatewayRetryAfter {
                        retry_after: requested,
                    } => Some(*requested),
                    _ => None,
                };
                if let Some(requested) = requested {
                    delay = delay.max(requested);
                }
                // The wait yields to cancellation: a stop ends the turn here
                // instead of sleeping through the delay and re-sending.
                wait_for_retry(delay, io.cancellation).map_err(|error| match error {
                    AgentError::Tool(reason) => ChatModelError::Http(reason),
                    other => ChatModelError::Http(other.to_string()),
                })?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// A failure before the first event can safely be re-sent: nothing was
/// emitted. `Transient` covers a 429/5xx before an event, `NotSent` a failed
/// connect, `Unknown` a reset the client cannot prove did not run,
/// `GatewayRetryAfter` a gateway 5xx that may have run — re-sent only within
/// the Retry-After budget — and `StreamIncomplete` a stream that ended before
/// its first event: with an empty sink the re-send cannot duplicate
/// caller-visible output. A provider-requested wait beyond the budget is
/// refused instead of slept through, as in the agent-loop retry budget.
fn retryable_before_first_event(error: &ChatModelError) -> bool {
    match error {
        ChatModelError::NotSent
        | ChatModelError::Timeout
        | ChatModelError::Unknown
        | ChatModelError::StreamIncomplete => true,
        ChatModelError::Transient {
            retry_after: Some(delay),
            ..
        } => *delay <= crate::chat_model::MAX_RETRY_AFTER,
        ChatModelError::GatewayRetryAfter { retry_after } => {
            *retry_after <= crate::chat_model::MAX_RETRY_AFTER
        }
        ChatModelError::Transient { .. } => true,
        _ => false,
    }
}

fn mark_truncated(mut turn: Turn) -> Turn {
    if turn.truncated {
        turn.stop = StopKind::Truncated;
    }
    turn
}

/// `provider_output` is set when the provider produces output this turn, of
/// any kind: the OAuth redaction hold records the text deltas it keeps back,
/// and the Codex decoder records any output item it accumulates, including
/// tool calls that never become caller events. The retry guard can tell an
/// empty stream (safe to re-send) from a partial one (never replayed, even
/// though the caller saw nothing).
fn converse_with(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
    provider_output: &mut bool,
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
    let run = |sink: &mut dyn FnMut(ChatEvent), provider_output: &std::cell::Cell<bool>| {
        let responses_api = io.response_format.is_none()
            && !io.wire.borrow().plain
            && wire::takes_responses(provider, endpoint);
        if oauth::vendor(provider) == Some(Vendor::Codex) || responses_api {
            return responses(
                io,
                provider,
                endpoint,
                secret,
                messages,
                &tools,
                sink,
                provider_output,
            );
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
    // One progress signal for the whole attempt: the OAuth hold records the
    // text deltas it keeps back, the Codex decoder records any output item it
    // accumulates. Copy it to the caller's flag on every exit, so a failed
    // attempt the retry guard must see is never reported as empty.
    let output = std::cell::Cell::new(false);
    let Some(secret) = secret.filter(|s| !s.is_empty() && provider.auth.oauth_preset().is_some())
    else {
        let turn = run(sink, &output);
        *provider_output = output.get();
        return turn.map(mark_truncated);
    };
    // Stream OAuth text through a redactor, which holds back an end that can
    // be the start of the credential. Do not let a credential echoed by a
    // vendor into a tool argument reach the agent or its transcript either.
    // The redactor also records that the provider produced output: held text
    // is billable progress, so a stream that fails must not be replayed.
    let mut answer = wire::Redactor::new(secret);
    let mut reasoning = wire::Redactor::new(secret);
    let mut redact = |event: ChatEvent| {
        output.set(true);
        match event {
            ChatEvent::Delta(text) => {
                // The answer began: the held reasoning is complete.
                let held = reasoning.finish();
                if !held.is_empty() {
                    sink(ChatEvent::Thinking(held));
                }
                let text = answer.push(&text);
                if !text.is_empty() {
                    sink(ChatEvent::Delta(text));
                }
            }
            ChatEvent::Thinking(text) => {
                let text = reasoning.push(&text);
                if !text.is_empty() {
                    sink(ChatEvent::Thinking(text));
                }
            }
            other => sink(other),
        }
    };
    let attempt = run(&mut redact, &output).map_err(|err| match err {
        ChatModelError::Decode(_) => ChatModelError::Decode("Invalid provider response.".into()),
        other => other,
    });
    *provider_output = output.get();
    let mut turn = mark_truncated(attempt?);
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
    if turn
        .reply
        .items
        .iter()
        .any(|item| item.to_string().contains(secret))
    {
        turn.reply.items.clear();
    }
    let held = reasoning.finish();
    if !held.is_empty() {
        sink(ChatEvent::Thinking(held));
    }
    let held = answer.finish();
    if !held.is_empty() {
        sink(ChatEvent::Delta(held));
    }
    Ok(turn)
}

/// Send a request. A provider that refuses a newer field has not run the
/// model: send the earlier request form once, and only when that is refused
/// too, leave out the replayed items as well.
fn send_with_fallback(
    io: &RequestIo<'_>,
    refusals: &[u16],
    build: impl Fn() -> (reqwest::RequestBuilder, Value),
) -> Result<reqwest::Response, ChatModelError> {
    let (request, body) = build();
    io.peeked.take();
    let mut response = io.run(|| request.json(&body).send())?;
    if !refusals.contains(&response.status().as_u16()) {
        return Ok(response);
    }
    let mut snippet = Vec::new();
    read_snippet(io, &mut response, &mut snippet);
    let text = String::from_utf8_lossy(&snippet).into_owned();
    let plain = io.wire.borrow().plain;
    let no_stream_options = io.wire.borrow().no_stream_options;
    let merge_roles = io.wire.borrow().merge_roles;
    let no_replay = io.no_replay.get();
    let restore = || {
        let mut wire = io.wire.borrow_mut();
        wire.plain = plain;
        wire.no_stream_options = no_stream_options;
        wire.merge_roles = merge_roles;
        io.no_replay.set(no_replay);
    };
    let resend = |request: reqwest::RequestBuilder, body: &Value| {
        io.run(|| request.json(body).send())
            .inspect_err(|_| restore())
    };
    let mut answer = None;
    {
        let mut wire = io.wire.borrow_mut();
        wire.plain = true;
        if names_stream_options(&text) {
            wire.no_stream_options = true;
        }
        if names_role_alternation(&text) {
            wire.merge_roles = true;
        }
    }
    let (request, earlier) = build();
    // When only the output limit differs, the refusal must name it. Any
    // other bad request is not sent again.
    let limit_only = without_budget(&earlier) == without_budget(&body);
    if earlier != body && (!limit_only || names_limit(&text)) {
        let response = resend(request, &earlier)?;
        if response.status().is_success() {
            // A limit depends on the prompt: only this adapter keeps it.
            if !limit_only {
                io.wire.borrow_mut().refused = refused_field(&text);
            }
            return Ok(response);
        }
        if !refusals.contains(&response.status().as_u16()) {
            restore();
            return Ok(response);
        }
        answer = Some(response);
    }
    io.no_replay.set(true);
    let (request, last) = build();
    if !no_replay && last != earlier && last != body {
        let response = resend(request, &last)?;
        let replay_off = response.status().is_success();
        restore();
        // The replayed items can be the cause: keep them out, and try the
        // current form again with the next request.
        io.no_replay.set(replay_off || no_replay);
        return Ok(response);
    }
    restore();
    Ok(match answer {
        Some(answer) => answer,
        None => {
            io.peeked.replace(snippet);
            response
        }
    })
}

fn names_limit(refusal: &str) -> bool {
    let refusal = refusal.to_ascii_lowercase();
    [
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "maxoutputtokens",
        "completion tokens",
        "in the completion",
    ]
    .iter()
    .any(|name| refusal.contains(name))
}

fn names_stream_options(refusal: &str) -> bool {
    refusal.to_ascii_lowercase().contains("stream_options")
}

fn names_role_alternation(refusal: &str) -> bool {
    let lower = refusal.to_ascii_lowercase();
    [
        "roles must alternate",
        "must alternate",
        "consecutive user",
        "consecutive assistant",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// The request field that a refusal names, when it names one that is not a
/// limit. Only such a refusal holds for later turns.
fn refused_field(refusal: &str) -> Option<String> {
    if names_role_alternation(refusal) {
        return Some("role_alternation".to_owned());
    }
    [
        "cache_control",
        "prompt_cache_key",
        "instructions",
        "developer",
        "parametersJsonSchema",
        "reasoning.encrypted_content",
        "reasoning_content",
        "reasoning_details",
        "stream_options",
        "'strict'",
        ".strict",
    ]
    .iter()
    .find(|name| refusal.contains(*name))
    .map(|name| name.trim_matches(['\'', '.']).to_owned())
}

fn without_budget(body: &Value) -> Value {
    let mut body = body.clone();
    if let Some(fields) = body.as_object_mut() {
        fields.remove("max_tokens");
        fields.remove("max_output_tokens");
    }
    if let Some(fields) = body["generationConfig"].as_object_mut() {
        fields.remove("maxOutputTokens");
    }
    body
}

// ---------------------------------------------------------------- OpenAI --

/// The messages, and whether they carry reasoning back. `key` names the
/// target whose own reasoning returns with its tool calls.
fn openai_messages(messages: &[ModelMessage], key: Option<&str>) -> (Vec<Value>, bool) {
    let mut reply: Option<&Reply> = None;
    let mut carried = false;
    let messages = messages
        .iter()
        .filter(|message| match message {
            ModelMessage::Assistant { text, tool_calls } => {
                !text.is_empty() || !tool_calls.is_empty()
            }
            _ => true,
        })
        .filter_map(|message| Some(match message {
            ModelMessage::System(text) => json!({"role": "system", "content": text}),
            ModelMessage::User(text) | ModelMessage::Context { text, .. } => {
                json!({"role": "user", "content": text})
            }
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
                let own = reply.take().filter(|reply| {
                    !tool_calls.is_empty() && key == Some(reply.key.as_str())
                });
                if let Some(fields) = own
                    .and_then(|reply| reply.items.first())
                    .and_then(Value::as_object)
                {
                    for (name, field) in fields {
                        value[name.as_str()] = field.clone();
                        carried = true;
                    }
                }
                value
            }
            ModelMessage::ToolResult { id, output } => {
                json!({"role": "tool", "tool_call_id": id, "content": output})
            }
            ModelMessage::Reply(next) => {
                reply = Some(next);
                return None;
            }
        }))
        .collect();
    (messages, carried)
}

/// Apply the provider's custom request headers to an async (streaming)
/// request. The store refuses names the controller owns (authorization,
/// content-type, ...), so this can never drop auth or the JSON content type.
/// Values are never logged or traced.
fn apply_provider_headers(
    request: reqwest::RequestBuilder,
    provider: &ProviderConfig,
) -> reqwest::RequestBuilder {
    provider
        .headers
        .iter()
        .fold(request, |request, (name, value)| {
            request.header(name.as_str(), value.as_str())
        })
}

/// Merge consecutive plain-text `user` messages for local OpenAI-compatible
/// servers whose Jinja chat template strictly requires alternating roles.
fn coalesce_openai_user_roles(messages: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages {
        if message["role"] == "user" && message["content"].is_string() {
            if let Some(last) = out
                .last_mut()
                .filter(|prev| prev["role"] == "user" && prev["content"].is_string())
            {
                let mut combined = last["content"].as_str().unwrap_or_default().to_owned();
                if !combined.is_empty() {
                    combined.push_str("\n\n");
                }
                combined.push_str(message["content"].as_str().unwrap_or_default());
                last["content"] = json!(combined);
                continue;
            }
        }
        out.push(message);
    }
    out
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
    let key = replay_key(provider);
    let level = effort(io, provider);
    let copilot = oauth::vendor(provider) == Some(Vendor::Copilot);
    let build = || {
        let state = io.wire.borrow().clone();
        // OpenAI's own endpoint does not take the field.
        let key = (!io.no_replay.get() && !crate::provider_config::host_is(endpoint, "openai.com"))
            .then_some(key.as_str());
        let mut converted = openai_messages(messages, key).0;
        if state.merge_roles {
            converted = coalesce_openai_user_roles(converted);
        }
        if !state.plain
            && !state.one_shot
            && io.response_limit.is_none()
            && wire::takes_cache_marks(endpoint, &provider.model)
        {
            wire::mark_chat(&mut converted, state.note);
        }
        let mut body = json!({
            "model": provider.model,
            "messages": converted,
            "max_tokens": if io.response_limit.is_some() { 2048 } else { state.budget(provider) },
            "stream": true,
        });
        if !state.no_stream_options {
            body["stream_options"] = json!({"include_usage": true});
        }
        if let Some(format) = &io.response_format {
            // Local structured triage shares the output budget with reasoning.
            body["max_tokens"] = json!(4096);
            body["response_format"] = format.clone();
        }
        if let Some(level) = level {
            body["reasoning_effort"] = json!(level);
        }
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
        let mut request = io.client.post(join_url(endpoint, "chat/completions"));
        request = apply_provider_headers(request, provider);
        if let Some(secret) = secret {
            request = oauth::authenticate_async(request, provider, secret);
        }
        if copilot {
            request = request.headers(copilot_headers(messages, state.note));
        }
        (request, body)
    };
    let started = Instant::now();
    let response = send_with_fallback(io, &[400, 422], build)?;
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret));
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
    let mut truncated = false;
    let mut reasoning = String::new();
    let mut details: Vec<Value> = Vec::new();
    let mut finish = String::new();
    let mut refused = false;
    let mut keep = |message: &Value| {
        if let Some(text) = ["reasoning_content", "reasoning"]
            .iter()
            .find_map(|name| message[*name].as_str())
        {
            reasoning.push_str(text);
        }
        details.extend(
            message["reasoning_details"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        refused |= message["refusal"]
            .as_str()
            .is_some_and(|text| !text.is_empty());
    };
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
        let mut complete = false;
        let end = io.sse(response, |event, data| {
            let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                io.reject_output_if(true);
                return Ok(());
            };
            let choice = &chunk["choices"][0];
            usage(&chunk["usage"], &mut sample);
            if event == Some("error") || chunk["error"].is_object() {
                return Err(stream_failure(&chunk["error"], data, secret));
            }
            if choice["error"].is_object() {
                return Err(stream_failure(&choice["error"], data, secret));
            }
            if choice["finish_reason"] == "error" {
                return Err(ChatModelError::StreamIncomplete);
            }
            io.reject_output_if(
                choice["finish_reason"]
                    .as_str()
                    .is_some_and(|reason| reason != "stop"),
            );
            complete |= choice["finish_reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty());
            if choice["finish_reason"].as_str() == Some("length") {
                truncated = true;
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                finish = reason.to_owned();
            }
            let delta = &choice["delta"];
            keep(delta);
            io.reject_output_if(openai_non_text(delta));
            for key in ["reasoning_content", "reasoning"] {
                if let Some(text) = delta[key].as_str() {
                    acc.reasoning(text);
                }
            }
            let (thinking, text) = wire::content_parts(&delta["content"]);
            if !thinking.is_empty() {
                first.mark();
                acc.reasoning(&thinking);
            }
            if delta["content"].is_string() || !text.is_empty() {
                if !text.is_empty() {
                    first.mark();
                }
                acc.content(&text);
            }
            for call in delta["tool_calls"].as_array().into_iter().flatten() {
                first.mark();
                let index = call["index"]
                    .as_u64()
                    .unwrap_or_else(|| unindexed_call(&calls, call));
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
            Ok(())
        });
        io.capture_partial(&sample);
        check_stream(end, complete)?;
    } else {
        let raw = io.text(response)?;
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
        let choice = &parsed["choices"][0];
        usage(&parsed["usage"], &mut sample);
        if let Some(error) = [&parsed["error"], &choice["error"]]
            .into_iter()
            .find(|error| error.is_object())
        {
            io.capture_partial(&sample);
            return Err(stream_failure(error, &raw, secret));
        }
        let message = &choice["message"];
        io.reject_output_if(
            openai_non_text(message)
                || choice["finish_reason"]
                    .as_str()
                    .is_some_and(|reason| reason != "stop"),
        );
        if choice["finish_reason"].as_str() == Some("length") {
            truncated = true;
        }
        finish = choice["finish_reason"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        keep(message);
        for key in ["reasoning_content", "reasoning"] {
            if let Some(text) = message[key].as_str() {
                acc.reasoning(text);
            }
        }
        let (thinking, text) = wire::content_parts(&message["content"]);
        if !thinking.is_empty() {
            acc.reasoning(&thinking);
        }
        acc.content(&text);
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
    }
    sample.latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let completion = acc.finish(sample);
    // Never run a call of a refused or filtered reply.
    if refused || finish == "content_filter" {
        calls.clear();
        details.clear();
        reasoning.clear();
    }
    // A tool call written as text (XML tags emitted by local models when
    // native tool formatting slips) is not a final answer: ask again.
    let trimmed_reply = completion
        .text
        .trim_end()
        .trim_end_matches("```")
        .trim_end();
    let written_call = !tools.is_empty()
        && calls.is_empty()
        && [
            "</tool_call>",
            "</tool_calls>",
            "</function>",
            "</invoke>",
            "<|tool_call_end|>",
        ]
        .iter()
        .any(|tag| trimmed_reply.ends_with(tag));
    let stop = if refused || finish == "content_filter" {
        StopKind::Refused
    } else if written_call
        || finish == "tool_calls" && calls.values().all(|(_, name, _)| name.is_empty())
    {
        StopKind::Empty
    } else {
        StopKind::Final
    };
    let items = if !details.is_empty() {
        vec![json!({ "reasoning_details": details })]
    } else if !reasoning.is_empty() {
        vec![json!({ "reasoning_content": reasoning })]
    } else {
        Vec::new()
    };
    Ok(Turn {
        stop,
        reply: Reply {
            key: replay_key(provider),
            items,
            ..Default::default()
        },
        text: completion.text,
        thinking: completion.thinking,
        tool_calls: calls
            .into_values()
            .filter(|(_, name, _)| !name.is_empty())
            .map(|(id, name, arguments)| ToolCall {
                id: if id.is_empty() {
                    // Unique across the turns of a conversation. Board writes
                    // know this form as a generated ID.
                    format!("call-u{}", uuid::Uuid::new_v4().simple())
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
        truncated,
        reported,
    })
}

/// The entry of a streamed tool call that has no index: a new ID or name
/// starts a new call.
fn unindexed_call(calls: &BTreeMap<u64, (String, String, String)>, call: &Value) -> u64 {
    let Some((last, (id, name, _))) = calls.iter().next_back() else {
        return 0;
    };
    let new = match call["id"].as_str().filter(|new| !new.is_empty()) {
        Some(new) => !id.is_empty() && new != id,
        None => {
            !name.is_empty()
                && call["function"]["name"]
                    .as_str()
                    .is_some_and(|name| !name.is_empty())
        }
    };
    last + u64::from(new)
}

/// Copilot bills a request by who started it, and needs a header for images.
fn copilot_headers(messages: &[ModelMessage], note: bool) -> reqwest::header::HeaderMap {
    let history = &messages[..messages.len() - usize::from(note && !messages.is_empty())];
    let after_tools = history
        .iter()
        .rev()
        .take_while(|message| !matches!(message, ModelMessage::Assistant { .. }))
        .any(|message| matches!(message, ModelMessage::ToolResult { .. }));
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x-initiator",
        reqwest::header::HeaderValue::from_static(if after_tools { "agent" } else { "user" }),
    );
    if messages
        .iter()
        .any(|message| matches!(message, ModelMessage::UserImages { .. }))
    {
        headers.insert(
            "copilot-vision-request",
            reqwest::header::HeaderValue::from_static("true"),
        );
    }
    headers
}

fn openai_non_text(message: &Value) -> bool {
    !message["function_call"].is_null()
        || !message["refusal"].is_null()
        || (!message["tool_calls"].is_null()
            && !message["tool_calls"].as_array().is_some_and(Vec::is_empty))
}

const TURN_STATE: &str = "x-codex-turn-state";

/// The Responses input, and whether it holds replayed provider items.
fn codex_input(
    provider: &ProviderConfig,
    messages: &[ModelMessage],
    replay: bool,
) -> (Vec<Value>, bool) {
    let key = replay_key(provider);
    let mut input = Vec::new();
    let mut reply: Option<&Reply> = None;
    let mut replayed = false;
    for message in messages {
        match message {
            ModelMessage::System(_) => {}
            ModelMessage::Reply(next) => reply = Some(next),
            ModelMessage::User(text) | ModelMessage::Context { text, .. } => {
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
                let reply = reply.take();
                if let Some(reply) =
                    reply.filter(|reply| replay && reply.key == key && !reply.items.is_empty())
                {
                    input.extend(reply.items.iter().cloned());
                    replayed = true;
                    continue;
                }
                if !text.is_empty() {
                    let phase = match reply.and_then(|reply| reply.phase) {
                        Some(Phase::Commentary) => "commentary",
                        Some(Phase::FinalAnswer) => "final_answer",
                        None if tool_calls.is_empty() => "final_answer",
                        None => "commentary",
                    };
                    input.push(
                        json!({"role":"assistant","phase":phase,"content":[{"type":"output_text","text":text}]}),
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
    (input, replayed)
}

/// The Responses API: Codex sign-in, and OpenAI and Azure API keys.
fn responses(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
    provider_output: &std::cell::Cell<bool>,
) -> Result<Turn, ChatModelError> {
    let codex = oauth::vendor(provider) == Some(Vendor::Codex);
    let functions: Vec<Value> = tools
        .iter()
        .map(|tool| {
            let mut function = json!({
                "type":"function","name":tool["name"],"description":tool["description"],"parameters":tool["input_schema"],
            });
            // The API default is strict, which refuses optional arguments.
            if !codex {
                function["strict"] = json!(false);
            }
            function
        })
        .collect();
    let level = effort(io, provider);
    let build = || {
        let state = io.wire.borrow().clone();
        // The current form keeps the request a growing prefix: the system
        // prompt leads the input, and the note is not an eligible cache
        // boundary as a developer message.
        let current = !state.plain;
        let (mut input, _) = codex_input(provider, messages, !io.no_replay.get());
        let system = system_text(messages);
        if current {
            if let Some(last) = input
                .last_mut()
                .filter(|item| state.note && item["role"] == "user")
            {
                last["role"] = json!("developer");
            }
            if !system.is_empty() {
                input.insert(
                    0,
                    json!({"role":"developer","content":[{"type":"input_text","text":system}]}),
                );
            }
        }
        let mut body = json!({
            "model":provider.model,"input":input,
            "tools":functions,"tool_choice":"auto","parallel_tool_calls":true,"store":false,"stream":true,
        });
        if !current {
            body["instructions"] = json!(system);
        }
        if io.response_limit.is_some() {
            body["tool_choice"] = json!("none");
            body["parallel_tool_calls"] = json!(false);
        } else {
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
        if !codex {
            body["max_output_tokens"] = json!(if io.response_limit.is_some() {
                2048
            } else {
                state.budget(provider)
            });
            if functions.is_empty() {
                if let Some(object) = body.as_object_mut() {
                    object.remove("tools");
                    object.remove("tool_choice");
                    object.remove("parallel_tool_calls");
                }
            }
        }
        let session = state.session.filter(|_| current);
        if let Some(session) = &session {
            body["prompt_cache_key"] = json!(session);
        }
        if let Some(level) = level {
            body["reasoning"] = json!({ "effort": level });
        }
        let mut request = io.client.post(join_url(endpoint, "responses"));
        request = apply_provider_headers(request, provider);
        if let Some(secret) = secret {
            request = oauth::authenticate_async(request, provider, secret);
        }
        if codex && current {
            if let Some(session) = &session {
                request = request.header("session-id", session);
            }
            if let Some(turn) = &state.turn_state {
                request = request.header(TURN_STATE, turn);
            }
        }
        (request, body)
    };
    let start = Instant::now();
    let response = if codex {
        send_with_fallback(io, &[400], build)?
    } else {
        let (request, body) = build();
        let mut response = io.run(|| request.json(&body).send())?;
        // A stale replayed item: send once without.
        let no_replay = io.no_replay.get();
        if response.status().as_u16() == 400 && codex_input(provider, messages, !no_replay).1 {
            io.no_replay.set(true);
            let (request, body) = build();
            response = io
                .run(|| request.json(&body).send())
                .inspect_err(|_| io.no_replay.set(no_replay))?;
        }
        // A host or model without this API: use chat completions. When that
        // is refused too, the first answer stands, so that a context overflow
        // stays recognisable.
        let status = response.status().as_u16();
        if matches!(status, 400 | 404) {
            let mut snippet = Vec::new();
            read_snippet(io, &mut response, &mut snippet);
            io.wire.borrow_mut().plain = true;
            let turn = openai(io, provider, endpoint, secret, messages, tools, sink);
            match turn {
                Ok(turn) => {
                    io.wire.borrow_mut().refused = if status == 404 {
                        Some("the Responses API path".to_owned())
                    } else {
                        refused_field(&String::from_utf8_lossy(&snippet))
                    };
                    return Ok(turn);
                }
                Err(error) => {
                    io.wire.borrow_mut().plain = false;
                    io.no_replay.set(no_replay);
                    if !io.refused.get() {
                        return Err(error);
                    }
                    io.peeked.replace(snippet);
                }
            }
        }
        response
    };
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret));
    }
    if let Some(turn) = response
        .headers()
        .get(TURN_STATE)
        .and_then(|value| value.to_str().ok())
        .filter(|_| codex)
    {
        io.wire
            .borrow_mut()
            .turn_state
            .get_or_insert_with(|| turn.to_owned());
    }
    let mut first = FirstToken::new(start, &response);
    // Codex is decoded as SSE even if the server omits Content-Type.
    first.streaming = true;
    let mut observe = |event| {
        first.observe(&event);
        sink(event);
    };
    let mut acc = Accumulator::new(&mut observe);
    let mut calls = Vec::new();
    let mut reply = Reply {
        key: replay_key(provider),
        ..Default::default()
    };
    let mut reasoned = false;
    let mut unfinished = false;
    let mut refused = false;
    let mut reasoning_tokens = 0;
    let mut sample = UsageSample::default();
    let mut reported = ReportedUsage::default();
    let mut complete = false;
    let mut truncated = false;
    let end = io.sse(response, |_, data| {
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            io.reject_output_if(true);
            return Ok(());
        };
        match event["type"].as_str() {
            Some("response.output_text.delta") => {
                acc.content(event["delta"].as_str().unwrap_or_default())
            }
            Some("response.reasoning_summary_text.delta") => {
                acc.reasoning(event["delta"].as_str().unwrap_or_default())
            }
            Some("response.output_item.added" | "response.output_item.done") => {
                // Any received output item is provider output, including
                // function calls: the signal means the provider produced
                // output this turn, whatever the kind, so a tool-only stream
                // that disconnects before the completion marker must not
                // look empty to the retry guard and be billed twice.
                provider_output.set(true);
                let item = &event["item"];
                io.reject_output_if(!matches!(
                    item["type"].as_str(),
                    Some("message" | "reasoning")
                ));
                if event["type"] == "response.output_item.done" {
                    match item["phase"].as_str() {
                        Some("final_answer") => reply.phase = Some(Phase::FinalAnswer),
                        Some("commentary") if reply.phase.is_none() => {
                            reply.phase = Some(Phase::Commentary)
                        }
                        _ => {}
                    }
                    let encrypted = item["encrypted_content"].is_string();
                    reasoned |= item["type"] == "reasoning" && encrypted;
                    if matches!(item["type"].as_str(), Some("message" | "function_call"))
                        || encrypted
                    {
                        // Without storage, the provider cannot resolve item ids.
                        let mut item = item.clone();
                        if let Some(object) = item.as_object_mut() {
                            object.remove("id");
                            object.remove("status");
                        }
                        reply.items.push(item);
                    }
                }
                if event["type"] == "response.output_item.done" && item["type"] == "function_call" {
                    first.mark();
                    calls.push(ToolCall {
                        id: item["call_id"].as_str().unwrap_or_default().into(),
                        name: item["name"].as_str().unwrap_or_default().into(),
                        arguments: parse_arguments(item["arguments"].as_str().unwrap_or_default()),
                    });
                }
            }
            Some("response.completed" | "response.incomplete") => {
                let incomplete = event["type"] == "response.incomplete";
                if incomplete
                    && event["response"]["incomplete_details"]["reason"].as_str()
                        != Some("max_output_tokens")
                {
                    let detail = event.get("error").unwrap_or(&event["response"]["error"]);
                    return Err(stream_failure(detail, data, secret));
                }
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
                sample.cache_write_tokens = usage["input_tokens_details"]["cache_write_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                reasoning_tokens = usage["output_tokens_details"]["reasoning_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                unfinished = event["response"]["end_turn"].as_bool() == Some(false);
                truncated |= incomplete;
                complete = true;
            }
            Some("response.refusal.delta" | "response.refusal.done") => {
                refused = true;
                io.reject_output_if(true);
            }
            Some("response.failed" | "error") => {
                let detail = event.get("error").unwrap_or(&event["response"]["error"]);
                return Err(stream_failure(detail, data, secret));
            }
            _ => {}
        }
        Ok(())
    });
    io.capture_partial(&sample);
    check_stream(end, complete)?;
    // A bounded model-only turn fails closed on truncation: a partial
    // answer is never returned as if it were complete.
    io.reject_output_if(!complete || truncated);
    sample.latency_ms = start.elapsed().as_millis().max(1) as u64;
    let completion = acc.finish(sample);
    // Without reasoning, the plain form says the same.
    if !reasoned {
        reply.items.clear();
    }
    let stop = if refused {
        calls.clear();
        reply.items.clear();
        StopKind::Refused
    } else if unfinished || reply.phase == Some(Phase::Commentary) {
        StopKind::Commentary
    } else {
        StopKind::Final
    };
    Ok(Turn {
        stop,
        reply,
        text: completion.text,
        thinking: completion.thinking,
        tool_calls: calls,
        sample: completion.sample,
        ttft_ms: first.elapsed.get(),
        truncated,
        reported,
        reasoning_tokens,
    })
}

// ------------------------------------------------------------- Anthropic --

/// Add blocks to the request. Anthropic requires alternating roles:
/// consecutive same-role turns (several tool results, or a result then a user
/// note) merge.
fn push_turn(out: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    // Context goes inside the last tool result, so that no text block
    // follows it, and else as a text block of the user turn.
    if role == "context" {
        let block = json!({"type": "text", "text": blocks[0]});
        if let Some(result) = out
            .last_mut()
            .and_then(|message| message["content"].as_array_mut()?.last_mut())
            .filter(|block| block["type"] == "tool_result")
        {
            if result["content"].is_string() {
                let output = result["content"].take();
                result["content"] = if output == "" {
                    json!([])
                } else {
                    json!([{"type": "text", "text": output}])
                };
            }
            if let Some(content) = result["content"].as_array_mut() {
                content.push(block);
            }
            return;
        }
        match out
            .last_mut()
            .filter(|message| message["role"] == "user")
            .and_then(|message| message["content"].as_array_mut())
        {
            Some(content) => content.push(block),
            None => out.push(json!({"role": "user", "content": [block]})),
        }
        return;
    }
    if let Some(last) = out.last_mut() {
        if last["role"] == role {
            if let Some(content) = last["content"].as_array_mut() {
                content.extend(blocks);
                return;
            }
        }
    }
    out.push(json!({"role": role, "content": blocks}));
}

/// The message and block where the last message of the operator ends.
fn note_operator(operators: &mut Vec<(usize, usize)>, out: &[Value]) {
    let at = out.len() - 1;
    let blocks = out[at]["content"].as_array().map_or(0, Vec::len);
    if operators.last().is_some_and(|last| last.0 == at) {
        operators.pop();
    }
    operators.push((at, blocks));
}

#[cfg(test)]
fn anthropic_messages(messages: &[ModelMessage], key: Option<&str>) -> Vec<Value> {
    anthropic_history(messages, key).0
}

/// The request messages, and where each message of the operator ends. `key`
/// names the target that takes its thinking blocks back.
fn anthropic_history(
    messages: &[ModelMessage],
    key: Option<&str>,
) -> (Vec<Value>, Vec<(usize, usize)>) {
    let mut out: Vec<Value> = Vec::new();
    let mut operators = Vec::new();
    let mut replay: Option<&Reply> = None;
    for message in messages {
        match message {
            ModelMessage::System(_) => {}
            ModelMessage::Context { text, .. } => push_turn(&mut out, "context", vec![json!(text)]),
            ModelMessage::Reply(reply) => {
                replay = Some(reply.as_ref())
                    .filter(|reply| key == Some(reply.key.as_str()) && !reply.items.is_empty());
            }
            ModelMessage::User(text) => {
                push_turn(
                    &mut out,
                    "user",
                    vec![json!({"type": "text", "text": text})],
                );
                note_operator(&mut operators, &out);
            }
            ModelMessage::UserImages { text, images } => {
                let mut blocks = vec![json!({"type":"text","text":text})];
                blocks.extend(images.iter().map(|image| json!({
                    "type":"image","source":{"type":"base64","media_type":image.mime,"data":image.data_base64},
                })));
                push_turn(&mut out, "user", blocks);
                note_operator(&mut operators, &out);
            }
            ModelMessage::Assistant { text, tool_calls } => {
                if let Some(reply) = replay.take() {
                    push_turn(&mut out, "assistant", reply.items.clone());
                    continue;
                }
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for call in tool_calls {
                    blocks.push(json!({
                        "type": "tool_use", "id": call.id, "name": call.name,
                        "input": wire::object_arguments(&call.arguments),
                    }));
                }
                if !blocks.is_empty() {
                    push_turn(&mut out, "assistant", blocks);
                }
            }
            ModelMessage::ToolResult { id, output } => {
                let mut block =
                    json!({"type": "tool_result", "tool_use_id": id, "content": output});
                if wire::failed_result(output) {
                    block["is_error"] = json!(true);
                }
                push_turn(&mut out, "user", vec![block]);
            }
        }
    }
    (out, operators)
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
    let key = replay_key(provider);
    let level = effort(io, provider);
    let build = || {
        let state = io.wire.borrow().clone();
        let replay = (!io.no_replay.get()).then_some(key.as_str());
        let (mut converted, operators) = anthropic_history(messages, replay);
        let marked = !state.plain && !state.one_shot && io.response_limit.is_none();
        if marked {
            // Context blocks are not in a saved history, so a mark for a
            // later turn goes on the message before them.
            wire::mark_history(&mut converted, &operators);
        }
        let system = system_text(messages);
        let mut body = json!({
            "model": provider.model,
            "system": system,
            "messages": converted,
            "max_tokens": if io.response_limit.is_some() { 2048 } else { state.budget(provider) },
            "stream": true,
        });
        if marked && !system.is_empty() {
            body["system"] = json!([{"type": "text", "text": system,
                "cache_control": {"type": "ephemeral"}}]);
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        if let Some(level) = level {
            body["output_config"] = json!({ "effort": level });
        }
        let mut request = io
            .client
            .post(join_url(endpoint, "v1/messages"))
            .header("anthropic-version", "2023-06-01");
        request = apply_provider_headers(request, provider);
        if let Some(secret) = secret {
            request = oauth::authenticate_async(request, provider, secret);
        }
        (request, body)
    };
    let started = Instant::now();
    let response = send_with_fallback(io, &[400], build)?;
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret));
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
    let mut blocks: BTreeMap<u64, Value> = BTreeMap::new();
    let mut stop_reason = None;
    if first.streaming {
        let mut complete = false;
        let end = io.sse(response, |name, data| {
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                io.reject_output_if(true);
                return Ok(());
            };
            let index = event["index"].as_u64().unwrap_or(0);
            if name == Some("error") || event["type"] == "error" {
                return Err(stream_failure(&event["error"], data, secret));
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
                    blocks.insert(index, block.clone());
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
                    if let Some(block) = blocks.get_mut(&index) {
                        for field in ["text", "thinking", "signature"] {
                            if let Some(part) = delta[field].as_str() {
                                let text = block[field].as_str().unwrap_or("").to_owned() + part;
                                block[field] = json!(text);
                            }
                        }
                    }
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
                    if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                        stop_reason = Some(reason.to_owned());
                    }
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
            Ok(())
        });
        io.capture_partial(&sample);
        check_stream(end, complete)?;
    } else {
        let raw = io.text(response)?;
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
        io.reject_output_if(anthropic_non_stop(&parsed));
        stop_reason = parsed["stop_reason"].as_str().map(str::to_owned);
        for (index, block) in parsed["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            io.reject_output_if(anthropic_non_text(block));
            blocks.insert(index as u64, block.clone());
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
    for (index, (_, _, arguments)) in &calls {
        if let Some(block) = blocks.get_mut(index) {
            block["input"] = parse_arguments(arguments);
        }
    }
    let mut reply = anthropic_reply(replay_key(provider), blocks.into_values().collect());
    let (truncated, stop) = wire::anthropic_stop(stop_reason.as_deref());
    // Never run a call of a refused or unexplained reply.
    if matches!(stop, StopKind::Refused | StopKind::Unknown) {
        calls.clear();
        reply.items.clear();
    }
    sample.latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let completion = acc.finish(sample);
    Ok(Turn {
        stop,
        reply,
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
        truncated,
        reported,
    })
}

/// The blocks to send back, when they hold signed or redacted thinking.
fn anthropic_reply(key: String, mut items: Vec<Value>) -> Reply {
    let filled = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    // The provider refuses unsigned thinking and empty text.
    items.retain(|block| match block["type"].as_str() {
        Some("thinking") => filled(&block["signature"]),
        Some("text") => filled(&block["text"]),
        _ => true,
    });
    if !items.iter().any(|block| {
        matches!(
            block["type"].as_str(),
            Some("thinking" | "redacted_thinking")
        )
    }) {
        items.clear();
    }
    Reply {
        key,
        items,
        ..Default::default()
    }
}

/// The model parts to send back, when one of them is signed.
fn gemini_reply(key: String, parsed: &Value) -> Reply {
    let mut items = parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !items
        .iter()
        .any(|part| part["thoughtSignature"].is_string())
    {
        items.clear();
    }
    Reply {
        key,
        items,
        ..Default::default()
    }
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

/// Gemini requires alternating `user` and `model` turns; merge adjacent
/// same-role contents (e.g. tool results followed by injected context or notes)
/// by extending the previous entry's `parts`.
fn push_gemini_turn(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = contents.last_mut().filter(|item| item["role"] == role) {
        if let Some(existing) = last["parts"].as_array_mut() {
            existing.extend(parts);
            return;
        }
    }
    contents.push(json!({"role": role, "parts": parts}));
}

fn gemini(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    if provider.model.trim().is_empty() {
        return Err(ChatModelError::MissingModel);
    }
    let model = &provider.model;
    // Gemini answers function calls by name, not id: map ids from the calls
    // that precede each result.
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut contents: Vec<Value> = Vec::new();
    // Parts and call ids that go back as the provider sent them: a signature
    // belongs to its exact part.
    let key = replay_key(provider);
    let mut replay: Option<&Reply> = None;
    let mut provider_ids: HashSet<&str> = HashSet::new();
    for message in messages {
        match message {
            ModelMessage::System(_) => {}
            ModelMessage::Reply(reply) => {
                replay = Some(reply.as_ref())
                    .filter(|reply| reply.key == key && !reply.items.is_empty());
            }
            ModelMessage::User(text) | ModelMessage::Context { text, .. } => {
                push_gemini_turn(&mut contents, "user", vec![json!({"text": text})]);
            }
            ModelMessage::UserImages { text, images } => {
                let mut parts = vec![json!({"text":text})];
                parts.extend(images.iter().map(|image| {
                    json!({
                        "inlineData":{"mimeType":image.mime,"data":image.data_base64}
                    })
                }));
                push_gemini_turn(&mut contents, "user", parts);
            }
            ModelMessage::Assistant { text, tool_calls } => {
                if let Some(reply) = replay.take() {
                    for call in tool_calls {
                        names.insert(call.id.clone(), call.name.clone());
                    }
                    provider_ids.extend(
                        reply
                            .items
                            .iter()
                            .filter_map(|part| part["functionCall"]["id"].as_str()),
                    );
                    push_gemini_turn(&mut contents, "model", reply.items.clone());
                    continue;
                }
                let mut parts = Vec::new();
                if !text.is_empty() {
                    parts.push(json!({"text": text}));
                }
                for call in tool_calls {
                    names.insert(call.id.clone(), call.name.clone());
                    let args = wire::object_arguments(&call.arguments);
                    parts.push(json!({"functionCall": {"name": call.name, "args": args}}));
                }
                push_gemini_turn(&mut contents, "model", parts);
            }
            ModelMessage::ToolResult { id, output } => {
                let mut response = json!({
                    "name": names.get(id).cloned().unwrap_or_default(),
                    "response": {"content": output},
                });
                if provider_ids.contains(id.as_str()) {
                    response["id"] = json!(id);
                }
                let part = json!({"functionResponse": response});
                push_gemini_turn(&mut contents, "user", vec![part]);
            }
        }
    }
    let level = effort(io, provider);
    let build = || {
        let state = io.wire.borrow().clone();
        let mut body = json!({
            "contents": contents,
            "systemInstruction": {"parts": [{"text": system_text(messages)}]},
            "generationConfig": {"maxOutputTokens": if io.response_limit.is_some() { 2048 } else { state.budget(provider) }},
        });
        if let Some(level) = level {
            body["generationConfig"]["thinkingConfig"] = json!({ "thinkingLevel": level });
        }
        if !tools.is_empty() {
            // The older field takes only a subset of JSON Schema.
            let schema = if state.plain {
                "parameters"
            } else {
                "parametersJsonSchema"
            };
            body["tools"] = json!([{"functionDeclarations": tools
                .iter()
                .map(|tool| {
                    let mut function = json!({
                        "name": tool["name"],
                        "description": tool["description"],
                    });
                    function[schema] = if state.plain {
                        sanitize_plain_schema(&tool["input_schema"])
                    } else {
                        tool["input_schema"].clone()
                    };
                    function
                })
                .collect::<Vec<_>>()}]);
        }
        let (url, body) = oauth::gemini_request(provider, endpoint, model, body);
        let mut request = io.client.post(url);
        request = apply_provider_headers(request, provider);
        if let Some(secret) = secret {
            request = oauth::authenticate_async(request, provider, secret);
        }
        (request, body)
    };
    let started = Instant::now();
    let response = send_with_fallback(io, &[400], build)?;
    if !response.status().is_success() {
        return Err(request_status_error(io, response, secret));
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
    let (truncated, stop) = wire::gemini_stop(&parsed);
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
                id: call["id"].as_str().map_or_else(
                    || format!("gemini-call-{}", uuid::Uuid::new_v4()),
                    str::to_owned,
                ),
                name: call["name"].as_str().unwrap_or_default().to_string(),
                arguments: wire::object_arguments(&call["args"]),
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
    let mut reply = gemini_reply(replay_key(provider), &parsed);
    // Never run a call of a blocked, broken or unexplained reply.
    if matches!(
        stop,
        StopKind::Refused | StopKind::Empty | StopKind::Unknown
    ) {
        tool_calls.clear();
        reply.items.clear();
    }
    Ok(Turn {
        text: completion.text,
        thinking: completion.thinking,
        tool_calls,
        sample: completion.sample,
        reasoning_tokens,
        ttft_ms: None,
        truncated,
        stop,
        reply,
        reported,
    })
}

// --------------------------------------------------------------- Adapter --

/// Local token estimate for one history message.
pub fn message_tokens(message: &ModelMessage) -> usize {
    match message {
        ModelMessage::System(text)
        | ModelMessage::User(text)
        | ModelMessage::Context { text, .. } => crate::compaction::estimate_tokens(text),
        ModelMessage::UserImages { text, images } => crate::compaction::estimate_tokens(text)
            .saturating_add(images.len().saturating_mul(crate::compaction::IMAGE_TOKENS)),
        ModelMessage::ToolResult { output, .. } => crate::compaction::estimate_tokens(output),
        // Text and calls count with the assistant message. Count only what
        // the items add, at one token for four bytes.
        ModelMessage::Reply(reply) => reply
            .items
            .iter()
            .flat_map(|item| {
                [
                    "encrypted_content",
                    "signature",
                    "data",
                    "thoughtSignature",
                    "reasoning_content",
                ]
                .map(|key| &item[key])
            })
            .filter_map(Value::as_str)
            .map(|opaque| opaque.len().div_ceil(4))
            .sum(),
        ModelMessage::Assistant { text, tool_calls } => {
            crate::compaction::estimate_tokens(text)
                + crate::compaction::estimate_tokens(
                    &serde_json::to_string(tool_calls).unwrap_or_default(),
                )
        }
    }
}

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
    connection_recovery: bool,
    initial_route: InferenceRoute,
    active: Mutex<ActiveTarget>,
    fallback: Option<Failover>,
    fixed_target: Option<FixedTarget>,
    inline_drain: bool,
    validate_send: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
    record_send: Option<Arc<crate::forge_wait::TextRead>>,
    tools: Vec<Value>,
    events: Option<Mutex<mpsc::Sender<ChatEvent>>>,
    observer: Option<Arc<dyn Fn(ChatEvent) + Send + Sync>>,
    record: Arc<Mutex<AdapterRecord>>,
    context_sink: Option<ContextSink>,
    cancellation: Option<crate::subagents::Cancellation>,
    /// The project's run budget. Only card runs have one.
    run_meter: Option<crate::run_budget::RunMeter>,
    partial: Mutex<String>,
    reply: Mutex<Option<Reply>>,
    /// Set when the provider refused replayed items in this run.
    replay_refused: std::sync::atomic::AtomicBool,
    /// The request state of this run, for its current target.
    wire: Mutex<(String, wire::Wire)>,
    /// The next request ends with a note for that request only.
    note: std::sync::atomic::AtomicBool,
    fallback_notice: Mutex<Option<String>>,
}

struct ActiveTarget {
    provider: ProviderConfig,
    credential: crate::provider_config::AdmittedCredential,
    permit: Option<OwnedPermit>,
    inline_queue_head: Option<String>,
    remaining: VecDeque<ModelTarget>,
    usage: Vec<ModelUsage>,
}

pub(crate) struct Failover {
    pub providers: Arc<ProviderStore>,
    pub gate: Arc<ConcurrencyGate>,
    pub queue: Arc<crate::provider_queue::ProviderQueue>,
    pub local_only: bool,
}

struct FixedTarget {
    providers: Arc<ProviderStore>,
    gate: Arc<ConcurrencyGate>,
    queue: Arc<crate::provider_queue::ProviderQueue>,
    no_proxy: bool,
}

pub(crate) fn live_project_inference(
    board: &crate::board::Board,
    project: &str,
    expected: &crate::sandbox::ProjectSettings,
) -> Result<(), String> {
    let live = board
        .project_settings(project)
        .map_err(|error| error.to_string())?;
    // Refuse only when the live policy limits where the prompt may go more than
    // the policy this run started with. Loosening is safe, and plan mode is
    // enforced per tool call, so it is not an inference trust boundary.
    if (live.offline && !expected.offline) || (live.local_only && !expected.local_only) {
        return Err("Project inference policy changed; the request was not sent.".into());
    }
    Ok(())
}

#[cfg(test)]
mod live_project_inference_tests {
    use super::live_project_inference;
    use crate::board::Board;
    use crate::sandbox::ProjectSettings;

    fn check(expected: &ProjectSettings, live: &ProjectSettings) -> Result<(), String> {
        let board = Board::open_in_memory().unwrap();
        let project = board.create_project("fence").unwrap();
        board.set_project_settings(&project.id, live).unwrap();
        live_project_inference(&board, &project.id, expected)
    }

    #[test]
    fn only_a_stricter_destination_policy_refuses_the_request() {
        let base = ProjectSettings::default();
        let with = |f: fn(&mut ProjectSettings)| {
            let mut s = base.clone();
            f(&mut s);
            s
        };
        let offline = with(|s| s.offline = true);
        let local = with(|s| s.local_only = true);
        let plan = with(|s| s.plan_mode = true);

        // Tightening where the prompt may go refuses the request.
        assert!(check(&base, &offline).is_err());
        assert!(check(&base, &local).is_err());
        // Loosening, and plan mode in either direction, do not.
        assert!(check(&offline, &base).is_ok());
        assert!(check(&local, &base).is_ok());
        assert!(check(&base, &plan).is_ok());
        assert!(check(&plan, &base).is_ok());
        assert!(check(&base, &base).is_ok());
    }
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
        Self::new_admitted(
            provider,
            crate::provider_config::AdmittedCredential::static_access(secret),
            tools,
            events,
        )
    }

    pub(crate) fn new_admitted(
        provider: ProviderConfig,
        credential: crate::provider_config::AdmittedCredential,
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
                credential,
                permit: None,
                inline_queue_head: None,
                remaining: VecDeque::new(),
                usage,
            }),
            fallback: None,
            fixed_target: None,
            connection_recovery: false,
            inline_drain: false,
            validate_send: None,
            record_send: None,
            tools,
            events: events.map(Mutex::new),
            record: Arc::new(Mutex::new(AdapterRecord {
                model,
                ..Default::default()
            })),
            context_sink: None,
            cancellation: None,
            run_meter: None,
            partial: Mutex::new(String::new()),
            reply: Mutex::new(None),
            replay_refused: Default::default(),
            wire: Default::default(),
            note: Default::default(),
            fallback_notice: Default::default(),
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

    pub(crate) fn with_inline_queue_provider(mut self, provider: Option<&str>) -> Self {
        self.inline_drain = provider.is_some();
        if let Some(provider) = provider {
            let active = self.active.get_mut().expect("new adapter");
            active.inline_queue_head = Some(if active.permit.is_some() {
                active.provider.id.clone()
            } else {
                provider.to_owned()
            });
        }
        self
    }

    /// Record a request after all admission checks, before it is sent.
    pub(crate) fn with_send_record(mut self, record: Arc<crate::forge_wait::TextRead>) -> Self {
        self.record_send = Some(record);
        self
    }

    pub(crate) fn with_send_validation(
        mut self,
        validate: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.validate_send = Some(Arc::new(validate));
        self
    }

    pub(crate) fn with_worker_recovery(mut self, state: &std::path::Path, project: &str) -> Self {
        let provider = &self.active.get_mut().expect("new adapter").provider;
        self.connection_recovery =
            self.fixed_target.is_some() && local_recovery_pinned(state, project, provider);
        self
    }

    /// Keep the admitted target and credential for this automatic worker phase.
    /// Reacquire the same provider after a tool yields its slot; do not reload
    /// credentials or switch to a mutable alternate target.
    pub(crate) fn with_fixed_target(
        mut self,
        permit: OwnedPermit,
        providers: Arc<ProviderStore>,
        gate: Arc<ConcurrencyGate>,
        queue: Arc<crate::provider_queue::ProviderQueue>,
        no_proxy: bool,
    ) -> Self {
        let active = self.active.get_mut().expect("new adapter");
        active.remaining.clear();
        active.permit = Some(permit);
        self.fallback = None;
        self.fixed_target = Some(FixedTarget {
            providers,
            gate,
            queue,
            no_proxy,
        });
        self
    }

    /// This adapter sends one request: a cache write would not be read.
    pub(crate) fn single_request(mut self) -> Self {
        self.wire.get_mut().expect("new adapter").1.one_shot = true;
        self
    }

    pub(crate) fn with_cancellation(
        mut self,
        cancellation: crate::subagents::Cancellation,
    ) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    /// Apply the project's run budget to this card run.
    pub(crate) fn with_run_meter(mut self, meter: crate::run_budget::RunMeter) -> Self {
        self.run_meter = Some(meter);
        self
    }

    pub(crate) fn with_observer(mut self, observer: Arc<dyn Fn(ChatEvent) + Send + Sync>) -> Self {
        self.observer = Some(observer);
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
        self.wire.get_mut().expect("new adapter").1.session =
            Some(wire::session_key(&sink.scope, &sink.scope_id));
        self.context_sink = Some(sink);
        self
    }

    /// The state for a request to `provider`. Another target starts again.
    fn wire_for(&self, provider: &ProviderConfig) -> wire::Wire {
        let providers = self
            .fixed_target
            .as_ref()
            .map(|fixed| &fixed.providers)
            .or_else(|| self.fallback.as_ref().map(|failover| &failover.providers));
        let mut state = self.wire.lock().unwrap_or_else(|err| err.into_inner());
        let key = replay_key(provider);
        if state.0 != key {
            state.1 = wire::Wire {
                session: state.1.session.take(),
                one_shot: state.1.one_shot,
                ..Default::default()
            };
            state.0 = key;
        }
        state.1.plain |= providers.is_some_and(|providers| providers.is_plain(provider));
        state.1.output_limit = providers.and_then(|providers| providers.output_limit(provider));
        state.1.clone()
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

    fn take_reply(&self) -> Option<Reply> {
        self.reply.lock().ok()?.take()
    }

    fn request_note(&self, present: bool) {
        self.note
            .store(present, std::sync::atomic::Ordering::Relaxed);
    }

    fn reply_budget(&self) -> Option<u64> {
        let active = self.active.lock().ok()?;
        Some(self.wire_for(&active.provider).budget(&active.provider))
    }

    fn raise_reply_budget(&self) -> bool {
        let Ok(active) = self.active.lock() else {
            return false;
        };
        let mut wire = self.wire_for(&active.provider);
        let before = wire.budget(&active.provider);
        wire.raised = true;
        // Nothing to raise when the request carries no limit.
        let more = wire.sends_limit(&active.provider) && wire.budget(&active.provider) > before;
        if more {
            if let Ok(mut state) = self.wire.lock() {
                state.1.raised = true;
            }
        }
        more
    }

    fn prompt_size(&self, tokens: usize) {
        if let Ok(mut state) = self.wire.lock() {
            state.1.prompt = tokens as u64;
        }
    }

    fn keeps_meter(&self) -> bool {
        self.active
            .lock()
            .is_ok_and(|active| active.provider.protocol == ProviderProtocol::Anthropic)
    }

    fn take_fallback_notice(&self) -> Option<String> {
        self.fallback_notice.lock().ok()?.take()
    }

    fn yield_provider(&self) {
        if let Ok(mut active) = self.active.lock() {
            drop(active.permit.take());
        }
    }

    fn inline_queue_head(&self) -> Option<String> {
        self.active.lock().ok()?.inline_queue_head.clone()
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
        let note = self.note.swap(false, std::sync::atomic::Ordering::Relaxed);
        self.check_cancelled()?;
        self.take_partial();
        self.take_reply();
        // Only a card run has a run budget (turns, minutes, cost). Chat and
        // subagents started from chat have no limit of their own; the
        // operator stops them with Stop, and the project spending limits
        // apply as before.
        if let Some(meter) = &self.run_meter {
            meter.check_turns().map_err(AgentError::Tool)?;
            if let Some((limit, spending)) = meter.budget.max_cost_usd.zip(spending) {
                crate::spending::check_run_cost(spending, limit).map_err(AgentError::Tool)?;
            }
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
        let providers = self
            .fixed_target
            .as_ref()
            .map(|fixed| &fixed.providers)
            .or_else(|| self.fallback.as_ref().map(|failover| &failover.providers));
        let queue = self
            .fixed_target
            .as_ref()
            .map(|fixed| fixed.queue.as_ref())
            .or_else(|| {
                self.fallback
                    .as_ref()
                    .map(|failover| failover.queue.as_ref())
            });
        let mut retries = 0;
        let mut retry_budget = crate::chat_model::MAX_RETRY_AFTER;
        // The client carries the admitted target's request timeout and local
        // TLS opt-in, so every provider this loop can reach is honoured. A
        // failover returns ModelSwitched and the run loop re-enters this
        // method, so each target gets its own client; a retry inside one call
        // keeps the same provider and reuses this client.
        let mut client = if self.wire.lock().is_ok_and(|state| state.1.one_shot) {
            stream_client(Some(&active.provider), STREAM_IDLE, ONE_SHOT_TOTAL)
        } else {
            RequestIo::provider_client_for(Some(&active.provider))
        };
        if let Some(fixed) = &self.fixed_target {
            if fixed.no_proxy {
                client = client.no_proxy();
            }
        }
        let io = RequestIo::build(self.cancellation.as_ref(), client, None)
            .map_err(|err| AgentError::Tool(err.to_string()))?;
        let turn = loop {
            let check_retry = || {
                self.check_cancelled()?;
                if let Some(validate) = &self.validate_send {
                    validate().map_err(AgentError::Tool)?;
                }
                Ok(())
            };
            if let Some(gate) = gate.filter(|_| active.permit.is_none()) {
                // This drained item has already claimed the head. Work
                // behind it cannot advance while an inline drain runs it.
                let queue = queue
                    .filter(|_| active.inline_queue_head.as_deref() != Some(&active.provider.id));
                active.permit = Some(wait_provider_slot(
                    gate,
                    queue,
                    &active.provider,
                    check_retry,
                )?);
                if self.inline_drain {
                    active.inline_queue_head = Some(active.provider.id.clone());
                }
            }
            let request_id = spending.map(|s| s.begin(&active.provider)).transpose()?;
            // Spending admission can wait for the ledger. Check the live
            // binding after that wait and never replace the admitted secret.
            let admitted = check_retry().and_then(|()| {
                if let Some(providers) = providers {
                    let ActiveTarget {
                        provider,
                        credential,
                        ..
                    } = &mut *active;
                    providers
                        .revalidate_model_credential(provider, credential)
                        .map_err(|error| AgentError::Tool(error.to_string()))?;
                }
                // An OAuth refresh can wait on the authentication service.
                check_retry()?;
                match &self.record_send {
                    Some(record) => record.sending().map_err(AgentError::Tool),
                    None => Ok(()),
                }
            });
            if let Err(error) = admitted {
                drop(active.permit.take());
                if let Some((spending, id)) = spending.zip(request_id.as_deref()) {
                    spending.finish_without_charge(id)?;
                }
                return Err(error);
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
            io.partial_usage.take();
            io.refused.set(false);
            // The retry arms below (transient_delay) only re-send a NotSent
            // connector failure or a Transient HTTP error, both decided
            // before any provider output exists, so the provider-output
            // signal has nothing to guard here.
            let mut provider_output = false;
            let refused = &self.replay_refused;
            io.no_replay
                .set(refused.load(std::sync::atomic::Ordering::Relaxed));
            let mut state = self.wire_for(&active.provider);
            state.note = note;
            io.wire.replace(state);
            let answer = converse_with(
                &io,
                &active.provider,
                active.credential.access.as_deref(),
                messages,
                &self.tools,
                &mut sink,
                &mut provider_output,
            );
            refused.store(io.no_replay.get(), std::sync::atomic::Ordering::Relaxed);
            if let Ok(mut state) = self.wire.lock() {
                state.1 = io.wire.take();
                // A final answer ends the turn and its sticky routing.
                if answer.as_ref().is_ok_and(|turn| {
                    turn.tool_calls.is_empty()
                        && !turn.truncated
                        && !turn.text.is_empty()
                        && turn.stop == StopKind::Final
                }) {
                    state.1.turn_state = None;
                }
                if answer.as_ref().is_ok_and(|turn| !turn.truncated) {
                    state.1.raised = false;
                }
                // Keep what was learned for later turns, and report it once.
                let field = state.1.refused.take();
                let learned = providers.zip(field).filter(|_| answer.is_ok());
                if let Some((providers, field)) = learned {
                    let notice = providers.learn_plain(&active.provider, &field);
                    if let (Some(notice), Ok(mut slot)) = (notice, self.fallback_notice.lock()) {
                        *slot = Some(notice);
                    }
                }
            }
            if let Some(record) = &self.record_send {
                record.answered(matches!(
                    &answer,
                    Err(error) if io.refused.get()
                        || matches!(
                            error,
                            ChatModelError::NotSent
                                | ChatModelError::MissingEndpoint
                                | ChatModelError::MissingModel
                                | ChatModelError::NoCredential(_)
                        )
                ));
            }
            match answer {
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
                Err(error) if self.cancelled() && !error.rejected_before_inference() => {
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
                    let mut sample = io.partial_usage.take().unwrap_or_default();
                    if error.rejected_before_inference() {
                        sample.cost = Some(0.0);
                    }
                    sample.latency_ms = latency;
                    record(
                        &sample,
                        crate::agent::InferenceMeasurements {
                            requests: 1,
                            errors: 1,
                            ..Default::default()
                        },
                    )?;
                    let protocol = active.provider.protocol;
                    let usage = active.usage.last_mut().expect("active model usage");
                    usage.metrics.requests += 1;
                    usage.metrics.errors += 1;
                    if sample.input_tokens != 0
                        || sample.output_tokens != 0
                        || sample.cache_read_tokens != 0
                        || sample.cache_write_tokens != 0
                        || sample.cost.is_some_and(|cost| cost != 0.0)
                    {
                        accumulate(&mut usage.sample, &sample, protocol, usage.turns == 0);
                        usage.turns += 1;
                    } else {
                        usage.sample.latency_ms += latency;
                    }
                    if let Ok(mut record) = self.record.lock() {
                        record.requests += 1;
                        record.errors += 1;
                        record.sample.latency_ms += latency;
                    }
                    let delay = if self.connection_recovery {
                        // This opt-in replaces, rather than extends, general
                        // retries. A response or ambiguous send is terminal.
                        reconnect_delay(&error, provider_output, retries)
                    } else {
                        transient_delay(&error, retries, RetryPolicy::of(&active.provider))
                            .filter(|delay| *delay <= retry_budget)
                    };
                    if let Some(delay) = delay.filter(|_| self.validate_send.is_some()) {
                        drop(active.permit.take());
                        wait_for_retry(delay, self.cancellation.as_ref())?;
                        if !self.connection_recovery {
                            retry_budget -= delay;
                        }
                        retries = retries.saturating_add(1);
                        // Each request, including a retry, passes through
                        // spending admission and gets its own usage intent.
                        continue;
                    }
                    if let Some(failover) = self.fallback.as_ref().filter(|_| {
                        matches!(
                            error,
                            ChatModelError::Transient { .. }
                                | ChatModelError::NotSent
                                | ChatModelError::Quota { partial: false, .. }
                                | ChatModelError::Auth(_)
                        )
                    }) {
                        // Release A before acquiring B, including when the
                        // next model uses the same provider's only slot.
                        drop(active.permit.take());
                        // The allowed route was resolved under a policy
                        // snapshot. Do not use it if the live policy changed.
                        check_retry()?;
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
                            let Ok(credential) =
                                failover.providers.admit_model_credential(&provider, true)
                            else {
                                continue;
                            };
                            if provider.auth != crate::provider_config::AuthSource::None
                                && !credential
                                    .access
                                    .as_deref()
                                    .is_some_and(|secret| !secret.trim().is_empty())
                            {
                                continue;
                            }
                            let permit =
                                if active.inline_queue_head.as_deref() == Some(&provider.id) {
                                    failover.gate.try_acquire_owned(&provider.id).map(Some)
                                } else {
                                    failover
                                        .queue
                                        .try_acquire_unqueued(&failover.gate, &provider.id)
                                };
                            let Ok(Some(permit)) = permit else {
                                continue;
                            };
                            check_retry()?;
                            let from = label(&active.provider);
                            let to = label(&provider);
                            let reason = error.to_string();
                            active.usage.push(empty_usage(&provider));
                            active.provider = provider;
                            active.credential = credential;
                            active.permit = Some(permit);
                            if self.inline_drain {
                                active.inline_queue_head = Some(active.provider.id.clone());
                            }
                            if let Ok(mut record) = self.record.lock() {
                                record.model = to.clone();
                            }
                            return Ok(ModelResponse::ModelSwitched { from, to, reason });
                        }
                    }
                    let provider = &active.provider;
                    let target = format!("Provider {} model {}", provider.name, provider.model);
                    return Err(match error {
                        ChatModelError::Quota { .. } => AgentError::ProviderQuota(format!(
                            "{target}: usage or billing limit reached; add credit, check your plan, or choose another model."
                        )),
                        ChatModelError::NotSent => AgentError::Tool(format!(
                            "{target}: the server is not reachable ({} connection attempts). Start the server or correct the provider address, then unblock the card or send the message again.",
                            retries.saturating_add(1)
                        )),
                        ChatModelError::Transient { .. } => {
                            AgentError::Tool(format!(
                                "{target}: temporary failure after {} attempts ({error}).",
                                retries.saturating_add(1)
                            ))
                        }
                        _ => AgentError::Tool(format!("{target}: {error}")),
                    });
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
            if let Some(meter) = &self.run_meter {
                meter.count_turn();
            }
        }
        if let Ok(mut reply) = self.reply.lock() {
            *reply = (!turn.truncated).then_some(Reply {
                stop: turn.stop,
                ..turn.reply
            });
        }
        // A provider token-limit stop is never a usable answer: report it
        // as truncated with the partial text, after the same usage and
        // spending accounting as any other completed turn.
        Ok(if turn.truncated {
            ModelResponse::Truncated(turn.text)
        } else if turn.tool_calls.is_empty() {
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

#[cfg(test)]
mod anthropic_builder_tests {
    use super::anthropic_messages;
    use crate::agent::{ModelMessage, ToolCall};
    use serde_json::json;

    /// Anthropic merges consecutive same-role turns. A batch that appends a
    /// user note after its tool results must keep the tool_result blocks
    /// first in the merged user turn — they belong to the assistant's
    /// tool_use blocks — with the note text after them.
    #[test]
    fn merged_user_turn_keeps_tool_results_before_user_text() {
        let messages = vec![
            ModelMessage::System("system".into()),
            ModelMessage::Assistant {
                text: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: "call-1".into(),
                        name: "read".into(),
                        arguments: json!({"path": "a.txt"}),
                    },
                    ToolCall {
                        id: "call-2".into(),
                        name: "read".into(),
                        arguments: json!({"path": "b.txt"}),
                    },
                ],
            },
            ModelMessage::ToolResult {
                id: "call-1".into(),
                output: "result one".into(),
            },
            ModelMessage::ToolResult {
                id: "call-2".into(),
                output: "result two".into(),
            },
            ModelMessage::User("a note after the results".into()),
        ];
        let out = anthropic_messages(&messages, None);
        assert_eq!(
            out.len(),
            2,
            "the system prompt is skipped and the batch merges: {out:#?}"
        );
        assert_eq!(out[0]["role"], "assistant");
        let ids: Vec<_> = out[0]["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["id"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(ids, ["call-1", "call-2"], "tool_use blocks keep call order");
        assert_eq!(out[1]["role"], "user");
        let blocks = out[1]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 3, "one merged user turn: {blocks:#?}");
        for (index, id) in ["call-1", "call-2"].into_iter().enumerate() {
            assert_eq!(blocks[index]["type"], "tool_result");
            assert_eq!(blocks[index]["tool_use_id"], id);
        }
        assert_eq!(blocks[2]["type"], "text");
        assert_eq!(blocks[2]["text"], "a note after the results");
    }
}

#[cfg(test)]
mod token_limit_stop_tests {
    use super::*;
    use crate::provider_config::{AuthSource, ProviderProtocol};

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    fn fixture(endpoint: &str, protocol: ProviderProtocol) -> ProviderConfig {
        ProviderStore::open_in_memory()
            .unwrap()
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                "model",
                Some(endpoint),
                AuthSource::None,
                protocol,
            )
            .unwrap()
    }

    fn sse(body: &str) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
        tiny_http::Response::from_string(body.to_string()).with_header(
            tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
        )
    }

    /// One turn against a one-shot fixture server: send the request, reply
    /// with `respond`, and return the adapter result.
    fn serve(
        adapter: &ProviderAdapter,
        server: &tiny_http::Server,
        respond: impl FnOnce(tiny_http::Request),
    ) -> Result<ModelResponse, AgentError> {
        std::thread::scope(|scope| {
            let request = scope.spawn(|| adapter.infer(&[ModelMessage::User("hello".into())]));
            let mut received = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
            let mut body = String::new();
            received.as_reader().read_to_string(&mut body).unwrap();
            if !received.url().ends_with("/responses") {
                assert_reply_budget(&body);
            }
            respond(received);
            request.join().unwrap()
        })
    }

    fn assert_reply_budget(body: &str) {
        let sent: Value = serde_json::from_str(body).unwrap();
        // The generation request scales its reply budget with the model's
        // context window instead of a fixed default.
        let requested = sent
            .get("max_tokens")
            .filter(|value| !value.is_null())
            .or_else(|| {
                sent["generationConfig"]
                    .get("maxOutputTokens")
                    .filter(|value| !value.is_null())
            })
            .expect("a generation request must set a reply budget");
        assert_eq!(
            requested,
            &json!(4096),
            "fixture model has no known window: {sent}"
        );
    }

    /// OpenAI SSE: a `length` stop with a partial tool call must not become
    /// ToolCalls; the partial text comes back as Truncated.
    #[test]
    fn openai_sse_length_finish_with_partial_tool_call_is_not_usable() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let adapter = ProviderAdapter::new(
            fixture(
                &format!("http://{}", server.server_addr()),
                ProviderProtocol::OpenAI,
            ),
            None,
            vec![json!({"name": "glob", "description": "d", "input_schema": {"type": "object"}})],
            None,
        );
        let result = serve(&adapter, &server, |request| {
            request.respond(sse(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial answer\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"glob\",\"arguments\":\"{\\\"pat\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
                "data: [DONE]\n\n",
            ))).unwrap()
        });
        assert!(
            matches!(&result, Ok(ModelResponse::Truncated(text)) if text.contains("partial answer")),
            "{result:?}"
        );
    }

    /// OpenAI plain JSON: the same `length` stop on the non-streaming body.
    #[test]
    fn openai_json_length_finish_is_not_usable() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let adapter = ProviderAdapter::new(
            fixture(
                &format!("http://{}", server.server_addr()),
                ProviderProtocol::OpenAI,
            ),
            None,
            vec![],
            None,
        );
        let result =
            serve(&adapter, &server, |request| {
                request.respond(tiny_http::Response::from_string(
                r#"{"choices":[{"message":{"content":"partial"},"finish_reason":"length"}]}"#,
            )).unwrap()
            });
        assert!(
            matches!(&result, Ok(ModelResponse::Truncated(text)) if text.contains("partial")),
            "{result:?}"
        );
    }

    /// Anthropic SSE: `max_tokens` stop with truncated tool arguments.
    #[test]
    fn anthropic_max_tokens_stop_is_not_usable() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let adapter = ProviderAdapter::new(
            fixture(
                &format!("http://{}", server.server_addr()),
                ProviderProtocol::Anthropic,
            ),
            None,
            vec![json!({"name": "glob", "description": "d", "input_schema": {"type": "object"}})],
            None,
        );
        let result = serve(&adapter, &server, |request| {
            request.respond(sse(concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call_1\",\"name\":\"glob\",\"input\":{}}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"pat\"}}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":50}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n",
            ))).unwrap()
        });
        assert!(
            matches!(result, Ok(ModelResponse::Truncated(_))),
            "{result:?}"
        );
    }

    /// Gemini: a `MAX_TOKENS` finish reason is a truncation, not an answer.
    #[test]
    fn gemini_max_tokens_finish_is_not_usable() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let adapter = ProviderAdapter::new(
            fixture(
                &format!("http://{}", server.server_addr()),
                ProviderProtocol::Gemini,
            ),
            None,
            vec![],
            None,
        );
        let result = serve(&adapter, &server, |request| {
            request.respond(tiny_http::Response::from_string(concat!(
                r#"{"candidates":[{"content":{"parts":[{"text":"partial answer"}]},"finishReason":"MAX_TOKENS"}],"#,
                r#""usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":9}}"#,
            ))).unwrap()
        });
        assert!(
            matches!(&result, Ok(ModelResponse::Truncated(text)) if text.contains("partial answer")),
            "{result:?}"
        );
    }

    /// Codex Responses API: `response.incomplete` with `max_output_tokens`
    /// is a truncation, not a stream failure.
    #[test]
    fn codex_max_output_tokens_incomplete_is_not_usable() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut provider = fixture(
            &format!("http://{}", server.server_addr()),
            ProviderProtocol::OpenAI,
        );
        provider.auth = AuthSource::OAuth {
            preset: "codex".into(),
            context: None,
        };
        let adapter = ProviderAdapter::new(provider, None, vec![], None);
        let result = serve(&adapter, &server, |request| {
            request.respond(sse(concat!(
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial answer\"}\n\n",
                "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":5,\"output_tokens\":9}}}\n\n",
                "data: [DONE]\n\n",
            ))).unwrap()
        });
        assert!(
            matches!(&result, Ok(ModelResponse::Truncated(text)) if text.contains("partial answer")),
            "{result:?}"
        );
    }

    /// The bounded model-only path keeps its 2048 cap and fails closed: a
    /// truncated Codex reply carries no text.
    #[test]
    fn model_only_codex_truncation_fails_closed() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut provider = fixture(
            &format!("http://{}", server.server_addr()),
            ProviderProtocol::OpenAI,
        );
        provider.auth = AuthSource::OAuth {
            preset: "codex".into(),
            context: None,
        };
        let turn = ModelOnlyTurn::new(true, &provider, None).unwrap();
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        let (reply, request) = std::thread::scope(|scope| {
            let listener = scope.spawn(move || {
                let mut received = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
                let mut body = String::new();
                received.as_reader().read_to_string(&mut body).unwrap();
                let sent: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(sent["tool_choice"], json!("none"));
                received.respond(sse(concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial answer\"}\n\n",
                    "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":5,\"output_tokens\":9}}}\n\n",
                    "data: [DONE]\n\n",
                ))).unwrap();
            });
            let reply = turn.run(
                &provider,
                None,
                "system",
                "data".into(),
                &gate,
                &crate::provider_queue::ProviderQueue::open_in_memory().unwrap(),
                permit,
                |_| true,
                || Ok(()),
                || Ok(()),
            );
            (reply, listener.join())
        });
        request.unwrap();
        let reply = reply.unwrap();
        assert!(
            reply.text.is_none(),
            "a truncated model-only reply must fail closed"
        );
    }
}

#[cfg(test)]
mod request_form_tests {
    use super::*;
    use crate::provider_config::AuthSource;
    use std::io::Write;

    const TEST_WAIT: Duration = Duration::from_secs(60);

    fn provider(base: &str) -> ProviderConfig {
        ProviderStore::open_in_memory()
            .unwrap()
            .create(
                "fixture",
                ProviderKind::Local,
                "gpt-x",
                Some(base),
                AuthSource::None,
            )
            .unwrap()
    }

    /// Answer successive requests with `(status, body)` and keep the bodies.
    fn serve(replies: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
        let sink = seen.clone();
        std::thread::spawn(move || {
            for (status, reply) in replies {
                let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) else {
                    return;
                };
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                sink.lock().unwrap().push((
                    request.url().to_owned(),
                    serde_json::from_str(&body).unwrap(),
                ));
                let _ = request
                    .respond(tiny_http::Response::from_string(reply).with_status_code(status));
            }
        });
        (base, seen)
    }

    fn api_turn(provider: &ProviderConfig, io: &RequestIo<'_>) -> Result<Turn, ChatModelError> {
        responses(
            io,
            provider,
            provider.endpoint.as_deref().unwrap(),
            None,
            &[
                ModelMessage::System("Be brief.".into()),
                ModelMessage::User("hi".into()),
            ],
            &[json!({"name":"read","description":"d","input_schema":{"type":"object"}})],
            &mut |_| {},
            &Default::default(),
        )
    }

    fn io(provider: &ProviderConfig) -> RequestIo<'static> {
        RequestIo::build(None, RequestIo::provider_client_for(Some(provider)), None).unwrap()
    }

    #[test]
    fn an_api_key_responses_request_states_its_limit() {
        let (base, seen) = serve(vec![(
            200,
            "data: {\"type\":\"response.completed\",\"response\":{}}\n\n".into(),
        )]);
        let provider = provider(&base);
        api_turn(&provider, &io(&provider)).unwrap();
        let seen = seen.lock().unwrap();
        let (url, body) = &seen[0];
        assert_eq!(url, "/responses");
        assert_eq!(body["max_output_tokens"], 4096);
        assert_eq!(body["tools"][0]["strict"], false);
        assert_eq!(body["input"][0]["role"], "developer");
        assert!(body.get("instructions").is_none());
    }

    #[test]
    fn a_refused_responses_request_falls_back_and_else_keeps_its_error() {
        let chat = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
        let overflow = r#"{"error":{"message":"maximum context length exceeded"}}"#;
        let (base, seen) = serve(vec![(404, "{}".into()), (200, chat.into())]);
        let target = provider(&base);
        let state = io(&target);
        assert_eq!(api_turn(&target, &state).unwrap().text, "ok");
        assert_eq!(seen.lock().unwrap()[1].0, "/chat/completions");
        assert!(state.wire.borrow().plain);

        let (base, _) = serve(vec![(400, overflow.into()), (404, "{}".into())]);
        let target = provider(&base);
        let state = io(&target);
        let error = api_turn(&target, &state).unwrap_err();
        assert!(error.to_string().contains("HTTP 400"), "{error}");
        assert!(!state.wire.borrow().plain);
    }

    #[test]
    fn a_lost_resend_leaves_the_request_form_as_it_was() {
        // The second connection is closed without an answer.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut first = true;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let _ = stream.read(&mut [0; 65_536]);
                if first {
                    let _ = stream.write_all(
                        b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    first = false;
                }
            }
        });
        let provider = provider(&base);
        let state = io(&provider);
        let build = || {
            let plain = state.wire.borrow().plain;
            (state.client.post(&base), json!({ "plain": plain }))
        };
        assert!(send_with_fallback(&state, &[400], build).is_err());
        assert!(!state.wire.borrow().plain);
        assert!(!state.no_replay.get());
    }

    #[test]
    fn a_lost_resend_of_a_stale_item_keeps_the_replay() {
        // Refuse the first request, then close without an answer.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut first = true;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let _ = stream.read(&mut [0; 65_536]);
                if first {
                    let _ = stream.write_all(
                        b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    first = false;
                }
            }
        });
        let provider = provider(&base);
        let state = io(&provider);
        let messages = [
            ModelMessage::User("hi".into()),
            ModelMessage::Reply(Box::new(Reply {
                key: replay_key(&provider),
                items: vec![json!({"type":"reasoning","encrypted_content":"x"})],
                ..Default::default()
            })),
            ModelMessage::Assistant {
                text: "ok".into(),
                tool_calls: Vec::new(),
            },
        ];
        let turn = responses(
            &state,
            &provider,
            &base,
            None,
            &messages,
            &[],
            &mut |_| {},
            &Default::default(),
        );
        assert!(turn.is_err());
        assert!(!state.no_replay.get());
    }

    #[test]
    fn a_stream_has_an_idle_limit_and_no_total_limit() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            // One thread for each connection: a given-up stream must not
            // delay the next one.
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                std::thread::spawn(move || {
                    let _ = stream.read(&mut [0; 4096]);
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                    for _ in 0..8 {
                        std::thread::sleep(Duration::from_millis(400));
                        if stream.write_all(b"token ").is_err() {
                            break;
                        }
                    }
                });
            }
        });
        // 3.2 s in all, with no gap near the 2 s idle limit.
        let mut provider = provider(&base);
        let endless = RequestIo::build(
            None,
            stream_client(
                Some(&provider),
                Duration::from_secs(2),
                Duration::from_secs(1),
            ),
            None,
        )
        .unwrap();
        let response = endless.run(|| endless.client.get(&base).send()).unwrap();
        assert!(matches!(
            endless.text(response),
            Err(ChatModelError::Timeout)
        ));
        let read = |provider: &ProviderConfig| {
            let state = RequestIo::build(
                None,
                stream_client(
                    Some(provider),
                    Duration::from_secs(2),
                    Duration::from_secs(60),
                ),
                None,
            )
            .unwrap();
            let response = state.run(|| state.client.get(&base).send())?;
            state.text(response)
        };
        assert_eq!(read(&provider).unwrap().len(), 48);
        provider.request_timeout_secs = Some(1);
        assert!(matches!(read(&provider), Err(ChatModelError::Timeout)));
    }
}
