//! In-loop context compaction: the agent loop estimates token pressure each
//! turn and compacts mechanically when the budget is passed, so a long tool
//! loop keeps its constraints and recent work instead of failing on context.

use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::fixture::DisposableRepo;
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::json;
use std::sync::Arc;

#[test]
fn smaller_fallback_recaps_results_that_compaction_replayed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    #[derive(Default)]
    struct Switch(AtomicBool);
    impl ModelAdapter for Switch {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn context_budget(&self) -> Option<usize> {
            Some(40_000)
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            let window = if self.0.load(Ordering::Relaxed) {
                32_768
            } else {
                160_000
            };
            Some(("fixture".into(), Some(window), 0))
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let results: Vec<_> = messages
                .iter()
                .filter_map(|message| match message {
                    ModelMessage::User(text) => text.strip_prefix("[tool result] "),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 4);
            if !self.0.swap(true, Ordering::Relaxed) {
                assert!(results.iter().all(|text| text.len() > 10_000));
                return Ok(ModelResponse::ModelSwitched {
                    from: "large".into(),
                    to: "small".into(),
                    reason: "fixture".into(),
                });
            }
            assert!(results.iter().all(|text| text.len() <= (32_768 - 4096) / 8));
            Ok(ModelResponse::Text("done".into()))
        }
    }
    let repo = DisposableRepo::new("m47-fallback");
    let ctx = basic_context(&repo);
    let history = (0..4)
        .map(|i| ModelMessage::ToolResult {
            id: i.to_string(),
            output: format!("result {i}\n{}", "x".repeat(18_000)),
        })
        .collect::<Vec<_>>();
    AgentLoop::new(
        InferenceRouter::new(vec![Box::<Switch>::default()]),
        ToolRegistry::builtins(),
    )
    .run_with(
        &"g".repeat(12_000),
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            history: Some(&history),
            ..RunOptions::default()
        },
    )
    .unwrap();
}

#[test]
fn smaller_fallback_preserves_numbered_read_continuation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Fallback(AtomicUsize);
    impl ModelAdapter for Fallback {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            Some((
                "fixture".into(),
                Some(if self.0.load(Ordering::Relaxed) > 1 {
                    32_768
                } else {
                    524_288
                }),
                0,
            ))
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let turn = self.0.fetch_add(1, Ordering::Relaxed);
            if turn == 0 {
                return Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "numbered".into(),
                    name: "read".into(),
                    arguments: json!({"path":"lines.txt","offset":10,"limit":200}),
                }]));
            }
            let Some(ModelMessage::ToolResult { output, .. }) = messages.last() else {
                panic!("no read")
            };
            if turn == 1 {
                assert!(output.contains("continue with offset 210"));
                assert!(output.len() > 3584);
                return Ok(ModelResponse::ModelSwitched {
                    from: "large".into(),
                    to: "small".into(),
                    reason: "fixture".into(),
                });
            }
            assert!(output.len() <= 3584);
            let mut lines = output.lines().rev();
            let footer = lines.next().unwrap();
            let number = lines
                .next()
                .unwrap()
                .split_once('\t')
                .unwrap()
                .0
                .trim()
                .parse::<usize>()
                .unwrap();
            assert!(number < 210);
            assert_eq!(
                footer,
                format!("[10-{number} of 400 lines] continue with offset {number}")
            );
            Ok(ModelResponse::Text("done".into()))
        }
    }
    let repo = DisposableRepo::new("m47-numbered-fallback");
    std::fs::write(
        repo.root.join("lines.txt"),
        format!("line {}\n", "é".repeat(48)).repeat(400),
    )
    .unwrap();
    AgentLoop::new(
        InferenceRouter::new(vec![Box::<Fallback>::default()]),
        ToolRegistry::builtins(),
    )
    .run(
        "read line pages",
        ProjectPolicy::scripted(),
        &basic_context(&repo),
    )
    .unwrap();
}

#[test]
fn smaller_fallback_keeps_artifact_byte_page_offsets_exact() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Fallback(AtomicUsize);
    impl ModelAdapter for Fallback {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            let window = if self.0.load(Ordering::Relaxed) >= 3 {
                32_768
            } else {
                524_288
            };
            Some(("fixture".into(), Some(window), 0))
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let turn = self.0.fetch_add(1, Ordering::Relaxed);
            let output = match messages.last() {
                Some(ModelMessage::ToolResult { output, .. }) => output.as_str(),
                _ => "",
            };
            let request = match turn {
                0 => ("grep", json!({"pattern":"needle"})),
                1 => {
                    let (_, path) = output
                        .lines()
                        .next()
                        .unwrap()
                        .trim_end_matches(']')
                        .rsplit_once("; ")
                        .unwrap();
                    (
                        "read",
                        json!({"path":path,"byte_offset":10_000,"max_bytes":48_000}),
                    )
                }
                2 => {
                    assert!(output.len() > 40_000);
                    return Ok(ModelResponse::ModelSwitched {
                        from: "large".into(),
                        to: "small".into(),
                        reason: "transient".into(),
                    });
                }
                _ => {
                    assert!(output.len() <= 3584);
                    let (head, body) = output.split_once('\n').unwrap();
                    let (_, span) = head.split_once("; bytes 10000-").unwrap();
                    let next: usize = span.split_once(" of ").unwrap().0.parse().unwrap();
                    let (body, footer) = body
                        .rsplit_once("\n[tool result truncated; continue with byte_offset ")
                        .expect("continued byte page");
                    assert_eq!(next - 10_000, body.len());
                    assert_eq!(footer.trim_end(), format!("{next}]"));
                    return Ok(ModelResponse::Text("done".into()));
                }
            };
            Ok(ModelResponse::ToolCalls(vec![ToolCall {
                id: turn.to_string(),
                name: request.0.into(),
                arguments: request.1,
            }]))
        }
    }
    let repo = DisposableRepo::new("m47-repage");
    std::fs::write(
        repo.root.join("source.txt"),
        "needle ".to_string() + &"é".repeat(60_000),
    )
    .unwrap();
    AgentLoop::new(
        InferenceRouter::new(vec![Box::<Fallback>::default()]),
        ToolRegistry::builtins(),
    )
    .run(
        "read artifact",
        ProjectPolicy::scripted(),
        &basic_context(&repo),
    )
    .unwrap();
}

#[test]
fn compaction_drops_optional_summary_when_it_alone_would_overflow() {
    use std::sync::atomic::{AtomicU64, Ordering};
    #[derive(Default)]
    struct Switch(AtomicU64);
    impl ModelAdapter for Switch {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            let window = self.0.load(Ordering::Relaxed);
            Some((
                "fixture".into(),
                Some(if window == 0 { 100_000 } else { window }),
                0,
            ))
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            if self.0.load(Ordering::Relaxed) == 0 {
                // Set just enough space for the protected input and four
                // short retained messages, but not a 512-byte recap.
                let kept = messages
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != 1)
                    .map(|(_, m)| harness::chat_tools::message_tokens(m) + 8)
                    .sum::<usize>();
                self.0.store((kept + 16 + 4096) as u64, Ordering::Relaxed);
                return Ok(ModelResponse::ModelSwitched {
                    from: "large".into(),
                    to: "small".into(),
                    reason: "fixture".into(),
                });
            }
            assert!(!messages
                .iter()
                .any(|m| matches!(m, ModelMessage::User(t) if t.starts_with("[context summary]"))));
            assert!(messages
                .iter()
                .any(|m| matches!(m, ModelMessage::User(t) if t.starts_with("protected goal"))));
            Ok(ModelResponse::Text("done".into()))
        }
    }
    let repo = DisposableRepo::new("m47-summary");
    let ctx = basic_context(&repo);
    let history = std::iter::once("x".repeat(12_000))
        .chain((0..4).map(|_| "prior reply".into()))
        .map(|text| ModelMessage::Assistant {
            text,
            tool_calls: vec![],
        })
        .collect::<Vec<_>>();
    AgentLoop::new(
        InferenceRouter::new(vec![Box::<Switch>::default()]),
        ToolRegistry::builtins(),
    )
    .run_with(
        &format!("protected goal\n{}", "g".repeat(4000)),
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            history: Some(&history),
            ..RunOptions::default()
        },
    )
    .unwrap();
}

fn basic_context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-ctx".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    }
}

#[test]
fn artifact_read_permission_rules_keep_the_advertised_uri() {
    use harness::tool_permissions::{
        OrderedRule, PermissionSet, PermissionStore, ToolPermission, ToolRule,
    };
    let repo = DisposableRepo::new("m47-artifact-permission");
    let ctx = basic_context(&repo);
    let permission = |allowed| {
        let uri = "artifact://grep/abcd0123-4321-4321-4321-abcdabcdabcd.txt";
        let store = PermissionStore::open_in_memory().unwrap();
        let action = if allowed {
            ToolPermission::Allow
        } else {
            ToolPermission::Deny
        };
        let default = if allowed {
            ToolPermission::Deny
        } else {
            ToolPermission::Allow
        };
        let mut set = PermissionSet::new(default);
        let rule: OrderedRule = serde_json::from_value(json!({
            "tool": "read", "path": uri, "literal": true, "permission":action
        }))
        .unwrap();
        set.rules.push(ToolRule::Ordered(rule));
        store.set("worker", &set).unwrap();
        let steps = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "artifact-read".into(),
                    name: "read".into(),
                    arguments: json!({"path":uri}),
                }]),
                ModelResponse::Text("done".into()),
            ]))]),
            ToolRegistry::builtins(),
        )
        .run_with(
            "read artifact",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&store),
                tool_errors_to_model: true,
                ..RunOptions::default()
            },
        );
        if allowed {
            assert!(steps.unwrap()[0]
                .result
                .output
                .contains("grep result is not available in this run"));
        } else {
            assert!(steps.unwrap_err().to_string().contains("denied"));
        }
    };
    permission(true);
    permission(false);
}

#[test]
fn parallel_read_preview_and_record_use_the_same_file_snapshot() {
    use harness::chat_model::ChatEvent;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct ReadBoth(AtomicUsize);
    impl ModelAdapter for ReadBoth {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn context_budget(&self) -> Option<usize> {
            Some(8192)
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse::ToolCalls(
                    ["first.txt", "second.txt"]
                        .iter()
                        .enumerate()
                        .map(|(i, path)| ToolCall {
                            id: i.to_string(),
                            name: "read".into(),
                            arguments: json!({"path":path}),
                        })
                        .collect(),
                ));
            }
            let Some(ModelMessage::ToolResult { output, .. }) = messages.last() else {
                panic!("read result missing")
            };
            assert!(output.lines().nth(1).unwrap().starts_with("ORIGINAL"));
            assert!(output.contains("continue with byte_offset"));
            Ok(ModelResponse::Text("done".into()))
        }
    }
    let repo = DisposableRepo::new("m47-read-snapshot");
    std::fs::write(repo.root.join("first.txt"), "first").unwrap();
    let second = repo.root.join("second.txt");
    std::fs::write(&second, "ORIGINAL".repeat(4000)).unwrap();
    let observer = |event| {
        if matches!(event, ChatEvent::ToolResult { id, .. } if id == "0") {
            std::fs::write(&second, "REPLACED".repeat(4000)).unwrap();
        }
    };
    let output = AgentLoop::new(
        InferenceRouter::new(vec![Box::<ReadBoth>::default()]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "read two files",
        ProjectPolicy::scripted(),
        &basic_context(&repo),
        RunOptions {
            observer: Some(&observer),
            ..RunOptions::default()
        },
    )
    .unwrap();
    assert!(output[1].result.output.starts_with("     1\tORIGINAL"));
}

#[test]
fn agent_can_read_full_grep_artifact_during_run() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Search(AtomicUsize);
    impl ModelAdapter for Search {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn context_budget(&self) -> Option<usize> {
            Some(8192)
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let turn = self.0.fetch_add(1, Ordering::Relaxed);
            let output = match messages.last() {
                Some(ModelMessage::ToolResult { output, .. }) => output.as_str(),
                _ => "",
            };
            let (name, arguments) = match turn {
                0 => ("grep", json!({"pattern":"needle","head_limit":1})),
                1 => {
                    let (_, path) = output
                        .lines()
                        .next()
                        .unwrap()
                        .trim_end_matches(']')
                        .rsplit_once("; ")
                        .expect("grep summary with path");
                    assert!(path.starts_with("artifact://grep/"));
                    (
                        "read",
                        json!({"path":path,"byte_offset":1_000_000,"max_bytes":128}),
                    )
                }
                2 => {
                    assert!(output.contains("needle end-of-bundle"));
                    ("read", json!({"path":"web/dist/app.min.js","limit":1}))
                }
                3 => {
                    assert!(output.len() <= 1024);
                    assert!(output.contains("continue with byte_offset "));
                    (
                        "read",
                        json!({"path":"web/dist/app.min.js","byte_offset":1_000_000}),
                    )
                }
                _ => {
                    assert_eq!(output.lines().nth(1), Some("needle end-of-bundle"));
                    return Ok(ModelResponse::Text("done".into()));
                }
            };
            Ok(ModelResponse::ToolCalls(vec![ToolCall {
                id: turn.to_string(),
                name: name.into(),
                arguments,
            }]))
        }
    }
    let repo = DisposableRepo::new("m47-grep-artifact");
    std::fs::create_dir_all(repo.root.join("web/dist")).unwrap();
    std::fs::write(repo.root.join("a"), "needle first\n").unwrap();
    std::fs::write(
        repo.root.join("web/dist/app.min.js"),
        "x".repeat(1_000_000) + "needle end-of-bundle\n",
    )
    .unwrap();
    let state = DisposableRepo::new("m47-grep-state");
    let mut ctx = basic_context(&repo);
    ctx.services.state_dir = Some(state.root.clone());
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::<Search>::default()]),
        ToolRegistry::builtins(),
    )
    .run("find needle", ProjectPolicy::scripted(), &ctx)
    .unwrap();
    assert_eq!(steps.len(), 4);
    assert!(steps[1].result.output.contains("needle end-of-bundle"));
    assert!(!state.root.join("tool-results").exists());
    let hash = harness::types::revision_of(
        state
            .root
            .canonicalize()
            .unwrap()
            .as_os_str()
            .as_encoded_bytes(),
    );
    let temp = std::env::temp_dir().join(format!("entropy-grep-results-{hash}"));
    assert!(!std::fs::read_dir(temp).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("run-")));
}

#[test]
fn model_gets_bounded_tool_previews_but_transcript_keeps_exact_output() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ReadModel {
        turn: AtomicUsize,
        parallel: bool,
    }
    impl ModelAdapter for ReadModel {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn context_budget(&self) -> Option<usize> {
            Some(32 * 1024)
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            if self.turn.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse::ToolCalls(
                    (0..if self.parallel { 2 } else { 1 })
                        .map(|index| ToolCall {
                            id: index.to_string(),
                            name: "read".into(),
                            arguments: json!({"path":format!("bulk-{index}.txt")}),
                        })
                        .collect(),
                ));
            }
            let results: Vec<_> = messages
                .iter()
                .filter_map(|msg| match msg {
                    ModelMessage::ToolResult { output, .. } => Some(output),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), if self.parallel { 2 } else { 1 });
            for result in results {
                assert!(result.len() <= 4096, "{} bytes sent to model", result.len());
                assert!(result.contains("[tool result truncated"));
                assert!(!result.contains("exact tail"));
            }
            Ok(ModelResponse::Text("done".into()))
        }
    }
    let repo = DisposableRepo::new("m47-bulk");
    let data = "é".repeat(500_000) + "exact tail";
    for index in 0..2 {
        std::fs::write(repo.root.join(format!("bulk-{index}.txt")), &data).unwrap();
    }
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-ctx".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let registry = harness::sessions::SessionRegistry::open_in_memory().unwrap();
    for parallel in [false, true] {
        let session = registry.create("tester", "fixture", "read files").unwrap();
        let steps = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ReadModel {
                turn: AtomicUsize::new(0),
                parallel,
            })]),
            ToolRegistry::builtins(),
        )
        .run_with(
            "read files",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                sessions: Some(&registry),
                session_id: Some(&session.id),
                ..RunOptions::default()
            },
        )
        .unwrap();
        let expected_count = if parallel { 2 } else { 1 };
        assert_eq!(steps.len(), expected_count);
        for step in steps {
            assert!(step.result.output.contains(&data));
        }
        let transcript = registry.transcript(&session.id).unwrap();
        let rows: Vec<_> = transcript.iter().filter(|row| row.role == "tool").collect();
        assert_eq!(rows.len(), expected_count);
        for row in rows {
            let payload: serde_json::Value = serde_json::from_str(&row.text).unwrap();
            assert!(payload["output"].as_str().unwrap().contains(&data));
        }
    }
}

#[test]
fn unknown_window_retries_a_provider_context_refusal_once_after_compaction() {
    struct Refuses(std::sync::atomic::AtomicUsize);
    impl ModelAdapter for Refuses {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            Some(("unknown".into(), None, 0))
        }
        fn context_budget(&self) -> Option<usize> {
            Some(96_000)
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let attempt = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let old_assistant = messages
                .iter()
                .filter(|message| {
                    matches!(message, ModelMessage::Assistant { text, .. } if text.starts_with("old"))
                })
                .count();
            let old_as_user = messages.iter().any(
                |message| matches!(message, ModelMessage::User(text) if text.starts_with("old")),
            );
            assert!(!old_as_user, "soft compaction must preserve assistant role");
            if attempt == 0 {
                assert_eq!(old_assistant, 6);
            } else {
                assert!(
                    old_assistant < 6,
                    "retry must compact the old replies, saw {old_assistant}"
                );
            }
            assert!(
                matches!(messages.last(), Some(ModelMessage::User(goal)) if goal == "keep this goal")
            );
            assert!(attempt < 2, "context retries must stop after one");
            Err(AgentError::Tool(format!(
                "model request failed: HTTP 400: context_length_exceeded ({attempt})"
            )))
        }
    }
    let repo = DisposableRepo::new("m47-provider-context-refusal");
    let history: Vec<_> = (0..6)
        .map(|_| ModelMessage::Assistant {
            text: format!("old {}", "[x,y]".repeat(100)),
            tool_calls: Vec::new(),
        })
        .collect();
    let error = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(Refuses(Default::default()))]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "keep this goal",
        ProjectPolicy::scripted(),
        &basic_context(&repo),
        RunOptions {
            history: Some(&history),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("context_length_exceeded (1)"),
        "{error}"
    );
}

#[test]
fn oversized_protected_input_is_not_sent_to_an_adapter() {
    struct NoRequests;
    impl ModelAdapter for NoRequests {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            Some(("small".into(), Some(8192), 200))
        }
        fn infer(&self, _: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            panic!("oversized prompt reached inference");
        }
    }
    let repo = DisposableRepo::new("m47-over-budget");
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-ctx".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let error = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(NoRequests)]),
        ToolRegistry::builtins(),
    )
    .run(&"[x,y]".repeat(40_000), ProjectPolicy::scripted(), &ctx)
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("do not fit the model context window"),
        "{error}"
    );
}

fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = harness::types::scratch_root().join(format!("m47-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Under pressure from earlier history, the loop compacts before inference
/// and records the event in the trace.
#[test]
fn the_loop_compacts_under_context_pressure_and_traces_it() {
    let dir = scratch_dir("m47-read");
    std::fs::write(dir.join("big.txt"), "x".repeat(4000)).unwrap();
    let ctx = ToolContext {
        root: dir.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(dir.clone())),
        card_id: "card-ctx".to_string(),
        owner: "tester".to_string(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let policy = ProjectPolicy::scripted();

    let make_loop = || {
        let responses = vec![
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "call-1".to_string(),
                name: "read".to_string(),
                arguments: json!({"path": "big.txt"}),
            }]),
            ModelResponse::Text("done reading".to_string()),
        ];
        AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
            ToolRegistry::builtins(),
        )
    };

    // No budget: the run finishes with the tool output retained in the
    // transcript (invisible here, but the run is identical).
    let steps = make_loop()
        .run(&"read the file".to_string(), policy, &ctx)
        .unwrap();
    assert_eq!(steps.len(), 1);

    let history = ["x".repeat(4_000)]
        .into_iter()
        .chain((0..4).map(|_| "Earlier work.".into()))
        .map(|text| ModelMessage::Assistant {
            text,
            tool_calls: vec![],
        })
        .collect::<Vec<_>>();
    let traces = harness::traces::TraceStore::open_in_memory().unwrap();
    let registry = harness::sessions::SessionRegistry::open_in_memory().unwrap();
    let session = registry
        .create("tester", "fixture", "read the file")
        .unwrap();
    let streamed = std::sync::Mutex::new(Vec::new());
    let observe = |event| {
        if let harness::chat_model::ChatEvent::HarnessNotice(notice) = event {
            streamed
                .lock()
                .unwrap()
                .push(serde_json::to_value(notice).unwrap());
        }
    };
    let options = RunOptions {
        traces: Some(&traces),
        sessions: Some(&registry),
        session_id: Some(&session.id),
        context_budget: Some(1600),
        history: Some(&history),
        observer: Some(&observe),
        ..RunOptions::default()
    };
    let steps = make_loop()
        .run_with(&"read the file".to_string(), policy, &ctx, options)
        .unwrap();
    assert_eq!(steps.len(), 1);

    // The trace store recorded the compaction event.
    let sessions = traces.list().unwrap();
    assert!(!sessions.is_empty(), "a trace session was recorded");
    let trace = traces.export_jsonl(&sessions[0].id).unwrap();
    assert!(
        trace.contains("context.compacted"),
        "compaction traced: {trace}"
    );
    let transcript = registry.transcript(&session.id).unwrap();
    let notices: Vec<_> = transcript
        .iter()
        .filter(|row| row.role == "harness_notice")
        .collect();
    assert_eq!(notices.len(), 1, "{transcript:?}");
    let notice: serde_json::Value = serde_json::from_str(&notices[0].text).unwrap();
    assert_eq!(streamed.into_inner().unwrap(), [notice.clone()]);
    assert_eq!(notice["kind"], "compaction");
    let id = uuid::Uuid::parse_str(notice["id"].as_str().unwrap()).unwrap();
    assert_eq!(id.get_version_num(), 4);
    let before = notice["before_tokens"].as_u64().unwrap();
    let after = notice["after_tokens"].as_u64().unwrap();
    assert!(after < before);
    assert!(trace.contains(&format!("{before} -> {after} tokens")));
    assert!(!transcript
        .iter()
        .any(|row| row.role == "system" && row.text.starts_with("context compacted:")));
}

/// Mid-run guidance is a durable instruction: compaction must not drop the
/// appended guidance on the self-managed path, just as soft compaction never
/// drops protected user input on the managed path.
#[test]
fn self_managed_compaction_keeps_appended_guidance() {
    use harness::instructions::Instructions;
    use harness::profiles::{ContextMode, Profile, ProfileConfig};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct GuidanceModel {
        turn: AtomicUsize,
        saw_guidance: Arc<AtomicBool>,
    }
    impl ModelAdapter for GuidanceModel {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let turn = self.turn.fetch_add(1, Ordering::Relaxed);
            if turn == 0 {
                return Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "read-1".into(),
                    name: "read".into(),
                    arguments: json!({"path": "dev/data.txt"}),
                }]));
            }
            self.saw_guidance.store(
                messages.iter().any(|message| {
                    matches!(message, ModelMessage::Context { text, durable: true }
                        if text.starts_with("Repository guidance loaded after the run started:"))
                }),
                Ordering::Relaxed,
            );
            Ok(ModelResponse::Text("done".into()))
        }
    }

    let repo = DisposableRepo::new("m47-guidance-protection");
    repo.write("AGENTS.md", "root guidance");
    repo.write(
        "dev/AGENTS.md",
        &format!("nested guidance marker\n{}", "x".repeat(4_000)),
    );
    repo.write("dev/data.txt", "payload");
    let root = repo.root.canonicalize().unwrap();
    let state = DisposableRepo::new("m47-guidance-state");
    let mut instructions = Instructions::new(Some(&root), None);
    instructions.load_initial(&state.root, &[]);

    // A self-managed profile turns on the working-context path, where the
    // agent (and mechanical compaction) may edit this run's context.
    let profile = Profile {
        id: "general".into(),
        project_id: "fixture".into(),
        archived: false,
        config: ProfileConfig {
            context_mode: ContextMode::SelfManaged,
            ..ProfileConfig::default()
        },
    };
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-m47".into(),
        owner: "tester".into(),
        services: ToolServices {
            profile: Some(Arc::new(profile)),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let model = GuidanceModel {
        turn: AtomicUsize::new(0),
        saw_guidance: Arc::new(AtomicBool::new(false)),
    };
    let saw = Arc::clone(&model.saw_guidance);
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run_with_guidance(
        "read the nested data file",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            // Small enough that the appended guidance puts the request over
            // the budget and mechanical compaction runs.
            context_budget: Some(100),
            ..RunOptions::default()
        },
        Some(&mut instructions),
    )
    .expect("the run finishes");
    assert_eq!(steps.len(), 1, "one tool step");
    assert!(
        saw.load(Ordering::Relaxed),
        "compaction dropped the appended guidance"
    );
}

fn install_hub_skill(
    api: &harness::server::Api,
    project: &str,
    root: &std::path::Path,
    name: &str,
    body: &str,
) {
    let dir = root.join(format!("skill-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Fixture skill {name}\n---\n{body}\n"),
    )
    .unwrap();
    let hub = format!("/api/projects/{project}/skills-hub");
    let (st, text) = api.handle(
        "POST",
        &format!("{hub}/sources"),
        &json!({"kind": "local", "location": dir}).to_string(),
    );
    assert_eq!(st, 201, "{text}");
    let source: serde_json::Value = serde_json::from_str(&text).unwrap();
    let (st, text) = api.handle(
        "POST",
        &format!("{hub}/sources/{}/refresh", source["id"].as_str().unwrap()),
        "{}",
    );
    assert_eq!(st, 200, "{text}");
    let (st, text) = api.handle("GET", &hub, "");
    assert_eq!(st, 200, "{text}");
    let list: serde_json::Value = serde_json::from_str(&text).unwrap();
    let entry = list["catalogue"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap();
    let cat = format!("{hub}/catalogue/{}", entry["id"].as_str().unwrap());
    let (st, text) = api.handle(
        "POST",
        &format!("{cat}/preview"),
        &json!({"profile_id": "general"}).to_string(),
    );
    assert_eq!(st, 200, "{text}");
    let preview: serde_json::Value = serde_json::from_str(&text).unwrap();
    let (st, text) = api.handle(
        "POST",
        &format!("{cat}/install"),
        &json!({
            "profile_id": "general",
            "review": preview["review"],
            "approve_warnings": true
        })
        .to_string(),
    );
    assert_eq!(st, 201, "{text}");
}

#[test]
fn working_context_near_budget_does_not_thrash_compaction_every_turn() {
    use harness::controller::Controller;
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use harness::server::Api;
    use std::sync::Mutex;

    let repo = DisposableRepo::new("m47-wc-no-thrash");
    repo.write("data.txt", "ok\n");
    let dir = Controller::scratch("m47-wc-no-thrash");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();

    let api = Api::new(controller.clone());
    // Install one managed skill (which is not shed at soft adapter_budget).
    let skill_body = format!("Keep this workflow.\n{}", "k".repeat(3_500));
    install_hub_skill(&api, &project, &controller.dir, "nearbudget", &skill_body);

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let mut provider = controller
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
    // adapter_budget = 28_000 * 3 / 4 = 21_000; hard_budget = 28_000 - 4_096 = 23_904.
    provider
        .context_windows
        .insert("claude-sonnet-4-6".into(), 28_000);
    controller.providers.upsert(&provider).unwrap();

    let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let sink = seen.clone();
    let replies = vec![
        json!({
            "content": [
                {"type": "thinking", "thinking": "turn 1 thought", "signature": "sig-wc-1"},
                {"type": "tool_use", "id": "t1", "name": "read", "input": {"path": "data.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        json!({
            "content": [
                {"type": "thinking", "thinking": "turn 2 thought", "signature": "sig-wc-2"},
                {"type": "tool_use", "id": "t2", "name": "read", "input": {"path": "data.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        json!({
            "content": [
                {"type": "thinking", "thinking": "turn 3 thought", "signature": "sig-wc-3"},
                {"type": "tool_use", "id": "t3", "name": "read", "input": {"path": "data.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        json!({
            "content": [{"type": "text", "text": "done"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
    ];
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut req) = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
            else {
                return;
            };
            let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
            sink.lock().unwrap().push(body);
            req.respond(tiny_http::Response::from_string(reply.to_string()))
                .unwrap();
        }
    });

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/projects/{project}/profiles/general/harness"),
        r#"{"context_mode":"self_managed","turn_meter":false}"#,
    );
    assert_eq!(status, 200, "{body}");

    let session = controller
        .sessions
        .create("orchestrator", &project, "near budget")
        .unwrap();
    // Push non-CONTEXT protected content + skill above adapter_budget (21_000)
    // while keeping non-CONTEXT + skill below hard_budget (23_904).
    let goal = format!("Use $nearbudget and read data.txt\n{}", "g".repeat(2_000));
    let reply = controller
        .chat(&project, Some(&session.id), &goal, None, None)
        .unwrap();
    assert_eq!(reply.text, "done", "{:?}", reply.error);

    let transcript = controller.sessions.transcript(&session.id).unwrap();
    let compactions = transcript
        .iter()
        .filter(|row| row.role == "harness_notice" && row.text.contains("\"compaction\""))
        .count();
    assert!(
        compactions <= 1,
        "working context must not thrash compaction every turn (saw {compactions} compactions)"
    );
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 4);
    // On the final turn, sig-wc-3 (and sig-wc-2) must survive when compact_to
    // returned None instead of needlessly marking entries bare.
    let final_msgs = requests[3]["messages"].to_string();
    assert!(
        final_msgs.contains("sig-wc-2") && final_msgs.contains("sig-wc-3"),
        "no-op compaction must not strip thinking signatures: {final_msgs}"
    );
}

#[test]
fn working_context_restore_marks_later_entries_bare() {
    use harness::controller::Controller;
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use harness::server::Api;
    use std::sync::Mutex;

    let repo = DisposableRepo::new("m47-wc-restore-bare");
    repo.write("a.txt", &"hello world ".repeat(80));
    repo.write("b.txt", "second file\n");
    let dir = Controller::scratch("m47-wc-restore-bare");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let sink = seen.clone();
    // Sequence:
    // 0: call read a.txt (entry 3 -> will be dropped then restored)
    // 1: drop entry 3
    // 2: call read b.txt (entry 5 -> freshly appended AFTER drop, so bare == false)
    // 3: restore entry 3 (must mark later entry 5 bare == true!)
    // 4: final answer (must NOT replay sig-after-drop!)
    let replies = vec![
        json!({
            "content": [
                {"type": "thinking", "thinking": "t1", "signature": "sig-t1"},
                {"type": "tool_use", "id": "t1", "name": "read", "input": {"path": "a.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        json!({
            "content": [
                {"type": "thinking", "thinking": "drop", "signature": "sig-drop"},
                {"type": "tool_use", "id": "t2", "name": "context_edit", "input": {"id": 3, "action": "drop"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        json!({
            "content": [
                {"type": "thinking", "thinking": "after drop", "signature": "sig-after-drop"},
                {"type": "tool_use", "id": "t3", "name": "read", "input": {"path": "b.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        json!({
            "content": [
                {"type": "thinking", "thinking": "restore", "signature": "sig-restore"},
                {"type": "tool_use", "id": "t4", "name": "context_edit", "input": {"id": 3, "action": "restore"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        json!({
            "content": [{"type": "text", "text": "done"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
    ];
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut req) = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
            else {
                return;
            };
            let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
            sink.lock().unwrap().push(body);
            req.respond(tiny_http::Response::from_string(reply.to_string()))
                .unwrap();
        }
    });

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
    assert_eq!(requests.len(), 5);
    assert!(
        requests[3]["messages"]
            .to_string()
            .contains("sig-after-drop"),
        "sig-after-drop should replay before restore: {}",
        requests[3]["messages"]
    );
    let final_msgs = requests[4]["messages"].to_string();
    assert!(
        !final_msgs.contains("sig-after-drop") && !final_msgs.contains("sig-restore"),
        "restoring an earlier entry must mark later entries bare: {final_msgs}"
    );
}

#[test]
fn soft_compaction_preserves_assistant_role_and_evicts_internal_nudges() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct Model {
        turn: AtomicUsize,
        seen: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
        budget: AtomicUsize,
    }
    impl ModelAdapter for Model {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn context_budget(&self) -> Option<usize> {
            Some(self.budget.load(Ordering::Relaxed))
        }
        fn take_reply(&self) -> Option<harness::agent::Reply> {
            Some(harness::agent::Reply {
                stop: if self.turn.load(Ordering::Relaxed) == 1 {
                    harness::agent::StopKind::Empty
                } else {
                    harness::agent::StopKind::Final
                },
                ..Default::default()
            })
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            self.seen.lock().unwrap().push(messages.to_vec());
            let turn = self.turn.fetch_add(1, Ordering::Relaxed);
            match turn {
                0 => Ok(ModelResponse::Text(String::new())), // triggers internal NUDGE
                1 => {
                    // Now tighten the budget so soft compaction runs after we
                    // advance past the nudge with tool turns.
                    Ok(ModelResponse::ToolCalls(vec![ToolCall {
                        id: "c1".into(),
                        name: "read".into(),
                        arguments: json!({"path": "small.txt"}),
                    }]))
                }
                2 => Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "c2".into(),
                    name: "read".into(),
                    arguments: json!({"path": "small.txt"}),
                }])),
                3 => {
                    self.budget.store(2_000, Ordering::Relaxed);
                    Ok(ModelResponse::ToolCalls(vec![ToolCall {
                        id: "c3".into(),
                        name: "read".into(),
                        arguments: json!({"path": "small.txt"}),
                    }]))
                }
                _ => Ok(ModelResponse::Text("done".into())),
            }
        }
    }

    let repo = DisposableRepo::new("m47-preserve-role-evict-nudge");
    repo.write("small.txt", "ok");
    let history = vec![
        ModelMessage::User("old chat question from earlier turn".into()),
        ModelMessage::Assistant {
            text: format!("early assistant {}", "a".repeat(3_000)),
            tool_calls: Vec::new(),
        },
        ModelMessage::Assistant {
            text: "kept assistant one".into(),
            tool_calls: Vec::new(),
        },
        ModelMessage::Assistant {
            text: "kept assistant two".into(),
            tool_calls: Vec::new(),
        },
        ModelMessage::Assistant {
            text: "kept assistant three".into(),
            tool_calls: Vec::new(),
        },
    ];
    let seen = Arc::new(Mutex::new(Vec::new()));
    let model = Model {
        turn: AtomicUsize::new(0),
        seen: seen.clone(),
        budget: AtomicUsize::new(50_000),
    };
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(model)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "current operator goal",
        ProjectPolicy::scripted(),
        &basic_context(&repo),
        RunOptions {
            history: Some(&history),
            ..RunOptions::default()
        },
    )
    .unwrap();

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 5);
    let after = &requests[4];
    assert!(
        !after.iter().any(|m| matches!(
            m,
            ModelMessage::User(t) if t == "old chat question from earlier turn"
        )),
        "old chat user turn must not stay protected forever: {after:?}"
    );
    assert!(
        !after.iter().any(|m| matches!(
            m,
            ModelMessage::User(t) if t.contains("Your reply had no tool call")
        )),
        "internal harness nudge must not stay protected forever: {after:?}"
    );
    assert!(
        after.iter().any(|m| matches!(
            m,
            ModelMessage::Assistant { text, .. } if text.starts_with("[tool call] read")
        )),
        "kept assistant message must preserve Assistant role: {after:?}"
    );
    assert!(
        !after.iter().any(|m| matches!(
            m,
            ModelMessage::User(t) if t.starts_with("[tool call] read")
        )),
        "kept assistant message must not be converted to User: {after:?}"
    );
}

#[test]
fn retry_context_shrinks_tools_even_after_tiny_soft_drop_and_bounds_skills_hub() {
    use harness::controller::Controller;
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    // Part A: tiny soft drop during retry_context must still trigger EMERGENCY_TOOL_BYTES shrink.
    struct TinyDropRetry {
        attempt: AtomicUsize,
        seen: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
    }
    impl ModelAdapter for TinyDropRetry {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
            Some(("unknown".into(), None, 0))
        }
        fn context_budget(&self) -> Option<usize> {
            Some(96_000)
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            self.seen.lock().unwrap().push(messages.to_vec());
            let attempt = self.attempt.fetch_add(1, Ordering::Relaxed);
            if attempt == 0 {
                return Err(AgentError::Tool(
                    "model request failed: HTTP 400: context_length_exceeded".into(),
                ));
            }
            Ok(ModelResponse::Text("recovered".into()))
        }
    }

    let repo = DisposableRepo::new("m47-retry-tiny-drop");
    let mut history = vec![ModelMessage::Assistant {
        text: "tiny".into(),
        tool_calls: Vec::new(),
    }];
    for i in 0..4 {
        history.push(ModelMessage::ToolResult {
            id: format!("t-{i}"),
            output: format!("tool-{i}\n{}", "x".repeat(12_000)),
        });
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(TinyDropRetry {
            attempt: AtomicUsize::new(0),
            seen: seen.clone(),
        })]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "keep goal",
        ProjectPolicy::scripted(),
        &basic_context(&repo),
        RunOptions {
            history: Some(&history),
            ..RunOptions::default()
        },
    )
    .unwrap();
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for msg in &requests[1] {
        if let ModelMessage::User(text) = msg {
            if let Some(body) = text.strip_prefix("[tool result] ") {
                assert!(
                    body.len() <= 4 * 1024,
                    "expected EMERGENCY_TOOL_BYTES shrink after tiny soft drop, got {} bytes",
                    body.len()
                );
            }
        }
    }

    // Part B: skills_hub skills are shed when they would exceed hard_budget.
    let dir = Controller::scratch("m47-skills-budget");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let api = harness::server::Api::new(controller.clone());
    for (name, ch) in [("skillone", "a"), ("skilltwo", "b")] {
        install_hub_skill(&api, &project, &controller.dir, name, &ch.repeat(8_000));
    }
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let mut provider = controller
        .providers
        .create_with_protocol(
            "mock-small",
            ProviderKind::Local,
            "small-model",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    // hard_budget = 28_000 - 4_096 = 23_904 (fits one 8k dense skill + base, not two).
    provider
        .context_windows
        .insert("small-model".into(), 28_000);
    controller.providers.upsert(&provider).unwrap();
    let captured = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let sink = captured.clone();
    std::thread::spawn(move || {
        if let Ok(Some(mut req)) = server.recv_timeout(std::time::Duration::from_secs(60)) {
            let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
            sink.lock().unwrap().push(body);
            let _ = req.respond(tiny_http::Response::from_string(
                json!({"choices":[{"message":{"content":"ok"}}]}).to_string(),
            ));
        }
    });
    let reply = controller
        .chat(&project, None, "Run $skillone and $skilltwo", None, None)
        .unwrap();
    assert_eq!(reply.text, "ok", "{:?}", reply.error);
    let body = captured.lock().unwrap();
    assert_eq!(body.len(), 1);
    let sent = body[0]["messages"].to_string();
    assert!(
        !(sent.contains(&"a".repeat(100)) && sent.contains(&"b".repeat(100))),
        "skills_hub skills exceeding hard_budget must be shed"
    );
}

#[test]
fn message_tokens_counts_anthropic_thinking_gemini_thought_and_reasoning_details() {
    use harness::agent::Reply;
    use harness::chat_tools::message_tokens;
    use harness::compaction::estimate_tokens;

    let empty = message_tokens(&ModelMessage::Reply(Box::new(Reply::default())));
    assert_eq!(empty, 0);

    let anthropic = message_tokens(&ModelMessage::Reply(Box::new(Reply {
        items: vec![json!({
            "type": "thinking",
            "thinking": "deep reasoning step ".repeat(20),
            "signature": "sig"
        })],
        ..Default::default()
    })));
    assert!(
        anthropic > 50,
        "expected Anthropic thinking tokens, got {anthropic}"
    );

    let gemini_thought = message_tokens(&ModelMessage::Reply(Box::new(Reply {
        items: vec![json!({
            "text": "gemini secret thought ".repeat(20),
            "thought": true,
            "thoughtSignature": "s"
        })],
        ..Default::default()
    })));
    assert!(
        gemini_thought > 50,
        "expected Gemini thought text tokens, got {gemini_thought}"
    );

    let gemini_plain = message_tokens(&ModelMessage::Reply(Box::new(Reply {
        items: vec![json!({
            "text": "normal assistant output ".repeat(20)
        })],
        ..Default::default()
    })));
    assert_eq!(
        gemini_plain, 0,
        "non-thought Gemini text must not be double-counted"
    );

    let reasoning_details = message_tokens(&ModelMessage::Reply(Box::new(Reply {
        items: vec![json!({
            "reasoning_details": [{"type": "reasoning.text", "text": "detailed chain ".repeat(20)}]
        })],
        ..Default::default()
    })));
    assert!(
        reasoning_details > 50,
        "expected reasoning_details tokens, got {reasoning_details}"
    );

    let cjk = "你好世界测试文本";
    assert!(
        estimate_tokens(cjk) >= cjk.chars().count(),
        "non-ASCII estimate_tokens must account for char count: {}",
        estimate_tokens(cjk)
    );
}

#[test]
fn two_compactions_keep_surviving_unprotected_user_as_user() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct Model {
        turn: AtomicUsize,
        seen: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
    }
    impl ModelAdapter for Model {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn context_budget(&self) -> Option<usize> {
            Some(1_500)
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            self.seen.lock().unwrap().push(messages.to_vec());
            let turn = self.turn.fetch_add(1, Ordering::Relaxed);
            match turn {
                0 => Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: json!({"path": "big.txt"}),
                }])),
                _ => Ok(ModelResponse::Text("done".into())),
            }
        }
    }

    let repo = DisposableRepo::new("m47-two-compactions-user");
    repo.write("big.txt", &"z".repeat(1_800));
    // First 3 assistants are dropped on compaction #1; the unprotected old user
    // turn sits inside the last 4 unprotected messages so it survives compaction
    // #1 and stays inside the last 4 unprotected messages on compaction #2.
    let history = vec![
        ModelMessage::Assistant {
            text: format!("drop-0 {}", "a".repeat(800)),
            tool_calls: Vec::new(),
        },
        ModelMessage::Assistant {
            text: format!("drop-1 {}", "b".repeat(800)),
            tool_calls: Vec::new(),
        },
        ModelMessage::Assistant {
            text: format!("drop-2 {}", "c".repeat(800)),
            tool_calls: Vec::new(),
        },
        ModelMessage::User("surviving old user".into()),
        ModelMessage::Assistant {
            text: "recent reply".into(),
            tool_calls: Vec::new(),
        },
    ];
    let seen = Arc::new(Mutex::new(Vec::new()));
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(Model {
            turn: AtomicUsize::new(0),
            seen: seen.clone(),
        })]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "keep goal",
        ProjectPolicy::scripted(),
        &basic_context(&repo),
        RunOptions {
            history: Some(&history),
            ..RunOptions::default()
        },
    )
    .unwrap();

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for (i, req) in requests.iter().enumerate() {
        assert!(
            req.iter()
                .any(|m| matches!(m, ModelMessage::User(t) if t == "surviving old user")),
            "request {i} must keep surviving unprotected User as User: {req:?}"
        );
        assert!(
            !req.iter().any(|m| matches!(
                m,
                ModelMessage::Assistant { text, .. } if text == "surviving old user"
            )),
            "request {i} flipped surviving unprotected User to Assistant: {req:?}"
        );
    }
}

#[test]
fn working_context_frees_stale_turns_before_shedding_skills_and_does_not_duplicate() {
    use harness::controller::Controller;
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use harness::server::Api;
    use std::sync::Mutex;

    let repo = DisposableRepo::new("m47-wc-defer-shed");
    repo.write("big.txt", &"x".repeat(2_500));
    repo.write("small.txt", &"s".repeat(2_500));
    let dir = Controller::scratch("m47-wc-defer-shed");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();

    let api = Api::new(controller.clone());
    let skill_body = format!("KEEPME_UNIQUE_MARKER\n{}", "k".repeat(5_000));
    install_hub_skill(&api, &project, &controller.dir, "keepme", &skill_body);

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let mut provider = controller
        .providers
        .create_with_protocol(
            "mock-openai",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    // adapter_budget = 28_000 * 3 / 4 = 21_000; hard_budget = 28_000 - 4_096 = 23_904.
    // base (~16.2k) + keepme (5k) = ~21.2k <= 23_904.
    // turn 1 adds big.txt (~2.5k) -> ~23.7k <= 23_904.
    // turn 2 adds small.txt (~0.5k) -> ~24.2k > 23_904; dropping stale big.txt leaves ~21.7k <= 23_904.
    provider.context_windows.insert("model-x".into(), 28_000);
    controller.providers.upsert(&provider).unwrap();

    let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let sink = seen.clone();
    let replies = vec![
        json!({"choices":[{"message":{"role":"assistant","tool_calls":[
            {"id":"c1","type":"function","function":{"name":"read","arguments":json!({"path":"big.txt"}).to_string()}}
        ]}}]}),
        json!({"choices":[{"message":{"role":"assistant","tool_calls":[
            {"id":"c2","type":"function","function":{"name":"read","arguments":json!({"path":"small.txt"}).to_string()}}
        ]}}]}),
        json!({"choices":[{"message":{"role":"assistant","content":"done"}}]}),
    ];
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut req) = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
            else {
                return;
            };
            let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
            sink.lock().unwrap().push(body);
            req.respond(tiny_http::Response::from_string(reply.to_string()))
                .unwrap();
        }
    });

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/projects/{project}/profiles/general/harness"),
        r#"{"context_mode":"self_managed","turn_meter":false}"#,
    );
    assert_eq!(status, 200, "{body}");

    let reply = controller
        .chat(
            &project,
            None,
            "Use $keepme and read both files",
            None,
            None,
        )
        .unwrap();
    assert_eq!(reply.text, "done", "{:?}", reply.error);

    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let final_msgs = requests[2]["messages"].to_string();
    assert_eq!(
        final_msgs.matches("KEEPME_UNIQUE_MARKER").count(),
        1,
        "skill must survive after stale big.txt is freed and appear exactly once"
    );
    assert!(
        !final_msgs.contains(&"x".repeat(200)),
        "stale big.txt turn must be dropped to keep the skill"
    );
}
