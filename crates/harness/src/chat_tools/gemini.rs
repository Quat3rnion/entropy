use super::*;

/// The model parts to send back, when one of them is signed.
pub(super) fn gemini_reply(key: String, parsed: &Value) -> Reply {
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

// ---------------------------------------------------------------- Gemini --

/// Gemini requires alternating `user` and `model` turns; merge adjacent
/// same-role contents (e.g. tool results followed by injected context or notes)
/// by extending the previous entry's `parts`.
pub(super) fn push_gemini_turn(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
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

pub(super) fn gemini(
    io: &RequestIo<'_>,
    provider: &ProviderConfig,
    endpoint: &str,
    secret: Option<&str>,
    messages: &[ModelMessage],
    tools: &[Value],
    sink: &mut dyn FnMut(ChatEvent),
    provider_output: &std::cell::Cell<bool>,
) -> Result<Turn, ChatModelError> {
    if provider.model.trim().is_empty() {
        return Err(ChatModelError::MissingModel);
    }
    let model = &provider.model;
    let key = replay_key(provider);
    let level = effort(io, provider);
    let build = || {
        let state = io.wire.borrow().clone();
        // Gemini answers function calls by name, not id: map ids from the calls
        // that precede each result.
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        let mut contents: Vec<Value> = Vec::new();
        // Parts and call ids that go back as the provider sent them: a signature
        // belongs to its exact part.
        let mut replay: Option<&Reply> = None;
        let mut provider_ids: HashSet<&str> = HashSet::new();
        for message in messages {
            match message {
                ModelMessage::System(_) => {}
                ModelMessage::Reply(reply) => {
                    replay = (!io.no_replay.get())
                        .then_some(reply.as_ref())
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
    let mut acc = Accumulator::new_for_inline_think(sink, false);
    let mut tool_calls = Vec::new();
    for part in parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        provider_output.set(true);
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
