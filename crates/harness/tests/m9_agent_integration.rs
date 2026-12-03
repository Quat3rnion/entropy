//! Integration: agent identity, session control, traces and usage in the loop.

use harness::agent::{
    AgentError, AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions,
    ScriptedModel, ToolCall,
};
use harness::agents::AgentDefinition;
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::sessions::{InjectionKind, SessionRegistry, SessionStatus};
use harness::tools::{arg_str, args, ToolContext, ToolRegistry};
use harness::traces::{TraceOutcome, TraceStore};
use harness::usage::UsageLedger;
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

fn agent(name: &str, allow: &[&str]) -> AgentDefinition {
    AgentDefinition {
        name: name.to_string(),
        soul_md: format!("{name} values careful evidence."),
        system_prompt: "Use tools, then finish with text.".to_string(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: allow.iter().map(|s| s.to_string()).collect(),
        scope: harness::agents::AgentScope::Global,
    }
}

fn loop_with(responses: Vec<ModelResponse>) -> AgentLoop {
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(responses))]),
        ToolRegistry::builtins(),
    )
}

fn read_call() -> ModelResponse {
    ModelResponse::ToolCalls(vec![ToolCall {
        id: "c1".to_string(),
        name: "read".to_string(),
        arguments: args(&[("path", arg_str("app.rs"))]),
    }])
}

#[test]
fn run_records_trace_transcript_and_usage() {
    let repo = DisposableRepo::new("m9-int-loop");
    let ctx = context(&repo);
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("coder", "demo", "read app.rs").unwrap();
    let traces = TraceStore::open_in_memory().unwrap();
    let usage = UsageLedger::open_in_memory().unwrap();

    let steps = loop_with(vec![read_call(), ModelResponse::Text("done".to_string())])
        .run_with(
            "read app.rs",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                agent: Some(&agent("coder", &["read"])),
                sessions: Some(&sessions),
                session_id: Some(&session.id),
                traces: Some(&traces),
                usage: Some(&usage),
                ..RunOptions::default()
            },
        )
        .unwrap();

    assert_eq!(steps.len(), 1);
    let all = traces.list().unwrap();
    assert_eq!(all.len(), 1);
    let trace = all.into_iter().next().unwrap();
    assert_eq!(trace.status, TraceOutcome::Completed);
    let kinds: Vec<&str> = trace.events.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains(&"tool.called"));
    assert!(kinds.contains(&"tool.result"));
    assert!(kinds.contains(&"run.finished"));
    let transcript = sessions.transcript(&session.id).unwrap();
    assert!(transcript.iter().any(|t| t.role == "assistant"));
    assert_eq!(
        sessions.get(&session.id).unwrap().unwrap().status,
        SessionStatus::Completed
    );
    assert_eq!(usage.summary_all().unwrap().records, 1);
}

#[test]
fn agent_tool_allowlist_is_enforced_by_the_loop() {
    let repo = DisposableRepo::new("m9-int-allow");
    let ctx = context(&repo);
    let restricted = agent("restricted", &["grep"]);
    let err = loop_with(vec![read_call(), ModelResponse::Text("done".to_string())])
        .run_with(
            "read app.rs",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                agent: Some(&restricted),
                ..RunOptions::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, AgentError::Tool(_)));
    assert!(err.to_string().contains("not allowed"));
}

#[test]
fn steering_and_stop_are_delivered_before_inference() {
    let repo = DisposableRepo::new("m9-int-inject");
    let ctx = context(&repo);

    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions.create("coder", "demo", "work").unwrap();
    sessions
        .inject(&session.id, InjectionKind::Steer, "use the contract")
        .unwrap();
    let traces = TraceStore::open_in_memory().unwrap();
    let steps = loop_with(vec![ModelResponse::Text("done".to_string())])
        .run_with(
            "work",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                sessions: Some(&sessions),
                session_id: Some(&session.id),
                traces: Some(&traces),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert!(steps.is_empty());
    let transcript = sessions.transcript(&session.id).unwrap();
    assert!(transcript
        .iter()
        .any(|t| t.text.contains("use the contract")));
    assert!(traces
        .list()
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .events
        .iter()
        .any(|e| e.kind == "injection.delivered"));

    let stopped = SessionRegistry::open_in_memory().unwrap();
    let target = stopped.create("coder", "demo", "work").unwrap();
    stopped.inject(&target.id, InjectionKind::Stop, "").unwrap();
    let out = loop_with(vec![ModelResponse::Text("should not run".to_string())])
        .run_with(
            "work",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                sessions: Some(&stopped),
                session_id: Some(&target.id),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert!(out.is_empty());
    assert_eq!(
        stopped.get(&target.id).unwrap().unwrap().status,
        SessionStatus::Stopped
    );
}
