use super::*;

pub(super) fn names_limit(refusal: &str) -> bool {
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

pub(super) fn names_stream_options(refusal: &str) -> bool {
    refusal.to_ascii_lowercase().contains("stream_options")
}

pub(super) fn names_role_alternation(refusal: &str) -> bool {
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
pub(super) fn refused_field(refusal: &str) -> Option<String> {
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
    .or_else(|| names_stream_options(refusal).then(|| "stream_options".to_owned()))
}

pub(super) fn without_budget(body: &Value) -> Value {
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
pub(super) fn openai_messages(messages: &[ModelMessage], key: Option<&str>) -> (Vec<Value>, bool) {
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
pub(super) fn apply_provider_headers(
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

/// Merge consecutive `user` messages (plain text or multimodal content arrays)
/// for local OpenAI-compatible servers whose Jinja chat template strictly
/// requires alternating roles. When `note` is true, keep a trailing ephemeral
/// `user` note unmerged so the durable prefix stays intact.
pub(super) fn coalesce_openai_user_roles(mut messages: Vec<Value>, note: bool) -> Vec<Value> {
    let trailing_note = note
        .then(|| {
            messages
                .last()
                .is_some_and(|m| m["role"] == "user")
                .then(|| messages.pop())
                .flatten()
        })
        .flatten();
    let mut out: Vec<Value> =
        Vec::with_capacity(messages.len() + usize::from(trailing_note.is_some()));
    for message in messages {
        if message["role"] == "user"
            && (message["content"].is_string() || message["content"].is_array())
        {
            if let Some(last) = out.last_mut().filter(|prev| {
                prev["role"] == "user"
                    && (prev["content"].is_string() || prev["content"].is_array())
            }) {
                match (&mut last["content"], &message["content"]) {
                    (Value::String(prev), Value::String(next)) => {
                        if !prev.is_empty() && !next.is_empty() {
                            prev.push_str("\n\n");
                        }
                        prev.push_str(next);
                    }
                    (Value::Array(prev), Value::Array(next)) => {
                        prev.extend(next.iter().cloned());
                    }
                    (Value::Array(prev), Value::String(next)) => {
                        if !next.is_empty() {
                            prev.push(json!({"type": "text", "text": next}));
                        }
                    }
                    (Value::String(_), Value::Array(next)) => {
                        let prev_text = last["content"].as_str().unwrap_or_default().to_owned();
                        let mut parts = Vec::with_capacity(next.len() + 1);
                        if !prev_text.is_empty() {
                            parts.push(json!({"type": "text", "text": prev_text}));
                        }
                        parts.extend(next.iter().cloned());
                        last["content"] = Value::Array(parts);
                    }
                    _ => unreachable!("checked string or array"),
                }
                continue;
            }
        }
        out.push(message);
    }
    if let Some(note_msg) = trailing_note {
        out.push(note_msg);
    }
    out
}

pub(super) fn openai(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
    provider_output: &std::cell::Cell<bool>,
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
            converted = coalesce_openai_user_roles(converted, state.note);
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
    let mut acc =
        Accumulator::new_for_inline_think(&mut observe, provider.kind == ProviderKind::Local);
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
            .find_map(|name| message[*name].as_str().filter(|text| !text.is_empty()))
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
            if let Some(text) = ["reasoning_content", "reasoning"]
                .iter()
                .find_map(|key| delta[*key].as_str().filter(|text| !text.is_empty()))
            {
                provider_output.set(true);
                acc.reasoning(text);
            }
            let (thinking, text) = wire::content_parts(&delta["content"]);
            if !thinking.is_empty() {
                provider_output.set(true);
                first.mark();
                acc.reasoning(&thinking);
            }
            if delta["content"].is_string() || !text.is_empty() {
                if !text.is_empty() {
                    provider_output.set(true);
                    first.mark();
                }
                acc.content(&text);
            }
            for call in delta["tool_calls"].as_array().into_iter().flatten() {
                provider_output.set(true);
                first.mark();
                let index = call["index"]
                    .as_u64()
                    .unwrap_or_else(|| unindexed_call(&calls, call));
                let entry = calls.entry(index).or_default();
                if let Some(id) = call["id"].as_str().filter(|id| !id.is_empty()) {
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
        if let Some(text) = ["reasoning_content", "reasoning"]
            .iter()
            .find_map(|key| message[*key].as_str().filter(|text| !text.is_empty()))
        {
            provider_output.set(true);
            acc.reasoning(text);
        }
        let (thinking, text) = wire::content_parts(&message["content"]);
        if !thinking.is_empty() {
            provider_output.set(true);
            acc.reasoning(&thinking);
        }
        if !text.is_empty() {
            provider_output.set(true);
        }
        acc.content(&text);
        for (index, call) in message["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            provider_output.set(true);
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
pub(super) fn unindexed_call(calls: &BTreeMap<u64, (String, String, String)>, call: &Value) -> u64 {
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
pub(super) fn copilot_headers(messages: &[ModelMessage], note: bool) -> reqwest::header::HeaderMap {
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

pub(super) fn openai_non_text(message: &Value) -> bool {
    !message["function_call"].is_null()
        || !message["refusal"].is_null()
        || (!message["tool_calls"].is_null()
            && !message["tool_calls"].as_array().is_some_and(Vec::is_empty))
}

pub(super) const TURN_STATE: &str = "x-codex-turn-state";

/// The Responses input, and whether it holds replayed provider items.
pub(super) fn codex_input(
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

fn responses_terminal_400(status: u16, snippet: &[u8], secret: Option<&str>) -> bool {
    context_length_refusal(status, snippet).is_some()
        || matches!(
            classify_failure(Some(status), &redact_error(snippet, secret)),
            FailureKind::Quota
                | FailureKind::QuotaRejected
                | FailureKind::Policy
                | FailureKind::Auth
        )
}

/// The Responses API: Codex sign-in, and OpenAI and Azure API keys.
pub(super) fn responses(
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
        let mut response = io.run_send(|| request.json(&body).send())?;
        let no_replay = io.no_replay.get();
        let mut status = response.status().as_u16();
        let mut snippet = Vec::new();
        let mut terminal = false;
        if status == 400 {
            read_snippet(io, &mut response, &mut snippet);
            terminal = responses_terminal_400(status, &snippet, secret);
        }
        // A stale replayed item: send once without.
        let mut retried_no_replay = false;
        if status == 400 && !terminal && codex_input(provider, messages, !no_replay).1 {
            io.no_replay.set(true);
            retried_no_replay = true;
            let (request, body) = build();
            response = io
                .run_send(|| request.json(&body).send())
                .inspect_err(|_| io.no_replay.set(no_replay))?;
            status = response.status().as_u16();
            snippet.clear();
            if status == 400 {
                read_snippet(io, &mut response, &mut snippet);
                terminal = responses_terminal_400(status, &snippet, secret);
            }
        }
        // A host or model without this API: use chat completions. When that
        // is refused too, the first answer stands, so that a context overflow
        // stays recognisable.
        if status == 404 || (status == 400 && !terminal) {
            if status == 404 && snippet.is_empty() {
                read_snippet(io, &mut response, &mut snippet);
            }
            io.wire.borrow_mut().plain = true;
            let turn = openai(
                io,
                provider,
                endpoint,
                secret,
                messages,
                tools,
                sink,
                provider_output,
            );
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
        } else if !snippet.is_empty() {
            io.peeked.replace(snippet);
        }
        if retried_no_replay && !(200..300).contains(&status) {
            io.no_replay.set(no_replay);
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
    let mut acc = Accumulator::new_for_inline_think(&mut observe, false);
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
