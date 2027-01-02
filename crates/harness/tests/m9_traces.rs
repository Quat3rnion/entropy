use chrono::TimeDelta;
use harness::traces::{TraceEvent, TraceOutcome, TraceSession, TraceStore};
use harness::types::scratch_root;
use serde_json::Value;
use uuid::Uuid;

fn event(session: &TraceSession, kind: &str, detail: &str) -> TraceEvent {
    TraceEvent {
        at: session.started_at,
        session_id: session.id.clone(),
        attempt_id: "attempt-1".into(),
        agent: "builder".into(),
        kind: kind.into(),
        detail: detail.into(),
        revision: None,
    }
}

#[test]
fn preserves_append_order_and_outcomes_across_reopen() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m9-traces-{}.sqlite", Uuid::new_v4()));
    let store = TraceStore::open(&path).unwrap();
    let completed = store.start("builder", "Run the checks").unwrap();
    let failed = store.start("reviewer", "Review the checks").unwrap();
    let interrupted = store.start("builder", "Continue checks").unwrap();
    let unknown = store.start("builder", "Check unavailable outcome").unwrap();
    let mut first = event(&completed, "tool_started", "cargo test");
    first.at += TimeDelta::seconds(1);
    let mut second = event(&completed, "tool_finished", "Tests passed.");
    second.revision = Some("rev-after".into());
    store.append(&first).unwrap();
    store.append(&second).unwrap();
    store
        .finish(&completed.id, TraceOutcome::Completed)
        .unwrap();
    store.finish(&failed.id, TraceOutcome::Failed).unwrap();
    store.finish(&unknown.id, TraceOutcome::Unknown).unwrap();
    drop(store);

    let store = TraceStore::open(&path).unwrap();
    let reopened = store.get(&completed.id).unwrap().unwrap();
    assert_eq!(reopened.events, vec![first, second]);
    assert_eq!(reopened.goal, "Run the checks");
    assert_eq!(reopened.status, TraceOutcome::Completed);
    assert!(reopened.finished_at.is_some());
    assert_eq!(
        store.get(&failed.id).unwrap().unwrap().status,
        TraceOutcome::Failed
    );
    let in_progress = store.get(&interrupted.id).unwrap().unwrap();
    assert_eq!(in_progress.status, TraceOutcome::Unknown);
    assert!(in_progress.finished_at.is_none());
    let sealed = store.get(&unknown.id).unwrap().unwrap();
    assert_eq!(sealed.status, TraceOutcome::Unknown);
    assert!(sealed.finished_at.is_some());
    assert_eq!(store.list().unwrap().len(), 4);
    assert!(store.get("missing").unwrap().is_none());
    assert!(store.finish("missing", TraceOutcome::Failed).is_err());
    assert!(store.append(&event(&sealed, "retry", "invalid")).is_err());
    assert!(store.finish(&sealed.id, TraceOutcome::Failed).is_err());
    let mut orphan = event(&in_progress, "tool_started", "invalid");
    orphan.session_id = "missing".into();
    assert!(store.append(&orphan).is_err());

    drop(store);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn exports_a_session_header_and_ordered_events() {
    let store = TraceStore::open_in_memory().unwrap();
    let session = store.start("builder", "Run the checks").unwrap();
    store
        .append(&event(&session, "tool_started", "cargo test"))
        .unwrap();
    let mut second = event(
        &session,
        "tool_finished",
        r#"{"input_tokens":17,"output_tokens":5}"#,
    );
    second.revision = Some("rev-after".into());
    store.append(&second).unwrap();
    store.finish(&session.id, TraceOutcome::Completed).unwrap();

    let jsonl = store.export_jsonl(&session.id).unwrap();
    let records: Vec<Value> = jsonl
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["type"], "session");
    assert_eq!(records[0]["id"], session.id);
    assert_eq!(records[0]["status"], "Completed");
    assert_eq!(records[0]["metadata"]["input_tokens"], 17);
    assert_eq!(records[0]["metadata"]["output_tokens"], 5);
    assert!(records[0]["metadata"]["latency_ms"].is_u64());
    assert_eq!(records[1]["type"], "event");
    assert_eq!(records[1]["kind"], "tool_started");
    assert_eq!(records[2]["revision"], "rev-after");
    assert_eq!(records[2]["session_id"], session.id);
    assert_eq!(records[2]["attempt_id"], "attempt-1");

    let markdown = store.export_markdown(&session.id).unwrap();
    for text in ["Run the checks", "Completed", "cargo test", "rev-after"] {
        assert!(markdown.contains(text));
    }
    assert!(markdown.find("tool_started") < markdown.find("tool_finished"));
    assert!(store.export_jsonl("missing").is_err());
    assert!(store.export_markdown("missing").is_err());
}

#[test]
fn captures_only_redacted_bounded_sensitive_detail() {
    let store = TraceStore::open_in_memory().unwrap();
    let session = store.start("builder", "Check privacy").unwrap();
    let auto_detail = "tool label token=seed-default";
    store
        .append(&event(&session, "tool_started", auto_detail))
        .unwrap();

    let secrets = [
        "seed-api",
        "seed-bearer",
        "seed-query",
        "seed secret",
        "seed-password",
        "seed-json",
        "sk-proj-seed-bare-key",
        "seed-labeled-key",
    ];
    let body = concat!(
        "prefix api_key=seed-api Authorization: Bearer seed-bearer ",
        "?token=seed-query&secret=\"seed secret\" PASSWORD = 'seed-password' ",
        "{\"apiKey\":\"seed-json\"} sk-proj-seed-bare-key API Key: seed-labeled-key suffix "
    );
    let redacted = TraceStore::redact(body);
    assert_eq!(redacted.matches("[redacted]").count(), secrets.len());
    assert_eq!(TraceStore::redact(&redacted), redacted);
    assert!(redacted.contains("prefix"));
    assert!(redacted.contains("suffix"));
    let long = format!("{body}{} THIS MUST NOT FIT", "\u{1f642}".repeat(2048));
    store
        .append_sensitive(&event(&session, "tool_body", "discard this detail"), &long)
        .unwrap();
    store
        .append(&event(&session, "tool_summary", &"x".repeat(4097)))
        .unwrap();

    let captured = store.get(&session.id).unwrap().unwrap();
    let detail = &captured.events[1].detail;
    assert!((4093..=4096).contains(&detail.len()));
    assert!(detail.starts_with(&redacted));
    assert!(!detail.contains("THIS MUST NOT FIT"));
    assert_eq!(captured.events[0].detail, "tool label token=[redacted]");
    assert_eq!(captured.events[2].detail.len(), 4096);
    for output in [
        detail.clone(),
        store.export_markdown(&session.id).unwrap(),
        store.export_jsonl(&session.id).unwrap(),
    ] {
        for secret in secrets {
            assert!(!output.contains(secret), "seed leaked: {secret}");
        }
        assert!(!output.contains("discard this detail"));
        assert!(!output.contains("seed-default"));
    }
}

/// An opening quote with no partner masks its line, also when the value
/// starts on the next line. The text after that line stays readable.
#[test]
fn an_unclosed_quote_masks_one_line_only() {
    for raw in [
        "password: \"hunter2value\nThe build passed.",
        "token='hunter2value\r\nThe build passed.",
        "api_key = \"hunter2value more\nThe build passed.",
        "password: \"\nhunter2value\nThe build passed.",
    ] {
        let out = TraceStore::redact(raw);
        assert!(!out.contains("hunter2value"), "{raw:?} -> {out:?}");
        assert!(out.contains("[redacted]"), "{raw:?} -> {out:?}");
        assert!(out.ends_with("The build passed."), "{raw:?} -> {out:?}");
        assert_eq!(TraceStore::redact(&out), out);
    }
    // The secret is at the end of the text.
    for raw in [
        "api_key=\"hunter2value",
        "password: \"hunter2value\n",
        "token: \"\nhunter2value",
    ] {
        let out = TraceStore::redact(raw);
        assert!(!out.contains("hunter2value"), "{raw:?} -> {out:?}");
        assert_eq!(TraceStore::redact(&out), out);
    }
    // A key block that a size limit cut has no end mark either.
    let out = TraceStore::redact("password: \"-----BEGIN KEY-----\nhunter2value\nhunter2value");
    assert!(!out.contains("hunter2value"), "{out:?}");
    // A closed quote still masks the whole value, over lines.
    let out = TraceStore::redact("password: \"hunter2value\nsecondpart\" after");
    assert_eq!(out, "password: \"[redacted]\" after");
}

#[test]
fn run_started_trace_uses_trace_id_and_panic_captures_static_str() {
    use harness::agent::{
        AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
        ModelResponse, ProjectPolicy, RunOptions,
    };
    use harness::fixture::DisposableRepo;
    use harness::tools::{ToolContext, ToolRegistry, ToolServices};
    use std::sync::Arc;

    struct OkModel;
    impl ModelAdapter for OkModel {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, _messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            Ok(ModelResponse::Text("ok".into()))
        }
    }

    struct StaticPanicModel;
    impl ModelAdapter for StaticPanicModel {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, _messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            panic!("static boom");
        }
    }

    let repo = DisposableRepo::new("m9-traces-run-started");
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-trace".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };

    let store = TraceStore::open_in_memory().unwrap();
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(OkModel)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "hello",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            traces: Some(&store),
            session_id: Some("chat-session-different"),
            ..RunOptions::default()
        },
    )
    .unwrap();
    let sessions = store.list().unwrap();
    assert_eq!(sessions.len(), 1);
    let trace = store.get(&sessions[0].id).unwrap().unwrap();
    let started: Vec<_> = trace
        .events
        .iter()
        .filter(|e| e.kind == "run.started")
        .collect();
    assert_eq!(
        started.len(),
        1,
        "run.started must be stored under trace.id: {:?}",
        trace.events
    );
    assert_eq!(started[0].session_id, trace.id);

    let err = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(StaticPanicModel)]),
        ToolRegistry::builtins(),
    )
    .run_with(
        "boom",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            traces: Some(&store),
            ..RunOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(
        err,
        AgentError::Panicked("static boom".into()),
        "catch_unwind must capture &'static str panic payloads"
    );
    let sessions = store.list().unwrap();
    let panic_trace = sessions
        .iter()
        .find(|s| s.id != trace.id)
        .expect("panic trace");
    let panic_trace = store.get(&panic_trace.id).unwrap().unwrap();
    let panicked = panic_trace
        .events
        .iter()
        .find(|e| e.kind == "run.panicked")
        .expect("run.panicked event");
    assert_eq!(panicked.detail, "static boom");
}
