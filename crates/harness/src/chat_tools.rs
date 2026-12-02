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
    AgentError, InferenceRoute, ModelAdapter, ModelMessage, ModelResponse, ToolCall,
};
use crate::chat_model::{
    join_url, read_sse, status_error, streaming_client, Accumulator, ChatEvent, ChatModelError,
};
use crate::provider_config::{ProviderConfig, ProviderKind, ProviderProtocol};
use crate::usage::UsageSample;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

/// One model turn: answer text, reasoning, and the tools it asked to call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Turn {
    pub text: String,
    pub thinking: String,
    pub tool_calls: Vec<ToolCall>,
    pub sample: UsageSample,
    pub reasoning_tokens: u64,
    pub ttft_ms: Option<u64>,
}

struct FirstToken {
    started: Instant,
    elapsed: std::cell::Cell<Option<u64>>,
    streaming: bool,
}

impl FirstToken {
    fn new(started: Instant, response: &reqwest::blocking::Response) -> Self {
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

fn is_event_stream(response: &reqwest::blocking::Response) -> bool {
    response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

/// Providers can echo rejected request bodies. Do not return an upstream
/// error body when the request included image bytes.
fn request_status_error(
    status: u16,
    body: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
) -> ChatModelError {
    if messages
        .iter()
        .any(|message| matches!(message, ModelMessage::UserImages { .. }))
    {
        ChatModelError::Http(format!(
            "HTTP {status}: provider rejected a request containing images"
        ))
    } else {
        status_error(status, body, secret)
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
    let endpoint = provider
        .endpoint
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or(ChatModelError::MissingEndpoint)?;
    let tools = normalized(tools);
    match provider.protocol {
        ProviderProtocol::OpenAI => openai(provider, endpoint, secret, messages, &tools, sink),
        ProviderProtocol::Anthropic => {
            anthropic(provider, endpoint, secret, messages, &tools, sink)
        }
        ProviderProtocol::Gemini => gemini(provider, endpoint, secret, messages, &tools, sink),
    }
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
        "max_tokens": 4096,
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
    let mut request = streaming_client()?.post(join_url(endpoint, "chat/completions"));
    if let Some(secret) = secret {
        request = request.bearer_auth(secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let raw = response.text().unwrap_or_default();
        return Err(request_status_error(status, &raw, secret, messages));
    }
    let first = FirstToken::new(started, &response);
    let mut observe = |event| {
        first.observe(&event);
        sink(event);
    };
    let mut acc = Accumulator::new(&mut observe);
    let mut sample = UsageSample::default();
    let mut reasoning_tokens = 0;
    // index -> (id, name, arguments text)
    let mut calls: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
    let mut usage = |usage: &Value, sample: &mut UsageSample| {
        if usage.is_object() {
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
        read_sse(response, |event, data| {
            let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                return;
            };
            if event == Some("error") || chunk["error"].is_object() {
                stream_error = true;
                return;
            }
            let delta = &chunk["choices"][0]["delta"];
            for key in ["reasoning_content", "reasoning"] {
                if let Some(text) = delta[key].as_str() {
                    acc.reasoning(text);
                }
            }
            if let Some(text) = delta["content"].as_str() {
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
        })?;
        if stream_error {
            return Err(ChatModelError::Http(
                "provider returned an error in the stream".into(),
            ));
        }
    } else {
        let raw = response
            .text()
            .map_err(|err| ChatModelError::Decode(err.to_string()))?;
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
        let message = &parsed["choices"][0]["message"];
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
        "max_tokens": 4096,
        "stream": true,
    });
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    let started = Instant::now();
    let mut request = streaming_client()?
        .post(join_url(endpoint, "v1/messages"))
        .header("anthropic-version", "2023-06-01");
    if let Some(secret) = secret {
        request = request.header("x-api-key", secret);
    }
    let response = request
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let raw = response.text().unwrap_or_default();
        return Err(request_status_error(status, &raw, secret, messages));
    }
    let first = FirstToken::new(started, &response);
    let mut observe = |event| {
        first.observe(&event);
        sink(event);
    };
    let mut acc = Accumulator::new(&mut observe);
    let mut sample = UsageSample::default();
    // block index -> (id, name, partial json)
    let mut calls: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
    if first.streaming {
        let mut stream_error = false;
        read_sse(response, |name, data| {
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                return;
            };
            let index = event["index"].as_u64().unwrap_or(0);
            if name == Some("error") || event["type"] == "error" {
                stream_error = true;
                return;
            }
            match event["type"].as_str() {
                Some("message_start") => {
                    let usage = &event["message"]["usage"];
                    sample.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                    sample.cache_read_tokens =
                        usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                    sample.cache_write_tokens =
                        usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                    sample.cost = usage["cost"].as_f64().filter(|v| *v >= 0.0);
                }
                Some("content_block_start") => {
                    let block = &event["content_block"];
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
                    } else if block["type"] == "text" {
                        acc.content(block["text"].as_str().unwrap_or(""));
                    }
                }
                Some("content_block_delta") => {
                    let delta = &event["delta"];
                    match delta["type"].as_str() {
                        Some("thinking_delta") => {
                            acc.reasoning(delta["thinking"].as_str().unwrap_or(""))
                        }
                        Some("text_delta") => acc.content(delta["text"].as_str().unwrap_or("")),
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
                    if let Some(output) = event["usage"]["output_tokens"].as_u64() {
                        sample.output_tokens = output;
                    }
                    if let Some(cost) = event["usage"]["cost"].as_f64().filter(|v| *v >= 0.0) {
                        sample.cost = Some(cost);
                    }
                }
                _ => {}
            }
        })?;
        if stream_error {
            return Err(ChatModelError::Http(
                "provider returned an error in the stream".into(),
            ));
        }
    } else {
        let raw = response
            .text()
            .map_err(|err| ChatModelError::Decode(err.to_string()))?;
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
        for (index, block) in parsed["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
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
        sample.input_tokens = parsed["usage"]["input_tokens"].as_u64().unwrap_or(0);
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
    })
}

// ---------------------------------------------------------------- Gemini --

fn gemini(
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
        "generationConfig": {"maxOutputTokens": 4096},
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
    let response = streaming_client()?
        .post(format!("{endpoint}/v1beta/models/{model}:generateContent"))
        .header("x-goog-api-key", secret.unwrap_or(""))
        .json(&body)
        .send()
        .map_err(|err| ChatModelError::Http(err.to_string()))?;
    let status = response.status().as_u16();
    let raw = response
        .text()
        .map_err(|err| ChatModelError::Decode(err.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(request_status_error(status, &raw, secret, messages));
    }
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|err| ChatModelError::Decode(err.to_string()))?;
    let mut acc = Accumulator::new(sink);
    let mut tool_calls = Vec::new();
    for part in parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
    {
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
    /// Context occupancy at the latest request (not a sum across turns).
    pub context_tokens: u64,
    pub context_estimated: bool,
    /// Times the loop compacted the history during this run.
    pub compactions: u64,
    /// Messages sent with the previous request; a shorter history means the
    /// loop compacted it.
    last_len: usize,
}

/// Where the adapter stores each context measurement.
pub struct ContextSink {
    pub ledger: Arc<crate::usage::UsageLedger>,
    pub scope: String,
    pub scope_id: String,
}

/// A real provider behind the agent loop's `ModelAdapter` trait.
pub struct ProviderAdapter {
    provider: ProviderConfig,
    secret: Option<String>,
    tools: Vec<Value>,
    events: Option<Mutex<mpsc::Sender<ChatEvent>>>,
    record: Arc<Mutex<AdapterRecord>>,
    context_sink: Option<ContextSink>,
}

impl ProviderAdapter {
    pub fn new(
        provider: ProviderConfig,
        secret: Option<String>,
        tools: Vec<Value>,
        events: Option<mpsc::Sender<ChatEvent>>,
    ) -> Self {
        Self {
            provider,
            secret,
            tools,
            events: events.map(Mutex::new),
            record: Arc::new(Mutex::new(AdapterRecord::default())),
            context_sink: None,
        }
    }

    /// Persist each context measurement as the latest snapshot of a scope.
    pub fn with_context_sink(mut self, sink: ContextSink) -> Self {
        self.context_sink = Some(sink);
        self
    }

    /// Context window of the configured model, when known.
    pub fn window(&self) -> Option<u64> {
        self.provider.context_window(&self.provider.model)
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
        Self::route_for(&self.provider)
    }

    fn accepts_images(&self) -> bool {
        self.provider.accepts_images(&self.provider.model)
    }

    fn usage_provider(&self) -> Option<&ProviderConfig> {
        Some(&self.provider)
    }

    fn usage_measurements(&self) -> Option<crate::agent::InferenceMeasurements> {
        let record = self.record.lock().ok()?;
        Some(crate::agent::InferenceMeasurements {
            requests: record.requests,
            errors: record.errors,
            reasoning_tokens: record.reasoning_tokens,
            ttft_ms: record.ttft_ms,
        })
    }

    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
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
            if let Some(sender) = &events {
                let _ = sender.send(event);
            }
        };
        let started = Instant::now();
        let turn = match converse(
            &self.provider,
            self.secret.as_deref(),
            messages,
            &self.tools,
            &mut sink,
        ) {
            Ok(turn) => turn,
            Err(err) => {
                if let Ok(mut record) = self.record.lock() {
                    record.requests += 1;
                    record.errors += 1;
                    record.sample.latency_ms += (started.elapsed().as_millis() as u64).max(1);
                }
                return Err(AgentError::Tool(err.to_string()));
            }
        };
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
                    + if self.provider.protocol == ProviderProtocol::Anthropic {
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
            window: self.window(),
            estimated,
            compactions,
        });
        if let Some(target) = &self.context_sink {
            let _ = target
                .ledger
                .record_context(&crate::usage::ContextSnapshot {
                    scope: target.scope.clone(),
                    scope_id: target.scope_id.clone(),
                    model: self.provider.model.clone(),
                    tokens: context_tokens,
                    window: self.window(),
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
            let first_request = record.requests == 0;
            if first_request {
                record.ttft_ms = turn.ttft_ms;
            }
            record.requests += 1;
            record.reasoning_tokens += turn.reasoning_tokens;
            record.sample.cost = if record.turns == 0 {
                turn.sample.cost
            } else {
                record.sample.cost.zip(turn.sample.cost).map(|(a, b)| a + b)
            };
            record.sample.input_tokens += if self.provider.protocol == ProviderProtocol::Anthropic {
                turn.sample.input_tokens
            } else {
                turn.sample
                    .input_tokens
                    .saturating_sub(turn.sample.cache_read_tokens)
                    .saturating_sub(turn.sample.cache_write_tokens)
            };
            record.sample.output_tokens += turn.sample.output_tokens;
            record.sample.cache_read_tokens += turn.sample.cache_read_tokens;
            record.sample.cache_write_tokens += turn.sample.cache_write_tokens;
            record.sample.latency_ms += turn.sample.latency_ms;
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
}
