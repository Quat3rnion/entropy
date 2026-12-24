//! In-run approval wait for Ask-gated tools.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::tool_permissions::{PermissionSet, PermissionStore, ToolPermission};
use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn context<'a>(repo: &'a DisposableRepo) -> ToolContext<'a> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn loop_() -> AgentLoop {
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "c1".to_string(),
                name: "read".to_string(),
                arguments: json_args(),
            }]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    )
}

fn json_args() -> serde_json::Value {
    serde_json::json!({"path": "app.rs"})
}

#[test]
fn an_operator_approval_during_the_wait_executes_in_run() {
    let repo = DisposableRepo::new("m43-approve");
    let ctx = context(&repo);
    let store = PermissionStore::open_in_memory().unwrap();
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

    // Approve from another thread shortly after the run starts.
    let approver = Arc::new(store);
    let handle = {
        let approver = approver.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            // The hash is deterministic over the arguments; reuse the store's
            // own pending list to approve precisely.
            let pending = approver.pending(Some("worker")).unwrap();
            for request in pending {
                approver.approve(&request.id).unwrap();
            }
        })
    };

    let steps = loop_()
        .run_with(
            "read app.rs",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&approver),
                approval_wait: Some(TEST_WAIT),
                ..RunOptions::default()
            },
        )
        .unwrap();
    handle.join().unwrap();
    assert_eq!(steps.len(), 1);
    assert!(
        steps[0].result.output.contains("pub fn"),
        "the tool should have executed after approval: {}",
        steps[0].result.output
    );
}

#[test]
fn a_deny_during_the_wait_fails_the_tool() {
    let repo = DisposableRepo::new("m43-deny");
    let ctx = context(&repo);
    let store = Arc::new(PermissionStore::open_in_memory().unwrap());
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
    {
        let store = store.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            let pending = store.pending(Some("worker")).unwrap();
            for request in pending {
                store.deny(&request.id).unwrap();
            }
        });
    }

    let err = loop_()
        .run_with(
            "read app.rs",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&store),
                approval_wait: Some(TEST_WAIT),
                ..RunOptions::default()
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("denied by the operator"), "{err}");
}

#[test]
fn an_unanswered_request_defers_after_the_wait() {
    let repo = DisposableRepo::new("m43-defer");
    let ctx = context(&repo);
    let store = PermissionStore::open_in_memory().unwrap();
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
            "read app.rs",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&store),
                approval_wait: Some(Duration::from_millis(300)),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert_eq!(steps.len(), 1);
    assert!(steps[0].result.output.contains("awaits operator approval"));
    // A short wait also leaves the request pending for later approval.
    assert_eq!(store.pending(Some("worker")).unwrap().len(), 1);
}

#[test]
fn zero_wait_defers_immediately_matching_the_old_behaviour() {
    let repo = DisposableRepo::new("m43-zero");
    let ctx = context(&repo);
    let store = PermissionStore::open_in_memory().unwrap();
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
    let started = std::time::Instant::now();
    let steps = loop_()
        .run_with(
            "read app.rs",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&store),
                approval_wait: Some(Duration::ZERO),
                ..RunOptions::default()
            },
        )
        .unwrap();
    // Well under the 45 s default wait, with room for a busy disk.
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(steps[0].result.output.contains("awaits operator approval"));
}
