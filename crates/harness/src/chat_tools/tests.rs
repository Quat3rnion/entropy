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

#[cfg(test)]
mod task6_provider_replay_and_wire_tests {
    use super::*;
    use crate::agent::{ModelMessage, ModelResponse, Reply, ToolCall};
    use crate::provider_config::{AuthSource, ProviderProtocol};

    const TEST_WAIT: Duration = Duration::from_secs(60);

    fn serve_seq(replies: Vec<(u16, bool, String)>) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = seen.clone();
        std::thread::spawn(move || {
            for (status, sse, body) in replies {
                let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) else {
                    break;
                };
                let url = req.url().to_owned();
                let mut raw = String::new();
                let _ = req.as_reader().read_to_string(&mut raw);
                let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                captured.lock().unwrap().push((url, parsed));
                let mut resp = tiny_http::Response::from_string(body)
                    .with_status_code(tiny_http::StatusCode(status));
                if sse {
                    resp = resp.with_header(
                        tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                    );
                }
                let _ = req.respond(resp);
            }
        });
        (base, seen)
    }

    fn make_provider(
        store: &ProviderStore,
        name: &str,
        kind: ProviderKind,
        protocol: ProviderProtocol,
        model: &str,
        endpoint: &str,
    ) -> ProviderConfig {
        store
            .create_with_protocol(
                name,
                kind,
                model,
                Some(endpoint),
                AuthSource::None,
                protocol,
            )
            .unwrap()
    }

    #[test]
    fn gemini_no_replay_fallback_rebuilds_contents_without_reply_items() {
        let (base, seen) = serve_seq(vec![
            (
                400,
                false,
                json!({"error":{"message":"invalid thought signature"}}).to_string(),
            ),
            (
                200,
                false,
                json!({
                    "candidates":[{"content":{"parts":[{"text":"recovered"}]},"finishReason":"STOP"}],
                    "usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":3}
                })
                .to_string(),
            ),
        ]);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "gem",
            ProviderKind::Hosted,
            ProviderProtocol::Gemini,
            "gemini-2.5-pro",
            &base,
        );
        let key = replay_key(&provider);
        let messages = vec![
            ModelMessage::User("hi".into()),
            ModelMessage::Reply(Box::new(Reply {
                key,
                items: vec![
                    json!({"text":"secret","thought":true,"thoughtSignature":"sig-123"}),
                    json!({"functionCall":{"id":"fc-1","name":"read","args":{"path":"a.txt"}}}),
                ],
                ..Default::default()
            })),
            ModelMessage::Assistant {
                text: "checking".into(),
                tool_calls: vec![ToolCall {
                    id: "fc-1".into(),
                    name: "read".into(),
                    arguments: json!({"path":"a.txt"}),
                }],
            },
            ModelMessage::ToolResult {
                id: "fc-1".into(),
                output: "contents".into(),
            },
        ];
        let io =
            RequestIo::build(None, RequestIo::provider_client_for(Some(&provider)), None).unwrap();
        let turn = gemini::gemini(
            &io,
            &provider,
            &base,
            None,
            &messages,
            &[],
            &mut |_| {},
            &Default::default(),
        )
        .unwrap();
        assert_eq!(turn.text, "recovered");
        assert!(io.no_replay.get());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[0].1["contents"]
            .to_string()
            .contains("thoughtSignature"));
        assert!(
            !seen[1].1["contents"]
                .to_string()
                .contains("thoughtSignature"),
            "fallback must rebuild contents without reply items: {}",
            seen[1].1["contents"]
        );
        assert!(
            seen[1].1["contents"][2]["parts"][0]["functionResponse"]
                .get("id")
                .is_none(),
            "stripped replay must omit provider functionResponse.id: {}",
            seen[1].1["contents"][2]
        );
    }

    #[test]
    fn openrouter_anthropic_enables_keeps_meter() {
        let store = ProviderStore::open_in_memory().unwrap();
        let openrouter_claude = make_provider(
            &store,
            "or-claude",
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            "anthropic/claude-sonnet-4",
            "https://openrouter.ai/api/v1",
        );
        let openrouter_claude_tilde = make_provider(
            &store,
            "or-claude-tilde",
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            "~anthropic/claude-sonnet-4",
            "https://openrouter.ai/api/v1",
        );
        let openrouter_openai = make_provider(
            &store,
            "or-openai",
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            "openai/gpt-5",
            "https://openrouter.ai/api/v1",
        );
        assert!(ProviderAdapter::new(openrouter_claude, None, vec![], None).keeps_meter());
        assert!(ProviderAdapter::new(openrouter_claude_tilde, None, vec![], None).keeps_meter());
        assert!(!ProviderAdapter::new(openrouter_openai, None, vec![], None).keeps_meter());
    }

    #[test]
    fn anthropic_does_not_embed_context_in_is_error_tool_result() {
        let messages = vec![
            ModelMessage::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call-err".into(),
                    name: "read".into(),
                    arguments: json!({"path":"missing"}),
                }],
            },
            ModelMessage::ToolResult {
                id: "call-err".into(),
                output: "error: file not found".into(),
            },
            ModelMessage::Context {
                text: "runtime hint".into(),
                durable: false,
            },
        ];
        let out = anthropic_messages(&messages, None);
        let user_blocks = out[1]["content"].as_array().unwrap();
        assert_eq!(
            user_blocks.len(),
            2,
            "context must be a sibling block after is_error tool_result: {user_blocks:#?}"
        );
        assert_eq!(user_blocks[0]["type"], "tool_result");
        assert_eq!(user_blocks[0]["is_error"], true);
        assert_eq!(user_blocks[0]["content"], "error: file not found");
        assert_eq!(user_blocks[1]["type"], "text");
        assert_eq!(user_blocks[1]["text"], "runtime hint");

        let reply = anthropic::anthropic_reply(
            "k".into(),
            vec![
                json!({"type":"thinking","thinking":"t","signature":"sig"}),
                json!({"type":"tool_use","id":"empty","name":"","input":{}}),
                json!({"type":"tool_use","id":"ok","name":"read","input":{}}),
            ],
        );
        assert_eq!(reply.items.len(), 2, "{:#?}", reply.items);
        assert_eq!(reply.items[1]["id"], "ok");

        let (base, _) = serve_seq(vec![(
            200,
            false,
            json!({
                "content": [
                    {"type":"thinking","thinking":"t","signature":"sig"},
                    {"type":"tool_use","id":"t1","name":"read","input":"not-an-object"}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 3}
            })
            .to_string(),
        )]);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "ant",
            ProviderKind::Hosted,
            ProviderProtocol::Anthropic,
            "claude-sonnet-4",
            &base,
        );
        let turn = converse(
            &provider,
            None,
            &[ModelMessage::User("go".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert!(
            turn.reply.items[1]["input"].is_object(),
            "replayed tool_use.input must be wrapped as object: {}",
            turn.reply.items[1]
        );
        assert_eq!(
            turn.reply.items[1]["input"],
            json!({"_raw": "\"not-an-object\""})
        );
    }

    #[test]
    fn openai_does_not_duplicate_reasoning_and_preserves_nonempty_tool_id() {
        let sse_body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think\",\"reasoning\":\"think\",\"tool_calls\":[{\"index\":0,\"id\":\"call-42\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"p\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"\",\"function\":{\"arguments\":\"\\\"a\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let (base, _) = serve_seq(vec![
            (200, true, sse_body.to_string()),
            (
                200,
                false,
                json!({
                    "choices":[{"message":{"reasoning_content":"think","reasoning":"think","content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":3,"completion_tokens":2}
                })
                .to_string(),
            ),
            (
                200,
                false,
                json!({
                    "choices":[{"message":{"reasoning_content":"think","reasoning":"think","content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":3,"completion_tokens":2}
                })
                .to_string(),
            ),
        ]);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "oai",
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            "gpt-test",
            &base,
        );
        let streamed = converse(
            &provider,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(streamed.thinking, "think");
        assert_eq!(streamed.tool_calls[0].id, "call-42");
        assert_eq!(streamed.tool_calls[0].arguments, json!({"p": "a"}));

        let non_stream = converse(
            &provider,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(non_stream.thinking, "think");

        let complete = crate::chat_model::complete(
            &provider,
            None,
            "sys",
            &[crate::chat_model::ChatMessage::user("hi")],
        )
        .unwrap();
        assert_eq!(complete.thinking, "think");
    }

    #[test]
    fn coalesce_openai_user_roles_merges_user_images_and_preserves_durable_prefix() {
        let messages = vec![
            json!({"role":"user","content":[{"type":"text","text":"look"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]}),
            json!({"role":"user","content":"follow up"}),
            json!({"role":"user","content":"ephemeral meter"}),
        ];
        let coalesced = openai::coalesce_openai_user_roles(messages, true);
        assert_eq!(coalesced.len(), 2, "{coalesced:#?}");
        assert_eq!(coalesced[0]["content"].as_array().unwrap().len(), 3);
        assert_eq!(
            coalesced[0]["content"][2],
            json!({"type":"text","text":"follow up"})
        );
        assert_eq!(coalesced[1]["content"], "ephemeral meter");

        let str_then_img = vec![
            json!({"role":"user","content":"intro"}),
            json!({"role":"user","content":[{"type":"text","text":"img"},{"type":"image_url","image_url":{"url":"data:image/png;base64,BB=="}}]}),
        ];
        let coalesced = openai::coalesce_openai_user_roles(str_then_img, false);
        assert_eq!(coalesced.len(), 1, "{coalesced:#?}");
        assert_eq!(coalesced[0]["content"].as_array().unwrap().len(), 3);
        assert_eq!(
            coalesced[0]["content"][0],
            json!({"type":"text","text":"intro"})
        );

        let mut empty = Vec::new();
        wire::mark_chat(&mut empty, true);
        assert!(empty.is_empty());
    }

    #[test]
    fn send_with_fallback_role_alternation_does_not_force_wire_plain() {
        let (base, seen) = serve_seq(vec![
            (
                400,
                false,
                json!({"error":{"message":"roles must alternate"}}).to_string(),
            ),
            (
                200,
                false,
                json!({
                    "choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":4,"completion_tokens":2}
                })
                .to_string(),
            ),
            (
                200,
                false,
                json!({
                    "choices":[{"message":{"content":"ok2"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":4,"completion_tokens":2}
                })
                .to_string(),
            ),
        ]);
        let store = Arc::new(ProviderStore::open_in_memory().unwrap());
        let mut provider = make_provider(
            &store,
            "local-strict",
            ProviderKind::Local,
            ProviderProtocol::OpenAI,
            "local-m",
            &base,
        );
        provider.context_windows.insert("local-m".into(), 200_000);
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let queue = Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        let adapter = ProviderAdapter::new(provider.clone(), None, vec![], None).with_failover(
            permit,
            Failover {
                providers: store.clone(),
                gate,
                queue,
                local_only: false,
            },
            vec![],
        );
        let history = vec![
            ModelMessage::User("first".into()),
            ModelMessage::User("second".into()),
        ];
        assert!(matches!(adapter.infer(&history), Ok(ModelResponse::Text(t)) if t == "ok"));
        let flags = store.wire_flags(&provider);
        assert!(
            flags.merge_roles,
            "expected merge_roles persisted: {flags:?}"
        );
        assert!(
            !flags.plain,
            "role_alternation must not set plain: {flags:?}"
        );
        assert!(!flags.no_stream_options, "{flags:?}");
        assert!(adapter.keeps_meter());

        assert!(matches!(adapter.infer(&history), Ok(ModelResponse::Text(t)) if t == "ok2"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[2].1["messages"].as_array().unwrap().len(), 1);
        assert_eq!(seen[2].1["max_tokens"], 50_000);
    }

    #[test]
    fn converse_one_shot_sets_one_shot_and_omits_cache_marks() {
        let (base, seen) = serve_seq(vec![(
            200,
            false,
            json!({
                "content":[{"type":"text","text":"done"}],
                "stop_reason":"end_turn",
                "usage":{"input_tokens":4,"output_tokens":2}
            })
            .to_string(),
        )]);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "ant",
            ProviderKind::Hosted,
            ProviderProtocol::Anthropic,
            "claude-sonnet-4",
            &base,
        );
        let turn = converse_one_shot(
            &provider,
            None,
            &[
                ModelMessage::System("sys".into()),
                ModelMessage::User("hi".into()),
            ],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(turn.text, "done");
        let seen = seen.lock().unwrap();
        assert!(
            !seen[0].1.to_string().contains("cache_control"),
            "{}",
            seen[0].1
        );
    }

    #[test]
    fn replay_refused_is_scoped_per_replay_key_across_failover() {
        let (primary_base, primary_seen) = serve_seq(vec![
            (
                400,
                false,
                json!({"error":{"message":"stale reasoning item"}}).to_string(),
            ),
            (
                503,
                false,
                json!({"error":{"message":"overloaded"}}).to_string(),
            ),
        ]);
        let (fallback_base, fallback_seen) = serve_seq(vec![(
            200,
            false,
            json!({
                "content":[{"type":"text","text":"from fallback"}],
                "stop_reason":"end_turn",
                "usage":{"input_tokens":4,"output_tokens":2}
            })
            .to_string(),
        )]);
        let store = Arc::new(ProviderStore::open_in_memory().unwrap());
        let primary = make_provider(
            &store,
            "primary",
            ProviderKind::Hosted,
            ProviderProtocol::Anthropic,
            "claude-a",
            &primary_base,
        );
        let fallback = make_provider(
            &store,
            "fallback",
            ProviderKind::Hosted,
            ProviderProtocol::Anthropic,
            "claude-b",
            &fallback_base,
        );
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let queue = Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&primary.id).unwrap();
        let adapter = ProviderAdapter::new(primary.clone(), None, vec![], None).with_failover(
            permit,
            Failover {
                providers: store,
                gate,
                queue,
                local_only: false,
            },
            vec![ModelTarget {
                provider_id: fallback.id.clone(),
                model: "claude-b".into(),
            }],
        );
        let mut wire = adapter.wire.lock().unwrap();
        wire.0 = replay_key(&primary);
        wire.1.replay_refused = true;
        drop(wire);

        assert!(!adapter.wire_for(&fallback).replay_refused);

        let fallback_key = replay_key(&fallback);
        let history = vec![
            ModelMessage::User("hi".into()),
            ModelMessage::Reply(Box::new(Reply {
                key: fallback_key,
                items: vec![
                    json!({"type":"thinking","thinking":"fb","signature":"sig-fb"}),
                    json!({"type":"text","text":"prev"}),
                ],
                ..Default::default()
            })),
            ModelMessage::Assistant {
                text: "prev".into(),
                tool_calls: vec![],
            },
            ModelMessage::User("next".into()),
        ];
        // Directly verify primary holds replay_refused independently from fallback.
        let mut wire = adapter.wire.lock().unwrap();
        wire.0 = replay_key(&primary);
        wire.1.replay_refused = true;
        drop(wire);
        assert!(adapter.wire_for(&primary).replay_refused);
        assert!(!adapter.wire_for(&fallback).replay_refused);

        // Verify fallback actually receives its own replay items after switching.
        let primary_key = replay_key(&primary);
        drop(primary_seen);
        let adapter_fb = ProviderAdapter::new(fallback.clone(), None, vec![], None);
        {
            let mut wire = adapter_fb.wire.lock().unwrap();
            wire.0 = primary_key;
            wire.1.replay_refused = true;
        }
        assert!(matches!(
            adapter_fb.infer(&history),
            Ok(ModelResponse::Text(ref t)) if t == "from fallback"
        ));
        let fb_seen = fallback_seen.lock().unwrap();
        assert!(
            fb_seen[0].1["messages"].to_string().contains("sig-fb"),
            "fallback must not inherit primary replay_refused: {}",
            fb_seen[0].1
        );
    }

    #[test]
    fn adapter_cancelled_arm_updates_usage_errors_and_record() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
        let session = sessions.create("test", "project", "cancel-err").unwrap();
        let token = crate::subagents::Cancellation::new(&sessions, &session.id);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "local-c",
            ProviderKind::Local,
            ProviderProtocol::OpenAI,
            "m",
            &endpoint,
        );
        let adapter = ProviderAdapter::new(provider, None, vec![], None).with_cancellation(token);
        let record = adapter.record();
        let res = std::thread::scope(|scope| {
            scope.spawn(|| {
                if let Ok(Some(mut req)) = server.recv_timeout(TEST_WAIT) {
                    let mut sink = String::new();
                    let _ = req.as_reader().read_to_string(&mut sink);
                    sessions.stop(&session.id, None).unwrap();
                    let _ = req.respond(
                        tiny_http::Response::from_string(r#"{"error":{"message":"boom"}}"#)
                            .with_status_code(tiny_http::StatusCode(500)),
                    );
                }
            });
            adapter.infer(&[ModelMessage::User("hello world".into())])
        });
        assert!(res.is_err());
        let usage = adapter.model_usage().unwrap();
        assert_eq!(usage[0].metrics.requests, 1);
        assert_eq!(usage[0].metrics.errors, 1);
        let rec = record.lock().unwrap();
        assert_eq!(rec.requests, 1);
        assert_eq!(rec.errors, 1);
        assert!(rec.sample.input_tokens > 0);
    }

    #[test]
    fn adapter_retries_transient_error_without_validate_send() {
        let (base, seen) = serve_seq(vec![
            (
                503,
                false,
                json!({"error":{"message":"temporarily unavailable"}}).to_string(),
            ),
            (
                200,
                false,
                json!({
                    "choices":[{"message":{"content":"retried ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":3,"completion_tokens":2}
                })
                .to_string(),
            ),
        ]);
        let store = ProviderStore::open_in_memory().unwrap();
        let mut provider = make_provider(
            &store,
            "retry-no-val",
            ProviderKind::Local,
            ProviderProtocol::OpenAI,
            "m",
            &base,
        );
        provider.max_retries = Some(1);
        provider.retry_base_delay_ms = Some(5);
        let adapter = ProviderAdapter::new(provider, None, vec![], None);
        assert!(matches!(
            adapter.infer(&[ModelMessage::User("hi".into())]),
            Ok(ModelResponse::Text(ref t)) if t == "retried ok"
        ));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn non_codex_responses_skips_fallback_on_terminal_400() {
        let (base, seen) = serve_seq(vec![
            (
                400,
                false,
                json!({"error":{"message":"maximum context length exceeded"}}).to_string(),
            ),
            (
                200,
                false,
                json!({"choices":[{"message":{"content":"should not run"}}]}).to_string(),
            ),
        ]);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "openai-api",
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            "gpt-test",
            &base,
        );
        let io =
            RequestIo::build(None, RequestIo::provider_client_for(Some(&provider)), None).unwrap();
        let messages = [
            ModelMessage::User("hi".into()),
            ModelMessage::Reply(Box::new(Reply {
                key: replay_key(&provider),
                items: vec![json!({"type":"reasoning","encrypted_content":"enc"})],
                ..Default::default()
            })),
            ModelMessage::Assistant {
                text: "ok".into(),
                tool_calls: vec![],
            },
        ];
        let err = openai::responses(
            &io,
            &provider,
            &base,
            None,
            &messages,
            &[],
            &mut |_| {},
            &Default::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("context_length_exceeded"), "{err}");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "terminal 400 must not retry without replay or fall back to chat/completions"
        );
    }

    #[test]
    fn send_with_fallback_stream_options_does_not_force_wire_plain() {
        let (base, seen) = serve_seq(vec![
            (
                400,
                false,
                json!({"error":{"message":"unknown parameter stream_options"}}).to_string(),
            ),
            (
                200,
                false,
                json!({
                    "choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":4,"completion_tokens":2}
                })
                .to_string(),
            ),
            (
                200,
                false,
                json!({
                    "choices":[{"message":{"content":"ok2"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":4,"completion_tokens":2}
                })
                .to_string(),
            ),
        ]);
        let store = Arc::new(ProviderStore::open_in_memory().unwrap());
        let mut provider = make_provider(
            &store,
            "local-so",
            ProviderKind::Local,
            ProviderProtocol::OpenAI,
            "local-m",
            &base,
        );
        provider.context_windows.insert("local-m".into(), 200_000);
        let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
        let queue = Arc::new(crate::provider_queue::ProviderQueue::open_in_memory().unwrap());
        let permit = gate.try_acquire_owned(&provider.id).unwrap();
        let adapter = ProviderAdapter::new(provider.clone(), None, vec![], None).with_failover(
            permit,
            Failover {
                providers: store.clone(),
                gate,
                queue,
                local_only: false,
            },
            vec![],
        );
        assert!(matches!(
            adapter.infer(&[ModelMessage::User("hi".into())]),
            Ok(ModelResponse::Text(ref t)) if t == "ok"
        ));
        let flags = store.wire_flags(&provider);
        assert!(flags.no_stream_options, "{flags:?}");
        assert!(!flags.plain, "stream_options must not set plain: {flags:?}");
        assert!(!flags.merge_roles, "{flags:?}");

        assert!(matches!(
            adapter.infer(&[ModelMessage::User("hi again".into())]),
            Ok(ModelResponse::Text(ref t)) if t == "ok2"
        ));
        let seen = seen.lock().unwrap();
        assert!(seen[2].1.get("stream_options").is_none(), "{}", seen[2].1);
        assert_eq!(seen[2].1["max_tokens"], 50_000);
    }

    #[test]
    fn anthropic_streaming_deltas_accumulate_text_thinking_and_signature() {
        let sse_body = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"ab\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"cd\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"s1\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"s2\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"he\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"llo\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let (base, _) = serve_seq(vec![(200, true, sse_body.to_string())]);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "ant-s",
            ProviderKind::Hosted,
            ProviderProtocol::Anthropic,
            "claude-sonnet-4",
            &base,
        );
        let turn = converse(
            &provider,
            None,
            &[ModelMessage::User("hi".into())],
            &[],
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(turn.thinking, "abcd");
        assert_eq!(turn.text, "hello");
        assert_eq!(turn.reply.items[0]["thinking"], "abcd");
        assert_eq!(turn.reply.items[0]["signature"], "s1s2");
        assert_eq!(turn.reply.items[1]["text"], "hello");
    }

    #[test]
    fn run_send_does_not_dispatch_when_already_cancelled() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        let sessions = crate::sessions::SessionRegistry::open_in_memory().unwrap();
        let session = sessions.create("test", "project", "pre-cancel").unwrap();
        sessions.stop(&session.id, None).unwrap();
        let token = crate::subagents::Cancellation::new(&sessions, &session.id);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "local-pre-cancel",
            ProviderKind::Local,
            ProviderProtocol::OpenAI,
            "m",
            &endpoint,
        );
        let io = RequestIo::build(
            Some(&token),
            RequestIo::provider_client_for(Some(&provider)),
            None,
        )
        .unwrap();
        let res = io.run_send(|| io.client.post(&endpoint).json(&json!({"hi": true})).send());
        assert!(
            matches!(res, Err(ChatModelError::Http(_))),
            "expected cancellation error, got {res:?}"
        );
        assert!(
            server
                .recv_timeout(Duration::from_millis(200))
                .unwrap()
                .is_none(),
            "already-cancelled run_send must not send an outbound HTTP request"
        );
    }

    #[test]
    fn sanitize_plain_schema_flattens_one_of_and_any_of_objects_preserving_properties() {
        let schedule = crate::tools::schema("schedule").unwrap();
        let target = sanitize_plain_schema(&schedule["input_schema"]["properties"]["target"]);
        assert_eq!(target["type"], "object", "{target}");
        assert!(target.get("oneOf").is_none(), "{target}");
        assert_eq!(
            target["properties"]["type"]["enum"],
            json!(["card", "prompt"])
        );
        assert!(target["properties"]["id"].is_object(), "{target}");
        assert!(target["properties"]["text"].is_object(), "{target}");
        assert!(
            target["description"].as_str().unwrap_or("").contains("id")
                && target["description"]
                    .as_str()
                    .unwrap_or("")
                    .contains("text"),
            "{target}"
        );

        let kind = sanitize_plain_schema(&schedule["input_schema"]["properties"]["kind"]);
        assert_eq!(kind["type"], "object", "{kind}");
        assert!(kind.get("oneOf").is_none(), "{kind}");
        assert_eq!(
            kind["properties"]["type"]["enum"],
            json!(["interval", "daily"])
        );
        assert_eq!(kind["properties"]["seconds"]["type"], "integer", "{kind}");
        assert_eq!(kind["properties"]["time"]["type"], "string", "{kind}");
        assert!(
            kind["description"]
                .as_str()
                .unwrap_or("")
                .contains("seconds")
                && kind["description"].as_str().unwrap_or("").contains("time"),
            "{kind}"
        );

        let agent_message = crate::tools::schema("agent_message").unwrap();
        let msg_props = &agent_message["input_schema"]["properties"]["tool"]["properties"];
        let channel = sanitize_plain_schema(&msg_props["channel"]);
        assert_eq!(channel["type"], "object", "{channel}");
        assert!(channel.get("oneOf").is_none(), "{channel}");
        assert_eq!(
            channel["properties"]["feature"]["type"], "string",
            "{channel}"
        );
        assert!(
            channel["description"]
                .as_str()
                .unwrap_or("")
                .contains("project")
                && channel["description"]
                    .as_str()
                    .unwrap_or("")
                    .contains("feature"),
            "{channel}"
        );

        let delivery = sanitize_plain_schema(&msg_props["delivery"]);
        assert_eq!(delivery["type"], "object", "{delivery}");
        assert!(delivery.get("oneOf").is_none(), "{delivery}");
        assert_eq!(
            delivery["properties"]["reply"]["type"], "string",
            "{delivery}"
        );
        assert!(
            delivery["description"]
                .as_str()
                .unwrap_or("")
                .contains("ack")
                && delivery["description"]
                    .as_str()
                    .unwrap_or("")
                    .contains("reply"),
            "{delivery}"
        );

        let agent_edit = crate::agent_change_tool::schema("agent_edit");
        let permissions =
            sanitize_plain_schema(&agent_edit["input_schema"]["properties"]["permissions"]);
        assert_eq!(permissions["type"], "object", "{permissions}");
        let rule = &permissions["properties"]["rules"]["items"];
        assert_eq!(rule["type"], "object", "{permissions}");
        assert!(rule.get("anyOf").is_none(), "{permissions}");
        for key in [
            "pattern",
            "permission",
            "tool",
            "literal",
            "project",
            "path",
            "command",
            "host",
            "server",
            "name",
            "skill",
            "agent",
        ] {
            assert!(rule["properties"][key].is_object(), "missing {key}: {rule}");
        }
        assert!(
            rule["description"]
                .as_str()
                .unwrap_or("")
                .contains("pattern")
                && rule["description"].as_str().unwrap_or("").contains("tool"),
            "{rule}"
        );

        let skill_import = crate::extension_change_tool::schema("skill_import");
        let source = sanitize_plain_schema(&skill_import["input_schema"]["properties"]["source"]);
        assert_eq!(source["type"], "object", "{source}");
        assert!(source.get("oneOf").is_none(), "{source}");
        assert_eq!(
            source["properties"]["kind"]["enum"],
            json!(["git", "archive"])
        );
        for key in ["url", "revision", "sha256"] {
            assert!(
                source["properties"][key].is_object(),
                "missing {key}: {source}"
            );
        }

        let mcp_add = crate::extension_change_tool::schema("mcp_add");
        let registration =
            sanitize_plain_schema(&mcp_add["input_schema"]["properties"]["registration"]);
        assert_eq!(registration["type"], "object", "{registration}");
        assert!(registration.get("oneOf").is_none(), "{registration}");
        assert_eq!(
            registration["properties"]["kind"]["enum"],
            json!(["http", "stdio"])
        );
        for key in ["url", "command", "args", "env_names"] {
            assert!(
                registration["properties"][key].is_object(),
                "missing {key}: {registration}"
            );
        }
    }

    #[test]
    fn check_stream_collapses_generic_transport_error_to_incomplete() {
        assert_eq!(
            check_stream(
                Err(ChatModelError::Http(
                    "could not send or read the provider request".into()
                )),
                false
            ),
            Err(ChatModelError::StreamIncomplete)
        );
        let overflow = ChatModelError::Http("HTTP 400: context_length_exceeded".into());
        assert_eq!(check_stream(Err(overflow.clone()), false), Err(overflow));
        let stopped = ChatModelError::Http("stopped by the operator".into());
        assert_eq!(check_stream(Err(stopped.clone()), false), Err(stopped));
    }

    #[test]
    fn responses_retry_restores_no_replay_on_terminal_failure() {
        let (base, seen) = serve_seq(vec![
            (
                400,
                false,
                json!({"error":{"message":"stale reasoning item"}}).to_string(),
            ),
            (
                400,
                false,
                json!({"error":{"code":"context_length_exceeded","message":"maximum context length exceeded"}}).to_string(),
            ),
        ]);
        let store = ProviderStore::open_in_memory().unwrap();
        let provider = make_provider(
            &store,
            "openai-retry-terminal",
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            "gpt-test",
            &base,
        );
        let io =
            RequestIo::build(None, RequestIo::provider_client_for(Some(&provider)), None).unwrap();
        let messages = [
            ModelMessage::User("hi".into()),
            ModelMessage::Reply(Box::new(Reply {
                key: replay_key(&provider),
                items: vec![json!({"type":"reasoning","encrypted_content":"enc"})],
                ..Default::default()
            })),
            ModelMessage::Assistant {
                text: "ok".into(),
                tool_calls: vec![],
            },
        ];
        let err = openai::responses(
            &io,
            &provider,
            &base,
            None,
            &messages,
            &[],
            &mut |_| {},
            &Default::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("context_length_exceeded"), "{err}");
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert!(
            !io.no_replay.get(),
            "terminal 400 after replay-stripped retry must restore io.no_replay"
        );
    }
}
