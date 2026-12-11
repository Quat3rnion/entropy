//! The P0 reliability seams are consumed by the agent loop.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::effect::{effect_key, EffectLedger};
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::lifecycle::{Lifecycle, RunState, TerminalKind};
use harness::tools::{arg_str, args, ToolContext, ToolRegistry};
use harness::workspace::Workspace;
use std::sync::Arc;

fn context<'a>(repo: &'a DisposableRepo) -> ToolContext<'a> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: Default::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn read_call() -> ModelResponse {
    ModelResponse::ToolCalls(vec![ToolCall {
        id: "c1".to_string(),
        name: "read".to_string(),
        arguments: args(&[("path", arg_str("app.rs"))]),
    }])
}

#[test]
fn duplicate_tool_effects_are_not_replayed() {
    let repo = DisposableRepo::new("m10-int-effect");
    let ctx = context(&repo);
    let effects = EffectLedger::open_in_memory().unwrap();
    let responses = vec![read_call(), read_call(), ModelResponse::Text("done".into())];
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run_with(
            "read twice",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                effects: Some(&effects),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(steps[0].result.output.contains("pub fn add"));
    assert!(steps[1].result.output.contains("not replayed"));
}

#[test]
fn a_pending_effect_from_a_crashed_attempt_is_not_replayed() {
    let repo = DisposableRepo::new("m10-int-effect-pending");
    let ctx = context(&repo);
    let effects = EffectLedger::open_in_memory().unwrap();
    // A crashed attempt reserved this exact effect key and never recorded
    // an outcome. The resumed run below uses the same session and attempt
    // identity, so the ledger finds the Pending record at dispatch time.
    let arguments = args(&[("path", arg_str("app.rs"))]);
    let key = effect_key(&[
        "ephemeral",
        "attempt-resumed",
        "read",
        &arguments.to_string(),
    ]);
    effects.begin(&key, "attempt-crashed").unwrap();
    let responses = vec![
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "c1".to_string(),
            name: "read".to_string(),
            arguments,
        }]),
        ModelResponse::Text("done".into()),
    ];
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run_with(
            "read the file",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                effects: Some(&effects),
                card_attempt: Some("attempt-resumed"),
                ..RunOptions::default()
            },
        )
        .unwrap();
    // The resumed attempt must not dispatch the effect again: the model
    // receives the unknown-effect refusal, not the file content.
    assert!(!steps[0].result.output.contains("pub fn add"));
    assert!(steps[0].result.output.contains("unknown"));
    assert!(steps[0].result.output.contains("operator must reconcile"));
}

#[test]
fn worker_run_gets_heartbeats_and_a_terminal_handoff() {
    let repo = DisposableRepo::new("m10-int-lifecycle");
    let ctx = context(&repo);
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start("card-1", "attempt-1", "coder").unwrap();

    let responses = vec![read_call(), ModelResponse::Text("done".into())];
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
        ToolRegistry::builtins(),
    );
    loop_
        .run_with(
            "read",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                lifecycle: Some(&lifecycle),
                run_id: Some(&run.id),
                ..RunOptions::default()
            },
        )
        .unwrap();
    let closed = lifecycle.get(&run.id).unwrap().unwrap();
    assert_eq!(closed.state, RunState::Terminated);
    assert_eq!(closed.terminal, Some(TerminalKind::Completed));
    assert_eq!(lifecycle.heartbeats(&run.id).unwrap().len(), 1);
}

#[test]
fn failed_run_hands_off_as_blocked() {
    let repo = DisposableRepo::new("m10-int-fail");
    let ctx = context(&repo);
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start("card-2", "attempt-2", "coder").unwrap();
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![]))]),
        ToolRegistry::builtins(),
    );
    assert!(loop_
        .run_with(
            "fail",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                lifecycle: Some(&lifecycle),
                run_id: Some(&run.id),
                ..RunOptions::default()
            },
        )
        .is_err());
    let closed = lifecycle.get(&run.id).unwrap().unwrap();
    assert_eq!(closed.terminal, Some(TerminalKind::Blocked));
}
