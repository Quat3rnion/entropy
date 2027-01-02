//! Regression tests for agent loop reliability and ergonomics:
//! - Live ProviderAdapter context-length overflow triggers one compaction retry
//! - Gemini wire adapter alternates user/model turns when context/notes follow tool results
//! - Same-file edits in a single tool batch serialize cleanly instead of racing on base revision
//! - Parallel reads preserve the denied-write guard streak
//! - Hallucinated tool names, binary reads and directory reads are recoverable in worker runs
//! - attributed_edit produces accurate line diffs (including duplicate lines) and accurate mismatch hints
//! - Soft compaction preserves a concise digest of dropped tool/edit/error activity

use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::chat_tools::ProviderAdapter;
use harness::compaction::{compact, CompactMessage, Method};
use harness::fixture::DisposableRepo;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol, ProviderStore};
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

fn context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-ergo".into(),
        owner: "worker".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    }
}

fn serve_json(replies: Vec<(u16, Value)>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen: Arc<Mutex<Vec<Value>>> = Default::default();
    let sink = seen.clone();
    std::thread::spawn(move || {
        for (status, reply) in replies {
            let Ok(mut request) = server.recv() else {
                return;
            };
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap_or(Value::Null));
            let _ = request.respond(
                Response::from_string(reply.to_string())
                    .with_status_code(status)
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
            );
        }
    });
    (base, seen)
}

#[test]
fn real_provider_context_overflow_triggers_compaction_even_with_known_window() {
    let (base, seen) = serve_json(vec![
        (
            400,
            json!({"error": {"code": "context_length_exceeded", "message": "This model's maximum context length is 32768 tokens. secret-should-not-leak"}}),
        ),
        (
            200,
            json!({"choices": [{"message": {"content": "recovered after compaction"}, "finish_reason": "stop"}]}),
        ),
    ]);
    let mut provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    // Configured window is much larger than the server's actual limit, so
    // pre-flight hard_budget does not trigger before attempt 0.
    provider.context_windows.insert("model-x".into(), 200_000);
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let repo = DisposableRepo::new("ergo-overflow-retry");
    let history: Vec<_> = (0..8)
        .map(|i| ModelMessage::Assistant {
            text: format!("earlier step {i} {}", "payload ".repeat(200)),
            tool_calls: Vec::new(),
        })
        .collect();
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "finish the task",
        ProjectPolicy::local(),
        &context(&repo),
        RunOptions {
            history: Some(&history),
            ..RunOptions::default()
        },
    )
    .expect("context overflow should compact once and recover");
    assert!(steps.is_empty());
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2, "one retry after compaction");
    let first_msgs = requests[0]["messages"].as_array().unwrap().len();
    let second_msgs = requests[1]["messages"].as_array().unwrap().len();
    assert!(
        second_msgs < first_msgs,
        "retry must send compacted history: {first_msgs} -> {second_msgs}"
    );
}

#[test]
fn context_overflow_that_cannot_shrink_fails_without_resending_identical_prompt() {
    let (base, seen) = serve_json(vec![
        (
            413,
            json!({"error": {"message": "Prompt is too long for this endpoint. raw-token-secret"}}),
        ),
        (
            200,
            json!({"choices": [{"message": {"content": "should not be reached"}}]}),
        ),
    ]);
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let repo = DisposableRepo::new("ergo-overflow-unshrinkable");
    let err = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "short goal",
        ProjectPolicy::local(),
        &context(&repo),
        RunOptions::default(),
    )
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("context_length_exceeded"), "{text}");
    assert!(
        !text.contains("raw-token-secret"),
        "raw error body must stay redacted: {text}"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "must not resend an identical uncompacted prompt"
    );
}

#[test]
fn gemini_merges_consecutive_same_role_turns() {
    let (base, seen) = serve_json(vec![(
        200,
        json!({"candidates": [{"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}]}),
    )]);
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "gemini-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let messages = vec![
        ModelMessage::System("Be brief.".into()),
        ModelMessage::User("start".into()),
        ModelMessage::Assistant {
            text: "thinking aloud".into(),
            tool_calls: vec![],
        },
        ModelMessage::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: json!({"path": "a.txt"}),
            }],
        },
        ModelMessage::ToolResult {
            id: "c1".into(),
            output: "file content".into(),
        },
        ModelMessage::Context {
            text: "Remembered fact".into(),
            durable: false,
        },
        ModelMessage::User("[meter] turn 1".into()),
    ];
    adapter.infer(&messages).unwrap();
    let requests = seen.lock().unwrap();
    let contents = requests[0]["contents"].as_array().unwrap();
    let roles: Vec<&str> = contents
        .iter()
        .map(|entry| entry["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        vec!["user", "model", "user"],
        "Gemini contents must strictly alternate roles: {contents:#?}"
    );
    assert_eq!(contents[1]["parts"].as_array().unwrap().len(), 2);
    assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 3);
}

#[test]
fn same_file_edits_in_one_batch_serialize_and_both_succeed() {
    let repo = DisposableRepo::new("ergo-same-file-batch");
    repo.write("lib.rs", "fn a() { 1 }\nfn b() { 2 }\n");
    let ctx = context(&repo);
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![
                ToolCall {
                    id: "e1".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({
                        "path": "lib.rs",
                        "old_string": "fn a() { 1 }",
                        "new_string": "fn a() { 10 }"
                    }),
                },
                ToolCall {
                    id: "e2".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({
                        "path": "lib.rs",
                        "old_string": "fn b() { 2 }",
                        "new_string": "fn b() { 20 }"
                    }),
                },
            ]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run("edit both functions", ProjectPolicy::scripted(), &ctx)
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        !steps[0].result.output.starts_with("error:"),
        "{}",
        steps[0].result.output
    );
    assert!(
        !steps[1].result.output.starts_with("error:"),
        "{}",
        steps[1].result.output
    );
    assert_eq!(repo.read("lib.rs"), "fn a() { 10 }\nfn b() { 20 }\n");
}

#[test]
fn worker_recovers_from_hallucinated_tool_names_and_binary_or_dir_reads() {
    let repo = DisposableRepo::new("ergo-worker-recoverable");
    std::fs::create_dir_all(repo.root.join("subdir")).unwrap();
    std::fs::write(repo.root.join("blob.bin"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
    repo.write("real.txt", "hello\n");

    struct RecoveryModel {
        turn: AtomicUsize,
        seen_results: Arc<Mutex<Vec<String>>>,
    }
    impl ModelAdapter for RecoveryModel {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            if let Some(ModelMessage::ToolResult { output, .. }) = messages.last() {
                self.seen_results.lock().unwrap().push(output.clone());
            }
            let turn = self.turn.fetch_add(1, Ordering::Relaxed);
            match turn {
                0 => Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "t0".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "ls"}),
                }])),
                1 => Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "t1".into(),
                    name: "read".into(),
                    arguments: json!({"path": "blob.bin"}),
                }])),
                2 => Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "t2".into(),
                    name: "read".into(),
                    arguments: json!({"path": "subdir"}),
                }])),
                3 => Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "t3".into(),
                    name: "read".into(),
                    arguments: json!({"path": "real.txt"}),
                }])),
                _ => Ok(ModelResponse::Text("recovered".into())),
            }
        }
    }

    let seen_results = Arc::new(Mutex::new(Vec::new()));
    let model = RecoveryModel {
        turn: AtomicUsize::new(0),
        seen_results: seen_results.clone(),
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run(
        "inspect workspace",
        ProjectPolicy::scripted(),
        &context(&repo),
    )
    .expect("worker must recover from hallucinated tool, binary read and dir read");
    assert_eq!(steps.len(), 4);
    let results = seen_results.lock().unwrap();
    assert!(
        results[0].contains("managed_shell"),
        "bash hallucination should hint managed_shell: {}",
        results[0]
    );
    assert!(
        results[1].contains("binary or not valid UTF-8"),
        "binary read should report non-UTF-8: {}",
        results[1]
    );
    assert!(
        results[2].contains("is a directory") && results[2].contains("glob"),
        "directory read should suggest glob: {}",
        results[2]
    );
    assert!(results[3].contains("hello"), "{}", results[3]);
}

#[test]
fn attributed_edit_reports_duplicate_line_diffs_and_accurate_hints() {
    let repo = DisposableRepo::new("ergo-edit-diff");
    repo.write(
        "code.rs",
        "use std::io;\n\nfn first() {\n    return;\n}\n\nfn second() {\n    return;\n    return;\n}\n",
    );
    let ctx = context(&repo);
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };

    // Deleting a duplicate line (`    return;`) must NOT report `(no textual change)`.
    let result = registry
        .call(
            "attributed_edit",
            &json!({
                "path": "code.rs",
                "old_string": "fn second() {\n    return;\n    return;\n}",
                "new_string": "fn second() {\n    return;\n}"
            }),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(
        !result.output.contains("(no textual change)"),
        "duplicate line deletion must show a real diff: {}",
        result.output
    );
    assert!(
        result.output.contains("-     return;"),
        "diff must show removed duplicate line: {}",
        result.output
    );
    assert!(result.output.contains("@@ "), "{}", result.output);

    // Closest line hint must find the actual target line (not line 1) and show its line number.
    let err = registry
        .call(
            "attributed_edit",
            &json!({
                "path": "code.rs",
                "old_string": "  fn second() {\n",
                "new_string": "fn second() {\n"
            }),
            &ctx,
            &egress,
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Closest line (line 7)"), "{msg}");
    assert!(msg.contains("fn second()"), "{msg}");
    assert!(msg.contains("whitespace differs"), "{msg}");

    // Ambiguous match mid-line must report exact 1-based line numbers (no off-by-one).
    let err = registry
        .call(
            "attributed_edit",
            &json!({
                "path": "code.rs",
                "old_string": "return;",
                "new_string": "return ();"
            }),
            &ctx,
            &egress,
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("matched 2 times"), "{msg}");
    assert!(msg.contains("lines 4, 8"), "{msg}");

    // Empty old_string on a non-empty file returns a clear argument error.
    let err = registry
        .call(
            "attributed_edit",
            &json!({"path": "code.rs", "old_string": "", "new_string": "x"}),
            &ctx,
            &egress,
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("old_string must not be empty"),
        "{err}"
    );
}

#[test]
fn soft_compaction_summary_preserves_dropped_activity_highlights() {
    let mut messages = vec![CompactMessage {
        id: "0".into(),
        role: "user".into(),
        text: "Fix the parser bug.".into(),
        images: 0,
        thinking: None,
        protected: true,
    }];
    messages.push(CompactMessage {
        id: "1".into(),
        role: "assistant".into(),
        text: "[tool call] attributed_edit {\"path\":\"src/parser.rs\"}".into(),
        images: 0,
        thinking: None,
        protected: false,
    });
    messages.push(CompactMessage {
        id: "2".into(),
        role: "tool".into(),
        text: format!(
            "recorded src/parser.rs at revision rev-1\n{}",
            "diff line\n".repeat(400)
        ),
        images: 0,
        thinking: None,
        protected: false,
    });
    for i in 3..8 {
        messages.push(CompactMessage {
            id: i.to_string(),
            role: "assistant".into(),
            text: format!("recent step {i}"),
            images: 0,
            thinking: None,
            protected: false,
        });
    }
    let result = compact(&messages, Method::Soft, None);
    let summary = result.summary.as_deref().expect("summary produced");
    assert!(
        summary.contains("Dropped activity"),
        "expected dropped activity digest: {summary}"
    );
    assert!(
        summary.contains("src/parser.rs"),
        "expected edited file in dropped activity digest: {summary}"
    );
}

#[test]
fn parallel_reads_do_not_reset_denied_write_streak() {
    let repo = DisposableRepo::new("ergo-parallel-denied-streak");
    repo.write("a.txt", "alpha\n");
    repo.write("b.txt", "beta\n");
    let ctx = context(&repo);
    let denied_cmd = |id: &str| ToolCall {
        id: id.into(),
        name: "managed_shell".into(),
        arguments: json!({"command": "echo changed > a.txt"}),
    };
    let read_pair = || {
        vec![
            ToolCall {
                id: "r1".into(),
                name: "read".into(),
                arguments: json!({"path": "a.txt"}),
            },
            ToolCall {
                id: "r2".into(),
                name: "read".into(),
                arguments: json!({"path": "b.txt"}),
            },
        ]
    };
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![denied_cmd("s1")]),
            ModelResponse::ToolCalls(vec![denied_cmd("s2")]),
            // Parallel reads must not clear the denied-write streak.
            ModelResponse::ToolCalls(read_pair()),
            ModelResponse::ToolCalls(vec![denied_cmd("s3")]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let err = loop_
        .run("update a.txt", ProjectPolicy::scripted(), &ctx)
        .unwrap_err();
    assert!(
        matches!(err, AgentError::DeniedWriteLoop(_)),
        "expected DeniedWriteLoop after 3rd denied shell write across parallel reads, got {err:?}"
    );
}

#[test]
fn context_edit_strips_thinking_blocks_from_later_anthropic_turns() {
    use harness::controller::Controller;
    use harness::server::Api;

    let repo = DisposableRepo::new("ergo-context-edit-bare");
    repo.write("a.txt", &"hello world ".repeat(80));
    repo.write("b.txt", "second file\n");
    let dir = Controller::scratch("ergo-context-edit-bare");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();

    let (base, seen) = serve_json(vec![
        (
            200,
            json!({
                "content": [
                    {"type": "thinking", "thinking": "first thought", "signature": "sig-1"},
                    {"type": "tool_use", "id": "t1", "name": "read", "input": {"path": "a.txt"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 10, "output_tokens": 5}
            }),
        ),
        (
            200,
            json!({
                "content": [
                    {"type": "thinking", "thinking": "second thought", "signature": "sig-2"},
                    {"type": "tool_use", "id": "t2", "name": "read", "input": {"path": "b.txt"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 20, "output_tokens": 5}
            }),
        ),
        (
            200,
            json!({
                "content": [
                    {"type": "thinking", "thinking": "third thought", "signature": "sig-3"},
                    {"type": "tool_use", "id": "t3", "name": "context_edit", "input": {"id": 3, "action": "condense", "text": "read a.txt"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 30, "output_tokens": 5}
            }),
        ),
        (
            200,
            json!({
                "content": [{"type": "text", "text": "done"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 15, "output_tokens": 2}
            }),
        ),
    ]);

    controller
        .providers
        .create_with_protocol(
            "mock-claude",
            ProviderKind::Local,
            "claude-sonnet-4-6",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::Anthropic,
        )
        .unwrap();
    let api = Api::new(controller.clone());
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/projects/{project}/profiles/general/harness"),
        r#"{"context_mode":"self_managed","turn_meter":false}"#,
    );
    assert_eq!(status, 200, "{body}");

    let reply = controller
        .chat(&project, None, "Read a.txt and b.txt", None, None)
        .unwrap();
    assert_eq!(reply.text, "done", "{:?}", reply.error);

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 4);
    // Before context_edit (request 2), sig-2 is still replayed.
    assert!(
        requests[2]["messages"].to_string().contains("sig-2"),
        "sig-2 should replay before history edit: {}",
        requests[2]["messages"]
    );
    // After context_edit condensed entry 3 (t1), later turns (t2 with sig-2)
    // must NOT replay signed thinking blocks.
    let final_msgs = requests[3]["messages"].to_string();
    assert!(
        !final_msgs.contains("sig-2") && !final_msgs.contains("sig-1"),
        "thinking blocks after a condensed entry must be stripped: {final_msgs}"
    );
}

#[test]
fn chat_system_prompt_avoids_duplicate_coordination_and_empty_skills_line() {
    use harness::controller::Controller;

    let (base, seen) = serve_json(vec![(
        200,
        json!({"choices": [{"message": {"content": "Hello!"}, "finish_reason": "stop"}]}),
    )]);
    let dir = Controller::scratch("ergo-chat-prompt-dedup");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let reply = controller.chat(&project, None, "Hi", None, None).unwrap();
    assert_eq!(reply.text, "Hello!", "{:?}", reply.error);

    let requests = seen.lock().unwrap();
    let system = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert_eq!(
        system
            .matches("primary path for agent coordination")
            .count(),
        1,
        "coordination rule must appear once in chat, not duplicated: {system}"
    );
    assert!(
        !system.contains("Skills available: ."),
        "empty skills list must not leave a dangling sentence: {system}"
    );
    // Tool schemas must be sorted deterministically by name for KV prefix caching.
    let names: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(
        names, sorted,
        "tool schemas must be deterministically sorted"
    );
}

#[test]
fn restricted_worker_prompt_only_mentions_permitted_tools_and_network_policy() {
    use harness::agents::{AgentDefinition, AgentScope};

    struct Capture(Arc<Mutex<String>>);
    impl ModelAdapter for Capture {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            if let Some(ModelMessage::System(text)) = messages.first() {
                *self.0.lock().unwrap() = text.clone();
            }
            Ok(ModelResponse::Text("done".into()))
        }
    }

    let repo = DisposableRepo::new("ergo-restricted-prompt");
    let captured = Arc::new(Mutex::new(String::new()));
    let agent = AgentDefinition {
        name: "reader".into(),
        scope: AgentScope::Project("p1".into()),
        soul_md: "Read-only assistant.".into(),
        system_prompt: "Inspect files.".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec!["read".into(), "glob".into()],
    };
    let mut ctx = context(&repo);
    ctx.services.messaging = Some(Arc::new(
        harness::messaging::Messaging::open_in_memory().unwrap(),
    ));
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(Capture(captured.clone()))]),
        ToolRegistry::builtins(),
    );
    loop_
        .run_with(
            "inspect",
            ProjectPolicy {
                inference: InferenceRoute::Scripted,
                local_only: true,
                offline: true,
            },
            &ctx,
            RunOptions {
                agent: Some(&agent),
                ..RunOptions::default()
            },
        )
        .unwrap();
    let system = captured.lock().unwrap();
    assert!(system.contains("Network policy: offline"), "{system}");
    assert!(system.contains("read returns up to 2000"), "{system}");
    assert!(
        !system.contains("managed_shell is confined"),
        "denied managed_shell must not be promised: {system}"
    );
    assert!(
        !system.contains("attributed_edit prefers"),
        "denied attributed_edit must not be promised: {system}"
    );
    assert!(
        !system.contains("primary path for agent coordination"),
        "denied agent_message must not be promised: {system}"
    );
}

#[test]
fn local_openai_recovers_from_stream_options_and_role_alternation_refusals() {
    // 1. Server rejects stream_options with 400 -> adapter retries without it and remembers.
    let (base, seen) = serve_json(vec![
        (
            400,
            json!({"error": {"message": "Unknown parameter: stream_options"}}),
        ),
        (
            200,
            json!({"choices": [{"message": {"content": "first ok"}, "finish_reason": "stop"}]}),
        ),
        (
            200,
            json!({"choices": [{"message": {"content": "second ok"}, "finish_reason": "stop"}]}),
        ),
    ]);
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "local-llama",
            ProviderKind::Local,
            "qwen3",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    assert_eq!(
        adapter.infer(&[ModelMessage::User("hi".into())]).unwrap(),
        ModelResponse::Text("first ok".into())
    );
    assert_eq!(
        adapter
            .infer(&[ModelMessage::User("again".into())])
            .unwrap(),
        ModelResponse::Text("second ok".into())
    );
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].get("stream_options").is_some());
    assert!(requests[1].get("stream_options").is_none());
    assert!(requests[2].get("stream_options").is_none());

    // 2. Strict Jinja template rejects consecutive user roles -> adapter coalesces and succeeds.
    let (base, seen) = serve_json(vec![
        (
            400,
            json!({"error": {"message": "Conversation roles must alternate user/assistant/user/assistant"}}),
        ),
        (
            200,
            json!({"choices": [{"message": {"content": "merged ok"}, "finish_reason": "stop"}]}),
        ),
    ]);
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "local-mistral",
            ProviderKind::Local,
            "mistral",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let messages = vec![
        ModelMessage::System("Be brief.".into()),
        ModelMessage::User("first part".into()),
        ModelMessage::Context {
            text: "fact block".into(),
            durable: false,
        },
        ModelMessage::User("[meter] turn 1".into()),
    ];
    assert_eq!(
        adapter.infer(&messages).unwrap(),
        ModelResponse::Text("merged ok".into())
    );
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let retried = requests[1]["messages"].as_array().unwrap();
    assert_eq!(
        retried.len(),
        2,
        "system + one coalesced user: {retried:#?}"
    );
    assert_eq!(retried[1]["role"], "user");
    let combined = retried[1]["content"].as_str().unwrap();
    assert!(
        combined.contains("first part")
            && combined.contains("fact block")
            && combined.contains("[meter] turn 1")
    );
}

#[test]
fn local_models_double_encoded_fenced_and_stringified_tool_args_work_and_bad_json_explains_itself()
{
    let repo = DisposableRepo::new("ergo-local-tool-args");
    repo.write("lines.txt", "line1\nline2\nline3\nline4\n");

    let (base, seen) = serve_json(vec![
        // 1. Double-encoded JSON string + stringified integer offset/limit.
        (
            200,
            json!({"choices": [{"message": {"tool_calls": [{
                "id": "c1",
                "type": "function",
                "function": {
                    "name": "read",
                    "arguments": "\"{\\\"path\\\": \\\"lines.txt\\\", \\\"offset\\\": \\\"2\\\", \\\"limit\\\": \\\"1\\\"}\""
                }
            }]}, "finish_reason": "tool_calls"}]}),
        ),
        // 2. Markdown-fenced JSON + stringified boolean replace_all.
        (
            200,
            json!({"choices": [{"message": {"tool_calls": [{
                "id": "c2",
                "type": "function",
                "function": {
                    "name": "attributed_edit",
                    "arguments": "```json\n{\"path\":\"lines.txt\",\"old_string\":\"line\",\"new_string\":\"row\",\"replace_all\":\"true\"}\n```"
                }
            }]}, "finish_reason": "tool_calls"}]}),
        ),
        // 3. Truly broken JSON -> model gets an explicit invalid JSON message.
        (
            200,
            json!({"choices": [{"message": {"tool_calls": [{
                "id": "c3",
                "type": "function",
                "function": {
                    "name": "read",
                    "arguments": "{\"path\": broken"
                }
            }]}, "finish_reason": "tool_calls"}]}),
        ),
        // 4. Prefilled `<think>` (only closing `</think>`) separates reasoning from answer.
        (
            200,
            json!({"choices": [{"message": {"content": "internal thought\n</think>\n\nAll done."}, "finish_reason": "stop"}]}),
        ),
    ]);
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "local-qwen",
            ProviderKind::Local,
            "qwen3",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let record = adapter.record();
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::builtins(),
    )
    .run("read and edit", ProjectPolicy::local(), &context(&repo))
    .unwrap();

    assert_eq!(steps.len(), 3);
    assert!(
        steps[0].result.output.contains("3\tline3") && !steps[0].result.output.contains("line1"),
        "stringified offset=2 limit=1 must read line 3 only: {}",
        steps[0].result.output
    );
    assert_eq!(repo.read("lines.txt"), "row1\nrow2\nrow3\nrow4\n");
    assert!(
        steps[2]
            .result
            .output
            .contains("invalid JSON in arguments for read"),
        "broken JSON must explain that arguments were invalid JSON: {}",
        steps[2].result.output
    );
    let rec = record.lock().unwrap();
    assert_eq!(rec.last_text, "All done.");
    assert_eq!(rec.thinking, "internal thought");
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[test]
fn leaked_xml_tool_call_gets_targeted_nudge_and_recovers() {
    let repo = DisposableRepo::new("ergo-leaked-xml-tool");
    let (base, seen) = serve_json(vec![
        (
            200,
            json!({"choices": [{"message": {"content": "<function=read>{\"path\":\"a.txt\"}</function>"}, "finish_reason": "stop"}]}),
        ),
        (
            200,
            json!({"choices": [{"message": {"content": "Final plain answer."}, "finish_reason": "stop"}]}),
        ),
    ]);
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "local-qwen",
            ProviderKind::Local,
            "qwen3",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let adapter = ProviderAdapter::new(
        provider,
        None,
        vec![json!({"name": "read", "description": "Read", "input_schema": {"type": "object"}})],
        None,
    );
    let sessions = harness::sessions::SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("worker", "proj", "go").unwrap();
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "go",
        ProjectPolicy::local(),
        &context(&repo),
        RunOptions {
            sessions: Some(&sessions),
            session_id: Some(&session.id),
            ..RunOptions::default()
        },
    )
    .unwrap();
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let nudge = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(
        nudge.contains("native tool-calling interface"),
        "expected targeted XML tool-call nudge: {nudge}"
    );
    // Raw leaked XML must not appear in assistant_progress transcript rows.
    let transcript = sessions.transcript(&session.id).unwrap();
    assert!(
        !transcript
            .iter()
            .any(|row| row.role == "assistant_progress" && row.text.contains("<function=")),
        "{transcript:?}"
    );
}

#[test]
fn gemini_plain_fallback_sanitizes_union_and_oneof_schemas_and_probe_reads_local_windows() {
    // 1. Local model context window discovery fields.
    assert_eq!(
        harness::chat_model::context_window_of(
            &json!({"loaded_context_length": 32768, "max_context_length": 131072})
        ),
        Some(32768)
    );
    assert_eq!(
        harness::chat_model::context_window_of(&json!({"meta": {"n_ctx_train": 65536}})),
        Some(65536)
    );
    assert_eq!(
        harness::chat_model::context_window_of(&json!({"n_ctx": 16384, "n_ctx_train": 131072})),
        Some(16384)
    );

    // 2. Gemini fallback from parametersJsonSchema -> parameters sanitizes unsupported JSON Schema keywords.
    let (base, seen) = serve_json(vec![
        (
            400,
            json!({"error": {"message": "Unknown field parametersJsonSchema"}}),
        ),
        (
            200,
            json!({"candidates": [{"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}]}),
        ),
    ]);
    let provider = ProviderStore::open_in_memory()
        .unwrap()
        .create_with_protocol(
            "gemini",
            ProviderKind::Local,
            "gemini-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    let tools = vec![
        harness::tools::schema("forge_status").unwrap(),
        harness::tools::schema("schedule").unwrap(),
        harness::tools::schema("ast").unwrap(),
    ];
    let adapter = ProviderAdapter::new(provider, None, tools, None);
    adapter.infer(&[ModelMessage::User("hi".into())]).unwrap();

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let decls = requests[1]["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap();
    // forge_status.pr union ["integer", "string"] -> scalar "string"
    assert_eq!(decls[0]["parameters"]["properties"]["pr"]["type"], "string");
    // schedule.target had oneOf -> stripped and typed cleanly
    assert!(decls[1]["parameters"]["properties"]["target"]
        .get("oneOf")
        .is_none());
    assert!(decls[1]["parameters"]["properties"]["target"]["type"].is_string());
    // ast.paths array has items
    assert_eq!(
        decls[2]["parameters"]["properties"]["paths"]["items"]["type"],
        "string"
    );
}

#[test]
fn completion_gate_does_not_mask_refused_or_unknown_stop() {
    use harness::agent::{Reply, StopKind};
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::controller::Controller;
    struct StopModel {
        stop: StopKind,
    }
    impl ModelAdapter for StopModel {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, _: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            Ok(ModelResponse::Text(String::new()))
        }
        fn take_reply(&self) -> Option<Reply> {
            Some(Reply {
                stop: self.stop,
                ..Reply::default()
            })
        }
    }

    for (stop, expected) in [
        (StopKind::Refused, "refused"),
        (StopKind::Unknown, "unknown stop reason"),
    ] {
        let repo = DisposableRepo::new("ergo-gate-stop");
        let controller =
            Controller::open_fixture(&Controller::scratch("ergo-gate-ctl"), 1).unwrap();
        let project = controller.board.create_project("Gate stop").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(
                &project,
                "Implement addition in app.rs",
                "Add the two operands.",
                3,
                &[],
            )
            .unwrap()
            .id;
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(move || {
                InferenceRouter::new(vec![Box::new(StopModel { stop })])
            })),
            ..Default::default()
        };
        let out = run_card(&controller, &card, &policy).unwrap();
        assert_eq!(
            out.card_state,
            harness::board::CardStatus::Blocked,
            "{out:?}"
        );
        let reason = out.error.unwrap_or_default().to_lowercase();
        assert!(
            reason.contains(expected),
            "completion gate must not mask {stop:?}: expected {expected}, got {reason:?}"
        );
    }
}

#[test]
fn empty_commentary_turn_appends_nudge_instead_of_resending_verbatim() {
    use harness::agent::{Reply, StopKind};
    struct CommentaryModel {
        turn: AtomicUsize,
        seen: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
    }
    impl ModelAdapter for CommentaryModel {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            self.seen.lock().unwrap().push(messages.to_vec());
            if self.turn.fetch_add(1, Ordering::Relaxed) == 0 {
                Ok(ModelResponse::Text("   ".into()))
            } else {
                Ok(ModelResponse::Text("done".into()))
            }
        }
        fn take_reply(&self) -> Option<Reply> {
            let stop = if self.turn.load(Ordering::Relaxed) == 1 {
                StopKind::Commentary
            } else {
                StopKind::Final
            };
            Some(Reply {
                stop,
                ..Reply::default()
            })
        }
    }

    let repo = DisposableRepo::new("ergo-empty-commentary");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let model = CommentaryModel {
        turn: AtomicUsize::new(0),
        seen: seen.clone(),
    };
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run("go", ProjectPolicy::scripted(), &context(&repo))
    .unwrap();
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        matches!(requests[1].last(), Some(ModelMessage::User(text)) if text.contains("no tool call and no final answer")),
        "empty commentary must append a nudge User message: {:?}",
        requests[1]
    );
    assert!(
        requests[1]
            .iter()
            .any(|m| matches!(m, ModelMessage::Assistant { text, .. } if text == "[No reply.]")),
        "empty commentary must keep role alternation with [No reply.]: {:?}",
        requests[1]
    );
}

#[test]
fn no_change_accepts_reverted_edit_with_zero_net_diff() {
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::controller::Controller;
    let repo = DisposableRepo::new("ergo-reverted-no-change");
    // Use rustfmt-canonical form so post-edit formatting does not leave a
    // whitespace diff after reverting the logical edit.
    repo.write(
        "app.rs",
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    );
    repo.git_ok(&["add", "app.rs"]);
    repo.git_ok(&["commit", "-q", "-m", "canonical app.rs"]);
    let controller = Controller::open_fixture(&Controller::scratch("ergo-revert-ctl"), 1).unwrap();
    let project = controller
        .board
        .create_project("Revert NO_CHANGE")
        .unwrap()
        .id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(
            &project,
            "Implement addition in app.rs",
            "Ensure add returns a + b.",
            3,
            &[],
        )
        .unwrap()
        .id;
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![
                    ToolCall {
                        id: "r1".into(),
                        name: "read".into(),
                        arguments: json!({"path": "app.rs"}),
                    },
                    ToolCall {
                        id: "e1".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({
                            "path": "app.rs",
                            "old_string": "a + b",
                            "new_string": "a + b + 0"
                        }),
                    },
                    ToolCall {
                        id: "e2".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({
                            "path": "app.rs",
                            "old_string": "a + b + 0",
                            "new_string": "a + b"
                        }),
                    },
                ]),
                ModelResponse::Text(
                    "NO_CHANGE: app.rs:1 - The function already returns a + b unchanged.".into(),
                ),
            ]))])
        })),
        ..Default::default()
    };
    let out = run_card(&controller, &card, &policy).unwrap();
    assert_eq!(
        out.status, "review",
        "reverted edit with zero net diff must accept evidenced NO_CHANGE: {out:?}"
    );
    let events = controller.board.events(&card).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.kind == "card.commented" && e.detail.contains("app.rs:1")),
        "expected NO_CHANGE review comment recorded: out={out:?}, events={events:?}"
    );
}

#[test]
fn interrupted_rule_denial_does_not_complete_effect_ledger() {
    use harness::chat_model::ChatEvent;
    use harness::effect::EffectLedger;
    use harness::sessions::SessionRegistry;
    use harness::tool_permissions::{PermissionSet, PermissionStore, ToolPermission};

    let repo = DisposableRepo::new("ergo-interrupted-rule-denial");
    repo.write("target.txt", "before\n");
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("worker", "proj", "edit target").unwrap();
    let permissions = PermissionStore::open_in_memory().unwrap();
    permissions
        .set("worker", &PermissionSet::new(ToolPermission::Ask))
        .unwrap();
    let ledger_dir = harness::controller::Controller::scratch("ergo-interrupted-ledger");
    std::fs::create_dir_all(&ledger_dir).unwrap();
    let ledger_path = ledger_dir.join("effects.db");
    let effects = EffectLedger::open(&ledger_path).unwrap();
    let traces = harness::traces::TraceStore::open_in_memory().unwrap();
    let progress_events = Arc::new(Mutex::new(Vec::new()));
    let progress_sink = progress_events.clone();
    let sessions_ref = &sessions;
    let session_id = session.id.clone();
    let observer = move |event: ChatEvent| match event {
        ChatEvent::AwaitingApproval { .. } => {
            sessions_ref
                .inject(
                    &session_id,
                    harness::sessions::InjectionKind::Steer,
                    "stop and pivot",
                )
                .unwrap();
        }
        ChatEvent::ToolProgress(id) => progress_sink.lock().unwrap().push(id),
        _ => {}
    };
    let model = ScriptedModel::new(vec![
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "edit-1".into(),
            name: "attributed_edit".into(),
            arguments: json!({
                "path": "target.txt",
                "old_string": "before",
                "new_string": "after"
            }),
        }]),
        ModelResponse::Text("pivoted".into()),
    ]);
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "edit target",
        ProjectPolicy::scripted(),
        &context(&repo),
        RunOptions {
            sessions: Some(&sessions),
            session_id: Some(&session.id),
            permissions: Some(&permissions),
            effects: Some(&effects),
            traces: Some(&traces),
            observer: Some(&observer),
            approval_wait: Some(std::time::Duration::from_secs(5)),
            ..RunOptions::default()
        },
    )
    .unwrap();
    assert_eq!(repo.read("target.txt"), "before\n");
    assert!(
        progress_events.lock().unwrap().is_empty(),
        "interrupted rule denial must not emit ToolProgress"
    );
    let trace_list = traces.list().unwrap();
    assert!(
        !trace_list
            .iter()
            .flat_map(|t| t.events.iter())
            .any(|e| e.kind == "tool.called"),
        "interrupted rule denial must not trace tool.called: {trace_list:?}"
    );
    let conn = rusqlite::Connection::open(&ledger_path).unwrap();
    let effect_count: i64 = conn
        .query_row("SELECT count(*) FROM effect_records", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        effect_count, 0,
        "interrupted rule denial must not touch EffectLedger"
    );
    let _ = steps;
}

#[test]
fn forge_pending_sets_waiting_session_and_skips_blocked_terminal() {
    use harness::controller::Controller;
    use harness::forge::{ChangeState, ChangeStatus, Check, CheckState, GitHub, Target};
    use harness::lifecycle::Lifecycle;
    use harness::sessions::{SessionRegistry, SessionStatus};
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    use harness::tools::InteractionContext;

    let repo = DisposableRepo::new("ergo-forge-pending");
    repo.git_ok(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/repo.git",
    ]);
    let controller = Controller::open_fixture(&Controller::scratch("ergo-forge-ctl"), 1).unwrap();
    let project = controller.board.create_project("Forge pending").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let branch = controller
        .board
        .project(&project.id)
        .unwrap()
        .default_branch
        .unwrap_or_else(|| "main".into());
    let mock = GitHub::new(Target::new("owner/repo", branch), "base".into());
    let checks = vec![Check {
        name: "unit".into(),
        status: CheckState::Queued,
        url: None,
        started_at: None,
        finished_at: None,
    }];
    mock.set_status(
        "12",
        ChangeStatus {
            state: ChangeState::Open,
            mergeable: Some(true),
            head_sha: "head".into(),
            overall: ChangeStatus::overall(&checks),
            checks,
            review_decision: None,
            merge_commit: None,
        },
    );
    let controller = controller.with_forge_reader(Arc::new(mock));
    controller
        .permissions
        .set("worker", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "Wait on PR", "", 3, &[])
        .unwrap();
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("worker", &project.id, "wait").unwrap();
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start(&card.id, "attempt-1", "worker").unwrap();
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: card.id.clone(),
        owner: "worker".into(),
        services: ToolServices {
            project: Some(project.id.clone()),
            ..Default::default()
        },
        board: Some(controller.board.clone()),
        journal: None,
    };
    let model = ScriptedModel::new(vec![ModelResponse::ToolCalls(vec![ToolCall {
        id: "fw-1".into(),
        name: "forge_wait".into(),
        arguments: json!({"pr": 12, "for": "checks", "timeout_minutes": 3}),
    }])]);
    let err = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "wait on PR 12",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            sessions: Some(&sessions),
            session_id: Some(&session.id),
            lifecycle: Some(&lifecycle),
            run_id: Some(&run.id),
            permissions: Some(&controller.permissions),
            approval_wait: Some(std::time::Duration::ZERO),
            interactions: Some(InteractionContext {
                controller: &controller,
                card_id: Some(&card.id),
                session_id: Some(&session.id),
            }),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, AgentError::ForgePending(_)),
        "expected ForgePending, got {err:?}"
    );
    assert_eq!(
        sessions.get(&session.id).unwrap().unwrap().status,
        SessionStatus::Waiting,
        "ForgePending must mark session Waiting"
    );
    assert_eq!(
        lifecycle.get(&run.id).unwrap().unwrap().terminal,
        None,
        "ForgePending must not emit TerminalKind::Blocked"
    );
}

#[test]
fn route_resolution_enforces_local_only_offline_and_endpoint() {
    use harness::model_routing::{ModelRoute, ModelRouteStore, ModelTarget};
    let repo = DisposableRepo::new("ergo-route-local-only");
    let providers = ProviderStore::open_in_memory().unwrap();
    let hosted = providers
        .create(
            "hosted",
            ProviderKind::Hosted,
            "m",
            Some("https://api.example.test"),
            AuthSource::None,
        )
        .unwrap();
    let empty_local = providers
        .create(
            "empty-local",
            ProviderKind::Local,
            "m",
            Some("   "),
            AuthSource::None,
        )
        .unwrap();
    let good_local = providers
        .create(
            "good-local",
            ProviderKind::Local,
            "m",
            Some("http://127.0.0.1:8080"),
            AuthSource::None,
        )
        .unwrap();
    let routes = ModelRouteStore::open_in_memory().unwrap();
    routes
        .upsert(&ModelRoute {
            key: "coder".into(),
            project_id: None,
            primary: ModelTarget {
                provider_id: hosted.id.clone(),
                model: "m".into(),
            },
            fallbacks: vec![
                ModelTarget {
                    provider_id: empty_local.id.clone(),
                    model: "m".into(),
                },
                ModelTarget {
                    provider_id: good_local.id.clone(),
                    model: "m".into(),
                },
            ],
        })
        .unwrap();
    let traces = harness::traces::TraceStore::open_in_memory().unwrap();
    let mut local_policy = ProjectPolicy::scripted();
    local_policy.local_only = true;
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "goal",
        local_policy,
        &context(&repo),
        RunOptions {
            providers: Some(&providers),
            routes: Some(&routes),
            route_key: Some("coder"),
            traces: Some(&traces),
            ..Default::default()
        },
    )
    .unwrap();
    let trace = traces.list().unwrap().into_iter().next().unwrap();
    assert!(
        trace
            .events
            .iter()
            .any(|e| e.kind == "model.route" && e.detail.contains(&good_local.id)),
        "local_only must skip hosted and blank-endpoint providers: {trace:?}"
    );
}

#[test]
fn empty_truncated_continuation_keeps_role_alternation_and_skips_empty_interrupted_row() {
    use harness::sessions::SessionRegistry;
    struct TruncateThenFinish {
        turn: AtomicUsize,
        seen: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
    }
    impl ModelAdapter for TruncateThenFinish {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            self.seen.lock().unwrap().push(messages.to_vec());
            if self.turn.fetch_add(1, Ordering::Relaxed) == 0 {
                Ok(ModelResponse::Truncated(String::new()))
            } else {
                Ok(ModelResponse::Text("done".into()))
            }
        }
    }
    let repo = DisposableRepo::new("ergo-empty-truncated");
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("worker", "proj", "go").unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(TruncateThenFinish {
            turn: AtomicUsize::new(0),
            seen: seen.clone(),
        })]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "go",
        ProjectPolicy::scripted(),
        &context(&repo),
        RunOptions {
            sessions: Some(&sessions),
            session_id: Some(&session.id),
            usage_kind: harness::usage::UsageKind::Card,
            ..Default::default()
        },
    )
    .unwrap();
    let transcript = sessions.transcript(&session.id).unwrap();
    assert!(
        !transcript
            .iter()
            .any(|row| row.role == "assistant_interrupted"),
        "empty truncated reply must not append empty assistant_interrupted row: {transcript:?}"
    );
    let requests = seen.lock().unwrap();
    assert!(
        requests[1]
            .iter()
            .any(|m| matches!(m, ModelMessage::Assistant { text, .. } if text == "[No reply.]")),
        "empty truncated continuation must insert Assistant([No reply.]): {:?}",
        requests[1]
    );
}
