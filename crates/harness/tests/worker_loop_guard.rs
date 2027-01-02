//! Loop guard: a card worker that repeats the same tool call with identical
//! arguments and no workspace change in between gets a one-time nudge in the
//! tool result. The nudge is guidance, not a hard stop: the run continues and
//! the turn meter is untouched.

use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, RunOptions, ToolCall,
};
use harness::fixture::DisposableRepo;
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// A distinctive fragment of the loop-guard nudge.
const NUDGE: &str = "This call repeated with the same arguments and no file changed";

fn context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-guard".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    }
}

/// A worker script: one scripted tool call per turn, then an answer. Every
/// tool result the script receives is checked for the nudge.
struct Script {
    turn: AtomicUsize,
    nudges: Arc<AtomicUsize>,
    calls: Vec<ToolCall>,
}

impl ModelAdapter for Script {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }
    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        if let Some(ModelMessage::ToolResult { output, .. }) = messages.last() {
            if output.contains(NUDGE) {
                self.nudges.fetch_add(1, Ordering::Relaxed);
            }
        }
        let turn = self.turn.fetch_add(1, Ordering::Relaxed);
        match self.calls.get(turn) {
            Some(call) => Ok(ModelResponse::ToolCalls(vec![call.clone()])),
            None => Ok(ModelResponse::Text("done".into())),
        }
    }
}

fn read_call(id: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments: json!({"path": "loop.txt"}),
    }
}

#[test]
fn unchanged_shell_inspections_stop_after_a_chance_to_recover() {
    let repo = DisposableRepo::new("loop-guard-shell");
    repo.write("loop.txt", "stable content\n");
    let script = Script {
        turn: AtomicUsize::new(0),
        nudges: Arc::new(AtomicUsize::new(0)),
        calls: (0..10)
            .map(|i| ToolCall {
                id: format!("inspect-{i}"),
                name: "managed_shell".into(),
                arguments: json!({"command":"sed -n '1,2p' loop.txt"}),
            })
            .collect(),
    };
    let result = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(script)]),
        ToolRegistry::builtins(),
    )
    .run(
        "inspect the file",
        ProjectPolicy::scripted(),
        &context(&repo),
    );
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("identical inspections"));
}

#[test]
fn repeated_shell_inspection_survives_intervening_read_windows() {
    let repo = DisposableRepo::new("loop-guard-alternating");
    repo.write("loop.txt", "alpha\nbeta\ngamma\ndelta\n");
    let nudges = Arc::new(AtomicUsize::new(0));
    let script = Script {
        turn: AtomicUsize::new(0),
        nudges: nudges.clone(),
        calls: (0..4)
            .flat_map(|i| {
                [
                    ToolCall {
                        id: format!("shell-{i}"),
                        name: "managed_shell".into(),
                        arguments: json!({"command":"sed -n '1,2p' loop.txt"}),
                    },
                    ToolCall {
                        id: format!("read-{i}"),
                        name: "read".into(),
                        arguments: json!({"path":"loop.txt","offset":i,"limit":1}),
                    },
                ]
            })
            .collect(),
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(script)]),
        ToolRegistry::builtins(),
    )
    .run(
        "inspect the file",
        ProjectPolicy::scripted(),
        &context(&repo),
    )
    .unwrap();
    assert_eq!(steps.len(), 8);
    assert!(steps[0].result.output.contains("alpha"));
    assert_eq!(nudges.load(Ordering::Relaxed), 1);
}

#[test]
fn a_length_stop_continues_the_worker_without_executing_partial_calls() {
    use harness::chat_tools::ProviderAdapter;
    use harness::controller::Controller;
    use harness::provider_config::{AuthSource, ProviderKind};
    use serde_json::Value;
    let repo = DisposableRepo::new("worker-output-limit");
    repo.write("loop.txt", "alpha\n");
    let c = Controller::open_fixture(&Controller::scratch("worker-output"), 1).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let mut provider = c
        .providers
        .create(
            "fixture",
            ProviderKind::Local,
            "worker",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
        )
        .unwrap();
    provider.context_windows.insert("worker".into(), 524288);
    let adapter = ProviderAdapter::new(provider, None, vec![], None);
    let worker = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::builtins(),
    );
    let edit = |id: &str, new: &str| {
        json!({"id":id,"type":"function","function":{
            "name":"attributed_edit","arguments":json!({"path":"loop.txt","old_string":"alpha","new_string":new}).to_string()
        }})
    };
    let requests = std::thread::scope(|scope| {
        let model = scope.spawn(|| {
            let mut seen = Vec::new();
            for choice in [
                json!({"finish_reason":"length","message":{"content":"Step 3 ("}}),
                json!({"finish_reason":"length","message":{"tool_calls":[edit("discard","wrong")]}}),
                json!({"finish_reason":"tool_calls","message":{"tool_calls":[edit("apply","omega")]}}),
                json!({"finish_reason":"stop","message":{"content":"Done."}}),
            ] {
                let Some(mut req) = server.recv_timeout(std::time::Duration::from_secs(60)).unwrap() else {break};
                seen.push(serde_json::from_reader::<_,Value>(req.as_reader()).unwrap());
                req.respond(tiny_http::Response::from_string(json!({"choices":[choice]}).to_string())).unwrap();
            }
            seen
        });
        let steps = worker
            .run_with(
                "Change alpha to omega",
                ProjectPolicy::local(),
                &context(&repo),
                RunOptions {
                    usage_kind: harness::usage::UsageKind::Card,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            steps.len(),
            1,
            "a partial response is not a completed worker run"
        );
        model.join().unwrap()
    });
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0]["max_tokens"], 65536);
    // One cutoff raises the limit one time.
    assert_eq!(requests[1]["max_tokens"], 131072);
    assert_eq!(requests[2]["max_tokens"], 131072);
    assert_eq!(requests[0]["messages"][0], requests[1]["messages"][0]);
    assert!(requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["role"] == "assistant" && m["content"] == "Step 3 ("));
    assert!(!requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["tool_calls"].is_array()));
    assert_eq!(repo.read("loop.txt"), "omega\n");
}

#[test]
fn repeated_reasoning_only_cutoffs_do_not_finish_or_spin() {
    let repo = DisposableRepo::new("worker-output-no-progress");
    let script =
        harness::agent::ScriptedModel::new(vec![ModelResponse::Truncated(String::new()); 3]);
    let result = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(script)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "Edit the fixture",
        ProjectPolicy::scripted(),
        &context(&repo),
        RunOptions {
            usage_kind: harness::usage::UsageKind::Card,
            ..Default::default()
        },
    );
    assert!(matches!(result, Err(AgentError::Tool(reason)) if reason.contains("output limit")));
}

/// Five identical reads with no edit in between: the third result carries the
/// nudge exactly once, and the run still finishes all five turns.
#[test]
fn a_worker_that_repeats_an_identical_call_gets_the_nudge_once() {
    let repo = DisposableRepo::new("loop-guard-repeat");
    std::fs::write(repo.root.join("loop.txt"), "stable content\n").unwrap();
    let nudges = Arc::new(AtomicUsize::new(0));
    let script = Script {
        turn: AtomicUsize::new(0),
        nudges: nudges.clone(),
        calls: (0..5)
            .map(|turn| read_call(&format!("read-{turn}")))
            .collect(),
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(script)]),
        ToolRegistry::builtins(),
    )
    .run("read the file", ProjectPolicy::scripted(), &context(&repo))
    .expect("the nudge guides the worker; it does not stop the run");
    assert_eq!(
        nudges.load(Ordering::Relaxed),
        1,
        "the nudge fires exactly once per run of identical calls"
    );
    assert_eq!(steps.len(), 5, "the nudge counts as a normal turn");
}

/// An edit between two identical reads breaks the run of identical calls:
/// no nudge.
#[test]
fn an_edit_between_identical_calls_prevents_the_nudge() {
    let repo = DisposableRepo::new("loop-guard-edit");
    std::fs::write(repo.root.join("loop.txt"), "alpha\nbeta\n").unwrap();
    let nudges = Arc::new(AtomicUsize::new(0));
    let script = Script {
        turn: AtomicUsize::new(0),
        nudges: nudges.clone(),
        calls: vec![
            read_call("read-1"),
            ToolCall {
                id: "edit-1".into(),
                name: "attributed_edit".into(),
                arguments: json!({
                    "path": "loop.txt",
                    "old_string": "alpha",
                    "new_string": "omega"
                }),
            },
            read_call("read-2"),
        ],
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(script)]),
        ToolRegistry::builtins(),
    )
    .run("read the file", ProjectPolicy::scripted(), &context(&repo))
    .unwrap();
    assert_eq!(
        nudges.load(Ordering::Relaxed),
        0,
        "a workspace edit resets the guard"
    );
    assert_eq!(steps.len(), 3);
}

/// The same attributed_edit three times: the first edit changes the workspace,
/// so the repeats are not "no file changed" and the guard stays quiet. The
/// later repeats fail as recoverable edit errors and still reach the model.
#[test]
fn a_repeated_successful_edit_is_not_nudged() {
    let repo = DisposableRepo::new("loop-guard-edit-repeat");
    std::fs::write(repo.root.join("loop.txt"), "alpha\nbeta\n").unwrap();
    let nudges = Arc::new(AtomicUsize::new(0));
    let edit = |id: &str| ToolCall {
        id: id.into(),
        name: "attributed_edit".into(),
        arguments: json!({
            "path": "loop.txt",
            "old_string": "alpha",
            "new_string": "omega"
        }),
    };
    let script = Script {
        turn: AtomicUsize::new(0),
        nudges: nudges.clone(),
        calls: vec![edit("edit-1"), edit("edit-2"), edit("edit-3")],
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(script)]),
        ToolRegistry::builtins(),
    )
    .run("edit the file", ProjectPolicy::scripted(), &context(&repo))
    .unwrap();
    assert_eq!(
        nudges.load(Ordering::Relaxed),
        0,
        "the applied edit resets the guard"
    );
    assert_eq!(steps.len(), 3);
}

/// Repeating an identical 2-read parallel batch 8 times triggers the repeat
/// nudge on batch 3, redirects inspections starting at batch 6, and stops at 8.
#[test]
fn parallel_read_batches_trigger_repeat_and_inspection_guards() {
    struct BatchScript {
        turn: AtomicUsize,
        seen: Arc<std::sync::Mutex<Vec<Vec<(String, String)>>>>,
    }
    impl ModelAdapter for BatchScript {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            let batch_results: Vec<(String, String)> = messages
                .iter()
                .rev()
                .take_while(|m| matches!(m, ModelMessage::ToolResult { .. }))
                .filter_map(|m| match m {
                    ModelMessage::ToolResult { id, output } => Some((id.clone(), output.clone())),
                    _ => None,
                })
                .collect();
            if !batch_results.is_empty() {
                self.seen.lock().unwrap().push(batch_results);
            }
            let turn = self.turn.fetch_add(1, Ordering::Relaxed);
            if turn < 10 {
                Ok(ModelResponse::ToolCalls(vec![
                    ToolCall {
                        id: format!("a-{turn}"),
                        name: "read".into(),
                        arguments: json!({"path": "a.txt"}),
                    },
                    ToolCall {
                        id: format!("b-{turn}"),
                        name: "read".into(),
                        arguments: json!({"path": "b.txt"}),
                    },
                ]))
            } else {
                Ok(ModelResponse::Text("done".into()))
            }
        }
    }

    let repo = DisposableRepo::new("loop-guard-parallel");
    repo.write("a.txt", "alpha\n");
    repo.write("b.txt", "beta\n");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let script = BatchScript {
        turn: AtomicUsize::new(0),
        seen: seen.clone(),
    };
    let result = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(script)]),
        ToolRegistry::builtins(),
    )
    .run(
        "inspect both files",
        ProjectPolicy::scripted(),
        &context(&repo),
    );
    let err = result.expect_err("batch 8 must stop on identical inspections");
    assert!(
        err.to_string().contains("identical inspections"),
        "unexpected error: {err}"
    );
    let batches = seen.lock().unwrap();
    assert_eq!(
        batches.len(),
        7,
        "should stop before sending batch 9 (after batch 8 ran)"
    );
    assert!(
        batches[0].iter().all(|(_, out)| !out.contains(NUDGE)),
        "batch 1 must not nudge"
    );
    assert!(
        batches[1].iter().all(|(_, out)| !out.contains(NUDGE)),
        "batch 2 must not nudge"
    );
    assert!(
        batches[2].iter().all(|(_, out)| out.contains(NUDGE)),
        "batch 3 must carry repeat nudge: {:?}",
        batches[2]
    );
    assert!(
        batches[4]
            .iter()
            .all(|(_, out)| !out.contains("Duplicate inspection omitted")),
        "batch 5 must not redirect yet: {:?}",
        batches[4]
    );
    assert!(
        batches[5]
            .iter()
            .all(|(_, out)| out.contains("Duplicate inspection omitted")),
        "batch 6 must redirect duplicate inspection: {:?}",
        batches[5]
    );
}
