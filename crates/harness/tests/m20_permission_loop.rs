//! Tool permissions are enforced inside the agent loop.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::tool_permissions::{PermissionSet, PermissionStore, ToolPermission};
use harness::tools::{arg_str, args, ToolContext, ToolRegistry};
use std::sync::Arc;

fn context<'a>(repo: &'a DisposableRepo) -> ToolContext<'a> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: Default::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn loop_() -> AgentLoop {
    let call = ModelResponse::ToolCalls(vec![ToolCall {
        id: "c1".to_string(),
        name: "read".to_string(),
        arguments: args(&[("path", arg_str("app.rs"))]),
    }]);
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            call,
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    )
}

#[test]
fn deny_blocks_and_ask_defers_a_tool() {
    let repo = DisposableRepo::new("m20-perm-loop");
    let ctx = context(&repo);
    let store = PermissionStore::open_in_memory().unwrap();

    let err = loop_()
        .run_with(
            "read",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&store),
                ..RunOptions::default()
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("denied"));

    store
        .set(
            "worker",
            &PermissionSet {
                default: ToolPermission::Ask,
                order: None,
                rules: Vec::new(),
            },
        )
        .unwrap();
    let steps = loop_()
        .run_with(
            "read",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&store),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert_eq!(steps.len(), 1);
    assert!(steps[0].result.output.contains("awaits operator approval"));

    store
        .set(
            "worker",
            &PermissionSet {
                default: ToolPermission::Allow,
                order: None,
                rules: Vec::new(),
            },
        )
        .unwrap();
    let steps = loop_()
        .run_with(
            "read",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&store),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert!(steps[0].result.output.contains("pub fn add"));
}
