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

mod adapter;
mod anthropic;
mod gemini;
mod model_only;
mod openai;
#[cfg(test)]
pub(crate) mod provider_recovery_tests;
mod schema;
#[cfg(test)]
mod tests;
mod transport;

use self::adapter::accumulate;
pub(crate) use self::adapter::{live_project_inference, Failover};
pub use self::adapter::{AdapterRecord, ContextSink, ProviderAdapter};
use self::anthropic::anthropic;
#[cfg(test)]
use self::anthropic::anthropic_messages;
use self::gemini::gemini;
pub(crate) use self::model_only::{
    validate_model_only_target, ModelOnlyFailure, ModelOnlyRequestError, ModelOnlyTargetError,
    ModelOnlyTurn,
};
use self::openai::{
    apply_provider_headers, names_limit, names_role_alternation, names_stream_options, openai,
    refused_field, responses, without_budget,
};
use self::schema::{normalized, sanitize_plain_schema, system_text};
use self::transport::{
    check_stream, context_length_refusal, effort, is_event_stream, parse_arguments,
    provider_client, read_snippet, reconnect_delay, redact_error, replay_key, request_status_error,
    stream_client, stream_failure, transient_delay, wait_for_retry, wait_provider_slot, RequestIo,
    RetryPolicy, ONE_SHOT_TOTAL, STREAM_IDLE,
};
pub(crate) use self::transport::{local_recovery_pinned, transport_error};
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
    pub(super) reply: Reply,
    pub(super) reported: ReportedUsage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct ReportedUsage {
    input: bool,
    cached: bool,
    output: bool,
}

impl ReportedUsage {
    pub(super) fn observe(&mut self, input: &Value, cached: &Value, output: &Value) {
        self.input |= input.as_u64().is_some();
        self.cached |= cached.as_u64().is_some();
        self.output |= output.as_u64().is_some();
    }
}

pub(super) struct FirstToken {
    started: Instant,
    elapsed: std::cell::Cell<Option<u64>>,
    streaming: bool,
}

impl FirstToken {
    pub(super) fn new(started: Instant, response: &reqwest::Response) -> Self {
        Self {
            started,
            elapsed: std::cell::Cell::new(None),
            streaming: is_event_stream(response),
        }
    }

    pub(super) fn mark(&self) {
        if self.streaming && self.elapsed.get().is_none() {
            self.elapsed
                .set(Some((self.started.elapsed().as_millis() as u64).max(1)));
        }
    }

    pub(super) fn observe(&self, event: &ChatEvent) {
        if matches!(event, ChatEvent::Thinking(text) | ChatEvent::Delta(text) if !text.is_empty()) {
            self.mark();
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

/// Send one stateless completion turn without prompt-cache marks.
pub(crate) fn converse_one_shot(
    provider: &ProviderConfig,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
) -> Result<Turn, ChatModelError> {
    let io = RequestIo::build(None, RequestIo::provider_client_for(Some(provider)), None)?;
    io.wire.borrow_mut().one_shot = true;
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
            ProviderProtocol::OpenAI => openai(
                io,
                provider,
                endpoint,
                secret,
                messages,
                &tools,
                sink,
                provider_output,
            ),
            ProviderProtocol::Anthropic => anthropic(
                io,
                provider,
                endpoint,
                secret,
                messages,
                &tools,
                sink,
                provider_output,
            ),
            ProviderProtocol::Gemini => gemini(
                io,
                provider,
                endpoint,
                secret,
                messages,
                &tools,
                sink,
                provider_output,
            ),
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
    let mut response = io.run_send(|| request.json(&body).send())?;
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
        io.run_send(|| request.json(body).send())
            .inspect_err(|_| restore())
    };
    let mut answer = None;
    let stream_options = names_stream_options(&text);
    let role_alternation = names_role_alternation(&text);
    {
        let mut wire = io.wire.borrow_mut();
        if stream_options {
            wire.no_stream_options = true;
        }
        if role_alternation {
            wire.merge_roles = true;
        }
        if !stream_options && !role_alternation {
            wire.plain = true;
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
            .map(|item| {
                let opaque: usize = ["encrypted_content", "signature", "data", "thoughtSignature"]
                    .into_iter()
                    .filter_map(|key| item[key].as_str())
                    .map(|opaque| opaque.len().div_ceil(4))
                    .sum();
                let reasoning_text: usize = ["thinking", "reasoning_content"]
                    .into_iter()
                    .filter_map(|key| item[key].as_str())
                    .map(crate::compaction::estimate_tokens)
                    .sum();
                let gemini_thought = (item["thought"].as_bool() == Some(true))
                    .then(|| item["text"].as_str())
                    .flatten()
                    .map_or(0, crate::compaction::estimate_tokens);
                let reasoning_details = (!item["reasoning_details"].is_null())
                    .then(|| serde_json::to_string(&item["reasoning_details"]).ok())
                    .flatten()
                    .map_or(0, |serialized| {
                        crate::compaction::estimate_tokens(&serialized)
                    });
                opaque + reasoning_text + gemini_thought + reasoning_details
            })
            .sum(),
        ModelMessage::Assistant { text, tool_calls } => {
            crate::compaction::estimate_tokens(text)
                + crate::compaction::estimate_tokens(
                    &serde_json::to_string(tool_calls).unwrap_or_default(),
                )
        }
    }
}
