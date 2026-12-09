//! Loop guard: a card worker that repeats the same tool call with identical
//! arguments and no workspace change in between gets a one-time nudge in the
//! tool result. The nudge is guidance, not a hard stop: the run continues and
//! the turn meter is untouched.

use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, ToolCall,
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
