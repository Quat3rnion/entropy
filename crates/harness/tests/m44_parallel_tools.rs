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
use std::sync::Arc;
use std::time::{Duration, Instant};

fn context(repo: &DisposableRepo) -> ToolContext<'_> {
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

/// Compare the same two reads in one model response and in separate turns.
#[test]
fn independent_tool_calls_run_concurrently_and_keep_order() {
    let repo = DisposableRepo::new("m44-parallel");
    std::fs::write(repo.root.join("slow-a.txt"), "x".repeat(30 * 1024 * 1024)).unwrap();
    std::fs::write(repo.root.join("slow-b.txt"), "y".repeat(30 * 1024 * 1024)).unwrap();

    let calls = ["slow-a.txt", "slow-b.txt"]
        .into_iter()
        .enumerate()
        .map(|(index, path)| ToolCall {
            id: format!("c{index}"),
            name: "read".to_string(),
            arguments: json!({"path": path}),
        })
        .collect::<Vec<_>>();
    let ctx = context(&repo);
    let measure = |mut responses: Vec<ModelResponse>| {
        responses.push(ModelResponse::Text("done".into()));
        let loop_ = AgentLoop::new(
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
            ToolRegistry::builtins(),
        );
        let started = Instant::now();
        let steps = loop_
            .run_with(
                "read two files",
                ProjectPolicy::scripted(),
                &ctx,
                RunOptions::default(),
            )
            .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(steps.len(), 2);
        assert!(steps[0].result.output.contains("xxxx"));
        assert!(steps[1].result.output.contains("yyyy"));
        elapsed
    };
    let serial_responses = || {
        calls
            .iter()
            .map(|call| ModelResponse::ToolCalls(vec![call.clone()]))
            .collect()
    };
    // Shared CI runners add scheduler noise of several hundred
    // milliseconds to a single sample. Interleave the samples and compare
    // the fastest of each kind, so one slow sample cannot fail the test.
    let mut parallel = Duration::MAX;
    let mut serial = Duration::MAX;
    for _ in 0..3 {
        serial = serial.min(measure(serial_responses()));
        parallel = parallel.min(measure(vec![ModelResponse::ToolCalls(calls.clone())]));
    }
    serial = serial.min(measure(serial_responses()));
    println!("parallel {parallel:?}; serial baseline {serial:?}");
    // Each run also has per-call work that stays serial in the parent, so
    // full overlap measures about 0.70 of the serial time on a quiet host.
    // Serial execution measures about 1.0. The 0.85 limit keeps a clear
    // margin on both sides.
    assert!(
        parallel < serial.mul_f64(0.85),
        "the reads should overlap: parallel {parallel:?}, serial {serial:?}"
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
                order: None,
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
