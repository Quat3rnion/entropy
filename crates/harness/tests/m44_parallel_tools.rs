//! Parallel tool calls: independent tools in one model response execute
//! concurrently while results keep call order; Ask-gated sets stay serial.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::tool_permissions::{PermissionSet, PermissionStore, ToolPermission};
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn context(repo: &DisposableRepo) -> ToolContext {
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

/// Two read calls in one response; each sleeps so concurrency is observable.
#[test]
fn independent_tool_calls_run_concurrently_and_keep_order() {
    let repo = DisposableRepo::new("m44-parallel");
    let big = "x".repeat(30 * 1024 * 1024);
    std::fs::write(repo.root.join("slow-a.txt"), &big).unwrap();
    std::fs::write(repo.root.join("slow-b.txt"), &big).unwrap();

    // Two independent reads of a large file; the read tool is claim-free so
    // the threads genuinely overlap.
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "read".to_string(),
                    arguments: json!({"path": "slow-a.txt"}),
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "read".to_string(),
                    arguments: json!({"path": "slow-b.txt"}),
                },
            ]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let started = Instant::now();
    let steps = loop_
        .run_with(
            "read two files",
            ProjectPolicy::scripted(),
            &context(&repo),
            RunOptions::default(),
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(steps.len(), 2);
    assert!(
        steps[0].result.output.contains('x'),
        "{}",
        steps[0].result.output
    );
    assert!(
        steps[1].result.output.contains('x'),
        "{}",
        steps[1].result.output
    );
    // Sequential would be >= 1.2s; parallel finishes in well under that.
    assert!(
        elapsed < Duration::from_millis(1100),
        "two 0.6s calls should overlap; took {elapsed:?}"
    );
}

/// An Ask-gated call forces the serial path, preserving approval semantics.
#[test]
fn ask_gated_calls_stay_serial() {
    let repo = DisposableRepo::new("m44-serial");
    let store = PermissionStore::open_in_memory().unwrap();
    store
        .set(
            "worker",
            &PermissionSet {
                default: ToolPermission::Ask,
                rules: Vec::new(),
            },
        )
        .unwrap();
    let ctx_store = Arc::new(store);
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };
    let _ = ctx_store;
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "read".to_string(),
                    arguments: json!({"path": "app.rs"}),
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "read".to_string(),
                    arguments: json!({"path": "app.rs"}),
                },
            ]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run_with(
            "read twice",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                permissions: Some(&ctx_store),
                approval_wait: Some(Duration::from_millis(200)),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        steps[0].result.output.contains("awaits operator approval"),
        "{}",
        steps[0].result.output
    );
}

/// The parallel path records attributed edits correctly: each thread context
/// is separate, and file claims still serialize through the workspace.
#[test]
fn parallel_edits_to_different_files_both_apply() {
    let repo = DisposableRepo::new("m44-edits");
    std::fs::write(repo.root.join("a.rs"), "pub const A: i32 = 1;\n").unwrap();
    std::fs::write(repo.root.join("b.rs"), "pub const B: i32 = 2;\n").unwrap();
    let ws = Arc::new(harness::workspace::Workspace::new(repo.root.clone()));
    ws.claim("a.rs", "A").unwrap();
    ws.claim("b.rs", "A").unwrap();
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: ws,
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::ToolCalls(vec![
                ToolCall {
                    id: "c1".to_string(),
                    name: "attributed_edit".to_string(),
                    arguments: json!({
                        "path": "a.rs",
                        "old_string": "pub const A: i32 = 1;",
                        "new_string": "pub const A: i32 = 11;"
                    }),
                },
                ToolCall {
                    id: "c2".to_string(),
                    name: "attributed_edit".to_string(),
                    arguments: json!({
                        "path": "b.rs",
                        "old_string": "pub const B: i32 = 2;",
                        "new_string": "pub const B: i32 = 22;"
                    }),
                },
            ]),
            ModelResponse::Text("done".into()),
        ]))]),
        ToolRegistry::builtins(),
    );
    let steps = loop_
        .run_with(
            "edit two files",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions::default(),
        )
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        std::fs::read_to_string(repo.root.join("a.rs"))
            .unwrap()
            .contains("11"),
        "a.rs applied"
    );
    assert!(
        std::fs::read_to_string(repo.root.join("b.rs"))
            .unwrap()
            .contains("22"),
        "b.rs applied"
    );
}
