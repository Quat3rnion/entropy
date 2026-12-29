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
