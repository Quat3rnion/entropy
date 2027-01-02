use super::*;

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

#[cfg(test)]
mod think_splitter_and_completion_tests {
    use super::*;
    use crate::provider_config::{AuthSource, ProviderProtocol};

    const TEST_WAIT: Duration = Duration::from_secs(60);

    fn serve_once(body: String, event_stream: bool) -> String {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        std::thread::spawn(move || {
            if let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) {
                let mut sink = String::new();
                let _ = req.as_reader().read_to_string(&mut sink);
                let mut resp = tiny_http::Response::from_string(body);
                if event_stream {
                    resp = resp.with_header(
                        tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                    );
                }
                let _ = req.respond(resp);
            }
        });
        endpoint
    }

    fn make_provider(
        kind: ProviderKind,
        protocol: ProviderProtocol,
        endpoint: &str,
    ) -> ProviderConfig {
        ProviderStore::open_in_memory()
            .unwrap()
            .create_with_protocol(
                "fixture",
                kind,
                "model",
                Some(endpoint),
                AuthSource::None,
                protocol,
            )
            .unwrap()
    }

    #[test]
    fn think_splitter_does_not_corrupt_hosted_answers_mentioning_think_tags() {
        let answer = "Use </think> to close";

        // Hosted OpenAI chat completions (non-streaming and streaming).
        let ep = serve_once(
            json!({"choices":[{"message":{"content": answer},"finish_reason":"stop"}]}).to_string(),
            false,
        );
        let p = make_provider(ProviderKind::Hosted, ProviderProtocol::OpenAI, &ep);
        let completion = crate::chat_model::complete(
            &p,
            None,
            "sys",
            &[crate::chat_model::ChatMessage::user("hi")],
        )
        .unwrap();
        assert_eq!(completion.text, answer, "hosted complete_openai");
        assert_eq!(completion.thinking, "");

        let ep = serve_once(
            format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{answer}\"}}}}]}}\n\ndata: [DONE]\n\n"
            ),
            true,
        );
        let p = make_provider(ProviderKind::Hosted, ProviderProtocol::OpenAI, &ep);
        let turn = converse(
            &p,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(turn.text, answer, "hosted openai sse");
        assert_eq!(turn.thinking, "");

        // Hosted Anthropic Messages API.
        let ep = serve_once(
            format!(
                concat!(
                    "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"usage\":{{\"input_tokens\":5,\"output_tokens\":0}}}}}}\n\n",
                    "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"{answer}\"}}}}\n\n",
                    "event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":4}}}}\n\n",
                    "event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
                ),
                answer = answer
            ),
            true,
        );
        let p = make_provider(ProviderKind::Hosted, ProviderProtocol::Anthropic, &ep);
        let turn = converse(
            &p,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(turn.text, answer, "hosted anthropic");
        assert_eq!(turn.thinking, "");

        // Hosted Gemini generateContent API.
        let ep = serve_once(
            json!({
                "candidates":[{"content":{"parts":[{"text": answer}]},"finishReason":"STOP"}],
                "usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":4}
            })
            .to_string(),
            false,
        );
        let p = make_provider(ProviderKind::Hosted, ProviderProtocol::Gemini, &ep);
        let turn = converse(
            &p,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(turn.text, answer, "hosted gemini");
        assert_eq!(turn.thinking, "");

        // Local OpenAI-compat with native reasoning_content must not trigger prefilled </think>.
        let ep = serve_once(
            json!({"choices":[{"message":{"reasoning_content":"native thought","content": answer},"finish_reason":"stop"}]}).to_string(),
            false,
        );
        let p = make_provider(ProviderKind::Local, ProviderProtocol::OpenAI, &ep);
        let turn = converse(
            &p,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(turn.text, answer, "local with native reasoning_content");
        assert_eq!(turn.thinking, "native thought");

        // Local OpenAI-compat with explicit <think></think> must not trigger prefilled </think> fallback.
        let ep = serve_once(
            json!({"choices":[{"message":{"content": "<think></think>Use </think> to close"},"finish_reason":"stop"}]}).to_string(),
            false,
        );
        let p = make_provider(ProviderKind::Local, ProviderProtocol::OpenAI, &ep);
        let turn = converse(
            &p,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            turn.text, answer,
            "local with explicit empty <think></think>"
        );
        assert_eq!(turn.thinking, "");
    }

    #[test]
    fn complete_gemini_chat_skips_thought_parts_and_joins_multi_part_text() {
        let ep = serve_once(
            json!({
                "candidates":[{"content":{"parts":[
                    {"text":"secret chain of thought","thought":true},
                    {"text":"Hello, "},
                    {"text":"world!"}
                ]}}],
                "usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":5}
            })
            .to_string(),
            false,
        );
        let p = make_provider(ProviderKind::Hosted, ProviderProtocol::Gemini, &ep);
        let completion = crate::chat_model::complete(
            &p,
            Some("fixture-key"),
            "sys",
            &[crate::chat_model::ChatMessage::user("hi")],
        )
        .unwrap();
        assert_eq!(completion.text, "Hello, world!");
        assert_eq!(completion.thinking, "");
    }

    #[test]
    fn complete_anthropic_joins_multi_block_text() {
        let ep = serve_once(
            json!({
                "content":[
                    {"type":"thinking","thinking":"internal"},
                    {"type":"text","text":"Part one. "},
                    {"type":"text","text":"Part two."}
                ],
                "usage":{"input_tokens":8,"output_tokens":6}
            })
            .to_string(),
            false,
        );
        let p = make_provider(ProviderKind::Hosted, ProviderProtocol::Anthropic, &ep);
        let completion = crate::chat_model::complete(
            &p,
            Some("fixture-key"),
            "sys",
            &[crate::chat_model::ChatMessage::user("hi")],
        )
        .unwrap();
        assert_eq!(completion.text, "Part one. Part two.");
        assert_eq!(completion.thinking, "");
    }
}
