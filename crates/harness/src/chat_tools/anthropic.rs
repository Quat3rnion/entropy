use super::*;

// ------------------------------------------------------------- Anthropic --

/// Add blocks to the request. Anthropic requires alternating roles:
/// consecutive same-role turns (several tool results, or a result then a user
/// note) merge.
pub(super) fn push_turn(out: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    // Context goes inside the last tool result, so that no text block
    // follows it, and else as a text block of the user turn.
    if role == "context" {
        let block = json!({"type": "text", "text": blocks[0]});
        if let Some(result) = out
            .last_mut()
            .and_then(|message| message["content"].as_array_mut()?.last_mut())
            .filter(|block| block["type"] == "tool_result" && block["is_error"] != true)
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
pub(super) fn note_operator(operators: &mut Vec<(usize, usize)>, out: &[Value]) {
    let at = out.len() - 1;
    let blocks = out[at]["content"].as_array().map_or(0, Vec::len);
    if operators.last().is_some_and(|last| last.0 == at) {
        operators.pop();
    }
    operators.push((at, blocks));
}

#[cfg(test)]
pub(super) fn anthropic_messages(messages: &[ModelMessage], key: Option<&str>) -> Vec<Value> {
    anthropic_history(messages, key).0
}

/// The request messages, and where each message of the operator ends. `key`
/// names the target that takes its thinking blocks back.
pub(super) fn anthropic_history(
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

pub(super) fn anthropic(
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
    let mut acc = Accumulator::new_for_inline_think(&mut observe, false);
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
                        provider_output.set(true);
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
                        let text = block["thinking"].as_str().unwrap_or("");
                        if !text.is_empty() {
                            provider_output.set(true);
                        }
                        acc.reasoning(text);
                    } else if block["type"] == "redacted_thinking" {
                        provider_output.set(true);
                    } else if let Some(text) =
                        block["text"].as_str().filter(|text| !text.is_empty())
                    {
                        provider_output.set(true);
                        first.mark();
                        acc.content(text);
                    }
                }
                Some("content_block_delta") => {
                    let delta = &event["delta"];
                    if let Some(block) = blocks.get_mut(&index) {
                        for field in ["text", "thinking", "signature"] {
                            if let Some(part) = delta[field].as_str() {
                                if !part.is_empty() {
                                    provider_output.set(true);
                                }
                                if let Some(Value::String(s)) = block.get_mut(field) {
                                    s.push_str(part);
                                } else {
                                    block[field] = json!(part);
                                }
                            }
                        }
                    }
                    match delta["type"].as_str() {
                        Some("thinking_delta") => {
                            let text = delta["thinking"].as_str().unwrap_or("");
                            if !text.is_empty() {
                                provider_output.set(true);
                            }
                            acc.reasoning(text)
                        }
                        Some("text_delta") => {
                            if let Some(text) =
                                delta["text"].as_str().filter(|text| !text.is_empty())
                            {
                                provider_output.set(true);
                                first.mark();
                                acc.content(text);
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(entry) = calls.get_mut(&index) {
                                let part = delta["partial_json"].as_str().unwrap_or("");
                                if !part.is_empty() {
                                    provider_output.set(true);
                                }
                                entry.2.push_str(part);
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
            provider_output.set(true);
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
            block["input"] = wire::object_arguments(&parse_arguments(arguments));
        }
    }
    let mut reply = anthropic_reply(replay_key(provider), blocks.into_values().collect());
    let (truncated, stop) = wire::anthropic_stop(stop_reason.as_deref());
    // Never run a call of a refused, unexplained, context-exceeded, or timed-out reply.
    if matches!(
        stop,
        StopKind::Refused | StopKind::Unknown | StopKind::ContextExceeded | StopKind::ServerTimeout
    ) {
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
pub(super) fn anthropic_reply(key: String, mut items: Vec<Value>) -> Reply {
    let filled = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    // The provider refuses unsigned thinking, empty text, and empty-name tool_use.
    items.retain(|block| match block["type"].as_str() {
        Some("thinking") => filled(&block["signature"]),
        Some("text") => filled(&block["text"]),
        Some("tool_use") => filled(&block["name"]),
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

pub(super) fn anthropic_non_text(block: &Value) -> bool {
    !matches!(
        block["type"].as_str(),
        Some("text" | "thinking" | "redacted_thinking")
    )
}

pub(super) fn anthropic_non_stop(message: &Value) -> bool {
    message["stop_reason"]
        .as_str()
        .is_some_and(|reason| !matches!(reason, "end_turn" | "stop_sequence"))
}
