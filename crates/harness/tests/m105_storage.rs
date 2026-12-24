use chrono::Utc;
use harness::{
    controller::Controller,
    effect::EffectStatus,
    journal::{Check, RecoveryAction},
    memory_graph::{
        LinkDirection, LinkKind, MemoryEntry, MemoryFilter, MemoryKind, MemoryLink, MemoryScope,
        MemoryStatus,
    },
    notifications::NotificationKind,
    server::Api,
    sessions::{InjectionKind, InjectionState},
    traces::{TraceEvent, TraceOutcome},
    usage::{ContextSnapshot, ToolCount, UsageDetails, UsageKind, UsageRecord, UsageSample},
};
use serde_json::{json, Value};
use std::sync::Arc;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "support/surreal.rs"]
mod surreal;

struct State(std::path::PathBuf);

impl State {
    fn new() -> Self {
        let dir = Controller::scratch("m105");
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

fn matrix(state: &State, backend: &str) {
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let c = &api.controller;
    let (_, body) = api.handle("GET", "/api/health", "");
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["storage"]["backend"], backend);
    if backend == "surreal-embedded" {
        assert_eq!(health["storage"]["durability"], "sync-on-commit");
    }
    if backend == "surreal-external" {
        assert_eq!(
            health["storage"]["durability"],
            "unknown (not exposed by server)"
        );
        assert_eq!(health["storage"]["declared_sync"], "every");
    }

    let now = Utc::now();
    let project = c.board.create_project("Matrix").unwrap();
    let session = c
        .sessions
        .create("agent", &project.id, "test goal")
        .unwrap();
    c.sessions
        .append(&session.id, "assistant", "A searchable reply")
        .unwrap();
    assert_eq!(
        c.sessions.search(&project.id, "SEARCHABLE").unwrap()[0].id,
        session.id
    );
    assert!(c
        .sessions
        .search("other-project", "searchable")
        .unwrap()
        .is_empty());
    let queued = c
        .sessions
        .inject(&session.id, InjectionKind::Queue, "follow up")
        .unwrap();
    let delivered = c.sessions.take_injection(&session.id).unwrap().unwrap();
    assert_eq!(delivered.id, queued.id);
    assert_eq!(delivered.state, InjectionState::Delivered);
    assert!(c.sessions.take_injection(&session.id).unwrap().is_none());

    let row = UsageRecord {
        id: "usage-id".into(),
        session_id: session.id.clone(),
        attempt_id: "attempt".into(),
        agent: "agent".into(),
        model: "unpriced".into(),
        sample: UsageSample {
            input_tokens: 11,
            output_tokens: 2,
            ..Default::default()
        },
        recorded_at: now,
    };
    let details = UsageDetails {
        project_id: Some(project.id.clone()),
        kind: UsageKind::Chat,
        tool_calls: 1,
        tools: [(
            "tool".into(),
            ToolCount {
                calls: 1,
                errors: 0,
            },
        )]
        .into(),
        ..Default::default()
    };
    c.usage.record_with_details(&row, &details).unwrap();
    assert!(c.usage.record_with_details(&row, &details).is_err());
    let summary = c.usage.summary_for_session(&session.id).unwrap();
    assert_eq!(summary.input_tokens, 11);
    assert_eq!(summary.cost, None);
    let (status, body) = api.handle("GET", &format!("/api/stats?project={}", project.id), "");
    assert_eq!(status, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(stats["totals"]["requests"], 1);
    assert!(stats["totals"]["cost"]["total"].is_null(), "{stats}");
    assert_eq!(
        stats["tools"],
        json!([{"tool":"tool","calls":1,"errors":0}])
    );
    let snapshot = ContextSnapshot {
        scope: "session".into(),
        scope_id: session.id.clone(),
        model: "unpriced".into(),
        tokens: 13,
        window: None,
        estimated: false,
        compactions: 0,
        recorded_at: now,
    };
    c.usage.record_context(&snapshot).unwrap();
    assert_eq!(
        c.usage
            .contexts("session", &["missing".into(), session.id.clone()])
            .unwrap(),
        vec![snapshot]
    );

    let trace = c.traces.start("agent", "test trace").unwrap();
    let event = TraceEvent {
        at: now,
        session_id: trace.id.clone(),
        attempt_id: "attempt".into(),
        agent: "agent".into(),
        kind: "tool".into(),
        detail: "token=do-not-store".into(),
        revision: None,
    };
    c.traces.append(&event).unwrap();
    let next = TraceEvent {
        kind: "output".into(),
        detail: "{\"output_tokens\":2}".into(),
        ..event.clone()
    };
    c.traces.append(&next).unwrap();
    c.traces.finish(&trace.id, TraceOutcome::Completed).unwrap();
    let stored = c.traces.get(&trace.id).unwrap().unwrap();
    assert_eq!(stored.events[1], next);
    assert_eq!(stored.metadata["output_tokens"], 2);
    assert!(c.traces.append(&event).is_err());
    assert!(!c
        .traces
        .export_jsonl(&trace.id)
        .unwrap()
        .contains("do-not-store"));

    let intent = c
        .journal
        .begin_intent("card", "attempt", "check", "args", "before")
        .unwrap();
    assert_eq!(
        c.journal.recover("card").unwrap().next_action,
        RecoveryAction::RetryUnknown(intent.id.clone())
    );
    c.journal
        .finish_intent(&intent.id, 0, "after", "log")
        .unwrap();
    assert!(c
        .journal
        .finish_intent(&intent.id, 0, "after", "log")
        .is_err());
    let check = Check {
        card_id: "card".into(),
        name: "check".into(),
        passed: true,
        revision: "after".into(),
        recorded_at: now,
    };
    c.journal.record_check(&check).unwrap();
    let second = Check {
        name: "second".into(),
        ..check.clone()
    };
    c.journal.record_check(&second).unwrap();
    assert_eq!(
        c.journal.recover("card").unwrap().checks,
        vec![check, second]
    );

    assert_eq!(
        c.effects
            .begin("key", &intent.id)
            .unwrap()
            .into_record()
            .status,
        EffectStatus::Pending
    );
    assert_eq!(
        c.effects
            .begin("key", "other")
            .unwrap()
            .into_record()
            .intent_id,
        intent.id
    );
    let completed = c.effects.complete("key", "first").unwrap();
    assert_eq!(c.effects.reconcile("key", "second").unwrap(), completed);

    let notice = c
        .notifications
        .append(
            NotificationKind::Info,
            "Title",
            "Body",
            None,
            Some(&session.id),
        )
        .unwrap();
    assert_eq!(c.notifications.list(true).unwrap(), vec![notice.clone()]);
    c.notifications.mark_read(&notice.id).unwrap();
    assert!(c.notifications.list(true).unwrap().is_empty());

    let remembered = c
        .memory
        .upsert(&MemoryEntry {
            id: String::new(),
            title: "Memory".into(),
            body: "Observation".into(),
            kind: MemoryKind::Fact,
            scope: MemoryScope::Project {
                id: project.id.clone(),
            },
            tags: vec![],
            source: "fixture".into(),
            evidence: vec![],
            salience: 0.5,
            confidence: 0.5,
            status: MemoryStatus::Active,
            superseded_by: None,
            pinned: false,
            access_count: 0,
            created_at: now,
            updated_at: now,
            last_accessed: None,
        })
        .unwrap();
    assert_eq!(
        c.memory
            .recall("observation", &MemoryFilter::default())
            .unwrap()[0]
            .entry
            .id,
        remembered.id
    );
    let linked = c
        .memory
        .upsert(&MemoryEntry {
            id: String::new(),
            title: "Related".into(),
            ..remembered.clone()
        })
        .unwrap();
    let link = MemoryLink {
        from: remembered.id.clone(),
        to: linked.id.clone(),
        kind: LinkKind::Supports,
        weight: 0.7,
        note: "relevant".into(),
        created_at: now,
    };
    c.memory.link(&link).unwrap();
    assert_eq!(
        c.memory
            .links(&remembered.id, LinkDirection::Outgoing)
            .unwrap(),
        vec![link]
    );
    c.memory.delete(&linked.id).unwrap();
    assert!(c
        .memory
        .links(&remembered.id, LinkDirection::Outgoing)
        .unwrap()
        .is_empty());
    c.memory.retract(&remembered.id).unwrap();
    assert!(c.memory.list(&MemoryFilter::default()).unwrap().is_empty());
    {
        use harness::memory::MemoryError;
        let a = c.memory_catalog.view(&project.id, "a");
        let b = c.memory_catalog.view(&project.id, "b");
        let item = a.remember_preference("fixture", "private").unwrap();
        assert!(b.inspect(&item.id).unwrap().is_none());
        assert_eq!(
            a.correct(&item.id, 1, "fixture", "changed")
                .unwrap()
                .revision,
            2
        );
        assert!(matches!(a.forget(&item.id, 1), Err(MemoryError::Conflict)));
        let history = a.append_history(&session.id, "private transcript").unwrap();
        assert_eq!(a.search_history("transcript").unwrap(), vec![history]);
        assert!(b.search_history("transcript").unwrap().is_empty());
    }
    let other = c
        .sessions
        .create("agent", &project.id, "interaction matrix")
        .unwrap();
    interaction_scenario(c, &project.id, &other.id);
    let backfill_project = c.board.create_project("Backfill").unwrap();
    let backfill_session = c
        .sessions
        .create("orchestrator", &backfill_project.id, "metadata")
        .unwrap();
    c.usage
        .record(&UsageRecord {
            id: "missing-metadata".into(),
            session_id: backfill_session.id,
            attempt_id: "backfill".into(),
            agent: "orchestrator".into(),
            model: "matrix provider:test".into(),
            sample: UsageSample::default(),
            recorded_at: Utc::now(),
        })
        .unwrap();
    drop(api);

    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let c = &api.controller;
    assert_eq!(
        c.sessions.transcript(&session.id).unwrap()[0].text,
        "A searchable reply"
    );
    assert_eq!(c.usage.summary_for_session(&session.id).unwrap(), summary);
    assert_eq!(c.effects.get("key").unwrap(), Some(completed));
    assert_eq!(
        c.traces.get(&trace.id).unwrap().unwrap().status,
        TraceOutcome::Completed
    );
    assert!(c.notifications.list(false).unwrap()[0].read);
    assert_eq!(
        c.memory.get(&remembered.id).unwrap().unwrap().status,
        MemoryStatus::Retracted
    );
    // A write from the copy before the retraction is refused on each backend,
    // and a deleted entry is not created again.
    let mut old = json!(remembered);
    old["expected_updated_at"] = json!(remembered.updated_at);
    let put = |id: &str| {
        let path = format!("/api/memory/entries/{id}");
        api.handle("PUT", &path, &old.to_string()).0
    };
    assert_eq!(put(&remembered.id), 409);
    assert_eq!(put(&linked.id), 404);
    assert!(c.memory.get(&linked.id).unwrap().is_none());
    let (status, body) = api.handle(
        "GET",
        &format!(
            "/api/stats?project={}&kind=chat&model=test",
            backfill_project.id
        ),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(stats["totals"]["requests"], 1);
    assert_eq!(stats["totals"]["unpriced_requests"], 1);
}

fn interaction_scenario(c: &Controller, project: &str, session: &str) {
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use tiny_http::{Header, Response, Server};
    let remote = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", remote.server_addr());
    c.providers
        .create_with_protocol(
            "matrix provider",
            ProviderKind::Local,
            "test",
            Some(&url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let job = std::thread::spawn(move || {
        let reply = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"question",
            "type":"function","function":{"name":"question","arguments":
            json!({"questions":[{"header":"Color","question":"What color?","options":[{"label":"Blue","description":"Use blue"}]}]}).to_string()}}]}}]});
        for payload in [
            reply,
            json!({"choices":[{"delta":{"content":"Answered."}}]}),
        ] {
            if let Some(mut request) = remote.recv_timeout(TEST_WAIT).unwrap() {
                std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
                let body = format!("data: {payload}\n\ndata: [DONE]\n\n");
                request
                    .respond(Response::from_string(body).with_header(
                        Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                    ))
                    .unwrap();
            }
        }
    });
    // Use the prompt-to-interaction path, then race two attempts to answer.
    let api = Api::new(Arc::new(
        Controller::open_fixture(&c.dir, 1)
            .unwrap()
            .with_interaction_wait(TEST_WAIT),
    ));
    let input =
        json!({"project_id":project,"session_id":session,"input":"Ask about color"}).to_string();
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let api = &api;
        let input = &input;
        let chat = scope.spawn(move || {
            api.stream_chat(input, &mut |frame| {
                let _ = send.send(frame.to_owned());
            })
        });
        let mut diagnostics = Vec::new();
        let item = loop {
            let frame = recv
                .recv_timeout(TEST_WAIT)
                .unwrap_or_else(|error| panic!("interaction frame: {error}: {diagnostics:?}"));
            if let Some(payload) = frame.strip_prefix("event: interaction\ndata: ") {
                break serde_json::from_str::<Value>(payload.trim()).unwrap();
            }
            diagnostics.push(frame);
        };
        let id = item["id"].as_str().unwrap();
        let barrier = std::sync::Barrier::new(2);
        let attempt = || {
            barrier.wait();
            api.controller
                .interactions
                .answer(id, json!({"answers":["Blue"]}), None)
                .is_ok()
        };
        let won = std::thread::scope(|scope| {
            let one = scope.spawn(&attempt);
            let two = attempt();
            usize::from(one.join().unwrap()) + usize::from(two)
        });
        assert_eq!(won, 1);
        assert_eq!(
            api.controller.interactions.get(id).unwrap().unwrap().state,
            harness::interactions::State::Answered
        );
        chat.join().unwrap().unwrap();
    });
    job.join().unwrap();
}

#[test]
fn sqlite_matrix() {
    let state = State::new();
    std::fs::write(state.0.join("storage.toml"), "backend = 'sqlite'\n").unwrap();
    matrix(&state, "sqlite");
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn embedded_matrix() {
    let state = State::new();
    std::fs::write(
        state.0.join("storage.toml"),
        "backend = 'surreal-embedded'\n",
    )
    .unwrap();
    matrix(&state, "surreal-embedded");
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn external_matrix() {
    let state = State::new();
    if let Some(_external) = surreal::Fixture::prepare(&state.0) {
        matrix(&state, "surreal-external");
    }
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn unreachable_external_refuses_startup() {
    let state = State::new();
    let addr = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    harness::storage::configure(
        &state.0,
        "surreal-external",
        &[
            format!("ws://{addr}"),
            "storage".into(),
            "storage".into(),
            "every".into(),
        ],
    )
    .unwrap();
    harness::storage::save_credentials(&state.0, "user", "test-must-not-leak").unwrap();
    let error = match Controller::open_fixture(&state.0, 1) {
        Ok(_) => panic!("opened a controller without its external database"),
        Err(error) => error,
    };
    assert!(
        error.contains("Cannot open configured SurrealDB storage"),
        "{error}"
    );
    assert!(!error.contains("test-must-not-leak"));
    assert!(!state.0.join("usage.db").exists());
}

#[cfg(all(not(feature = "surrealdb"), not(target_os = "android")))]
#[test]
fn sqlite_only_build_refuses_surreal_backends_without_persisting_selection() {
    for backend in ["surreal-embedded", "surreal-external"] {
        let state = State::new();
        let err = harness::storage::configure(&state.0, backend, &[]).unwrap_err();
        assert!(err.contains("--features harness/surrealdb"), "{err}");
        assert!(!state.0.join("storage-selection.toml").exists());
        let config = state.0.join("storage.toml");
        std::fs::write(&config, format!("backend = '{backend}'\n")).unwrap();
        let err = match Controller::open_fixture(&state.0, 1) {
            Ok(_) => panic!("opened an unavailable backend"),
            Err(err) => err,
        };
        assert!(err.contains("supports only SQLite"), "{err}");
        assert!(!state.0.join("storage-selection.toml").exists());
        assert!(!state.0.join("board.db").exists());
        std::fs::remove_file(config).unwrap();
        let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
        let (status, body) = api.handle("GET", "/api/health", "");
        assert_eq!(status, 200);
        let health: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(health["storage"]["backend"], "sqlite");
    }
}

#[test]
#[ignore = "deliberate 100k usage rows and 10k sessions per backend"]
fn soak_stats_and_transcript_search() {
    fn soak(state: &State, backend: &str) {
        use std::time::Instant;
        let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
        let c = &api.controller;
        let count: usize = std::env::var("ENTROPY_SOAK_SESSIONS")
            .ok()
            .map(|v| v.parse().unwrap())
            .unwrap_or(10_000);
        let first = c.board.create_project("M105 soak").unwrap().id;
        let other = c.board.create_project("M105 background").unwrap().id;
        let now = Utc::now();
        for n in 0..count {
            let project = if n % 10 == 0 { &first } else { &other };
            let session = c.sessions.create("benchmark", project, "goal").unwrap();
            let text = if n % 100 == 0 {
                "unique search phrase"
            } else {
                "ordinary transcript entry"
            };
            c.sessions.append(&session.id, "assistant", text).unwrap();
            for row in 0..10 {
                c.usage
                    .record_with_details(
                        &UsageRecord {
                            id: format!("soak-{n}-{row}"),
                            session_id: session.id.clone(),
                            attempt_id: format!("soak-{n}"),
                            agent: "benchmark".into(),
                            model: "unpriced".into(),
                            sample: UsageSample {
                                input_tokens: 12,
                                output_tokens: 3,
                                ..Default::default()
                            },
                            recorded_at: now,
                        },
                        &UsageDetails {
                            project_id: Some(project.clone()),
                            kind: UsageKind::Chat,
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
        }
        let mut stats = Vec::new();
        let mut search = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            let (status, body) = api.handle("GET", &format!("/api/stats?project={first}"), "");
            stats.push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(status, 200, "{body}");
            let totals = &serde_json::from_str::<Value>(&body).unwrap()["totals"];
            assert_eq!(totals["requests"], count.div_ceil(10) * 10);
            let start = Instant::now();
            let results = c.sessions.search(&first, "unique search phrase").unwrap();
            search.push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(results.len(), count.div_ceil(100));
        }
        stats.sort_by(f64::total_cmp);
        search.sort_by(f64::total_cmp);
        println!("{backend}: usage={}, sessions={count}, stats median={:.3} ms (max {:.3}), transcript search median={:.3} ms (max {:.3})",
            count * 10, stats[3], stats[6], search[3], search[6]);
    }

    let mode = std::env::var("ENTROPY_SOAK_BACKEND").ok();
    #[cfg(not(all(feature = "surrealdb", not(target_os = "android"))))]
    assert!(
        mode.as_deref().is_none_or(|mode| mode == "sqlite"),
        "This build can only run the SQLite soak."
    );
    assert!(mode
        .as_deref()
        .is_none_or(|mode| { matches!(mode, "sqlite" | "surreal-embedded" | "surreal-external") }));
    for backend in [
        "sqlite",
        #[cfg(all(feature = "surrealdb", not(target_os = "android")))]
        "surreal-embedded",
    ] {
        if mode.as_deref().is_some_and(|mode| mode != backend) {
            continue;
        }
        let state = State::new();
        harness::storage::configure(&state.0, backend, &[]).unwrap();
        soak(&state, backend);
    }
    #[cfg(all(feature = "surrealdb", not(target_os = "android")))]
    if mode
        .as_deref()
        .is_none_or(|mode| mode == "surreal-external")
    {
        let state = State::new();
        if let Some(_external) = surreal::Fixture::prepare(&state.0) {
            soak(&state, "surreal-external");
        } else if mode.is_some() {
            panic!("The external soak requires a SurrealDB fixture.");
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn selected_backend_is_reported_and_cannot_change() {
    let state = State::new();
    let config = state.0.join("storage.toml");
    std::fs::write(&config, "backend = 'sqlite'\n").unwrap();
    {
        let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
        let (status, body) = api.handle("GET", "/api/health", "");
        assert_eq!(status, 200);
        let health: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(health["storage"]["backend"], "sqlite");
    }
    std::fs::write(config, "backend = 'surreal-embedded'\n").unwrap();
    match Controller::open_fixture(&state.0, 1) {
        Ok(_) => panic!("changed the backend on an existing installation"),
        Err(err) => assert!(err.to_ascii_lowercase().contains("cannot change"), "{err}"),
    }
}
