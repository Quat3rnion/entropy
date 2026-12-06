//! In-loop context compaction: the agent loop estimates token pressure each
//! turn and compacts mechanically when the budget is passed, so a long tool
//! loop keeps its constraints and recent work instead of failing on context.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::json;
use std::sync::Arc;

fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = harness::types::scratch_root().join(format!("m47-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A tool loop that reads a large file across two turns: with no budget the
/// tool output stays in the transcript untouched; with a budget the loop
/// compacts before the second inference and records the event in the trace.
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

    // A tiny budget forces compaction between the two turns.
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
        context_budget: Some(700),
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
    assert!(trace.contains(&format!("{before} -> {after} tokens")));
    assert!(!transcript
        .iter()
        .any(|row| row.role == "system" && row.text.starts_with("context compacted:")));
}
