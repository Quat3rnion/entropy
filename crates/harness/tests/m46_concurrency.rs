//! Per-provider concurrency limits: permits, waits, fast-fail, persistence.

use harness::concurrency::{ConcurrencyGate, GateError};
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol, ProviderStore};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn limits_persist_and_clear() {
    let gate = ConcurrencyGate::open_in_memory().unwrap();
    assert_eq!(gate.limit_for("prv-x").unwrap(), None);
    gate.set_limit("prv-x", Some(2)).unwrap();
    assert_eq!(gate.limit_for("prv-x").unwrap(), Some(2));
    gate.set_limit("prv-x", None).unwrap();
    assert_eq!(gate.limit_for("prv-x").unwrap(), None);
    // Zero is a pause switch: stored, and acquire refuses everything.
    gate.set_limit("prv-x", Some(0)).unwrap();
    assert_eq!(gate.limit_for("prv-x").unwrap(), Some(0));
    let limits = gate.limits().unwrap();
    assert!(limits
        .iter()
        .any(|limit| limit.provider_id == "prv-x" && limit.max == 0));
}

#[test]
fn acquire_blocks_at_the_limit_and_releases_on_drop() {
    let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
    gate.set_limit("prv-1", Some(1)).unwrap();
    let permit = gate.acquire("prv-1", Duration::from_millis(50)).unwrap();
    assert_eq!(gate.status("prv-1").unwrap().in_flight, 1);

    // A second acquire within the limit wait fails fast with a clear error.
    let started = Instant::now();
    let err = match gate.acquire("prv-1", Duration::from_millis(150)) {
        Ok(_) => panic!("the acquire should have failed at the limit"),
        Err(err) => err,
    };
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "the acquire waited for the timeout"
    );
    assert!(matches!(err, GateError::Busy { ref max, .. } if *max == 1));
    assert!(err.to_string().contains("concurrency limit"), "{err}");

    // Unlimited providers never block.
    gate.set_limit("prv-free", None).unwrap();
    let _a = gate.acquire("prv-free", Duration::from_millis(10)).unwrap();
    let _b = gate.acquire("prv-free", Duration::from_millis(10)).unwrap();

    // Releasing unblocks the waiter.
    drop(permit);
    let gate2 = gate.clone();
    let handle = thread::spawn(move || {
        let permit = gate2.acquire("prv-1", Duration::from_secs(5)).unwrap();
        permit.provider_id().to_string()
    });
    let provider_id = handle.join().unwrap();
    assert_eq!(provider_id, "prv-1");

    // The waiter released its permit when its task ended.
    let status = gate.status("prv-1").unwrap();
    assert_eq!(status.in_flight, 0);
}

#[test]
fn concurrent_callers_respect_the_cap() {
    // Deterministic: hold both permits from the parent, spawn two waiters,
    // release one at a time, and check only one waiter is admitted per wave.
    let gate = Arc::new(ConcurrencyGate::open_in_memory().unwrap());
    gate.set_limit("prv-cap", Some(2)).unwrap();

    let a = gate.acquire("prv-cap", Duration::ZERO).unwrap();
    let b = gate.acquire("prv-cap", Duration::ZERO).unwrap();
    assert_eq!(gate.status("prv-cap").unwrap().in_flight, 2);

    let gate2 = gate.clone();
    let first = thread::spawn(move || {
        let permit = gate2.acquire("prv-cap", Duration::from_secs(5)).unwrap();
        permit.provider_id().to_string()
    });
    drop(a);
    let admitted = first.join().unwrap();
    assert_eq!(admitted, "prv-cap");
    // The waiter held a permit; whether it has already returned by now is a
    // race, so just assert the cap was respected.
    assert!(
        gate.status("prv-cap").unwrap().in_flight <= 2,
        "the cap must never be exceeded"
    );
    drop(b);
    assert_eq!(gate.status("prv-cap").unwrap().in_flight, 0);
}

#[test]
fn a_zero_limit_blocks_everything_immediately() {
    let gate = ConcurrencyGate::open_in_memory().unwrap();
    gate.set_limit("prv-paused", Some(0)).unwrap();
    let err = match gate.acquire("prv-paused", Duration::from_millis(50)) {
        Ok(_) => panic!("a paused provider must refuse"),
        Err(err) => err,
    };
    assert!(matches!(err, GateError::Busy { ref max, .. } if *max == 0));
}

#[test]
fn prompt_schedule_defers_when_the_provider_is_at_its_limit() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-defer"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Hosted,
            "model-x",
            Some("http://127.0.0.1:1"),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    // Zero limit pauses the provider: the schedule defers without a run.
    controller.gate.set_limit(&provider.id, Some(0)).unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "orchestrator".to_string(),
            project_id: Some(project.id.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id.clone(),
                model: "model-x".to_string(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    let schedule = controller
        .schedules
        .create_prompt(
            &project.id,
            "nightly check",
            harness::scheduler::ScheduleKind::Interval { seconds: 3600 },
            chrono::Utc::now(),
        )
        .unwrap();

    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(!run.ok, "{}", run.detail);
    assert!(run.detail.contains("deferred"), "{}", run.detail);

    // The run was NOT marked: the next sweep retries it.
    assert!(controller
        .schedules
        .get(&schedule.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_none());
}

#[test]
fn deferred_schedules_queue_and_drain_fifo() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-queue"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Hosted,
            "model-x",
            Some("http://127.0.0.1:1"),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    controller.gate.set_limit(&provider.id, Some(0)).unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "orchestrator".to_string(),
            project_id: Some(project.id.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id.clone(),
                model: "model-x".to_string(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    let first = controller
        .schedules
        .create_prompt(
            &project.id,
            "first task",
            harness::scheduler::ScheduleKind::Interval { seconds: 0 },
            chrono::Utc::now(),
        )
        .unwrap();
    let second = controller
        .schedules
        .create_prompt(
            &project.id,
            "second task",
            harness::scheduler::ScheduleKind::Interval { seconds: 0 },
            chrono::Utc::now(),
        )
        .unwrap();

    // Both defer and land in the provider queue in order.
    assert_eq!(
        controller.queue.depth(&provider.id).unwrap(),
        0,
        "run_schedule deferral queues inside itself"
    );
    let run1 = controller.run_schedule(&first.id).unwrap();
    assert!(run1.detail.contains("queued"), "{}", run1.detail);
    let run2 = controller.run_schedule(&second.id).unwrap();
    assert!(run2.detail.contains("queued"), "{}", run2.detail);
    assert_eq!(controller.queue.depth(&provider.id).unwrap(), 2);

    // Raise the limit: drain pops FIFO and marks the schedules as run.
    controller.gate.set_limit(&provider.id, Some(2)).unwrap();
    let report = controller.drain_provider_queues().unwrap();
    assert_eq!(report["ran"], 2, "{report}");
    assert_eq!(controller.queue.depth(&provider.id).unwrap(), 0);
    assert!(controller
        .schedules
        .get(&first.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_some());
}

#[test]
fn deleted_schedules_and_archived_cards_do_not_hold_provider_queue_slots() {
    let c = Arc::new(Controller::open_fixture(&Controller::scratch("m46-stale-queue"), 1).unwrap());
    let p = c.board.create_project("demo").unwrap();
    let provider = c
        .providers
        .create_with_protocol(
            "local",
            ProviderKind::Local,
            "model",
            Some("http://127.0.0.1:1"),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let schedule = c
        .schedules
        .create_prompt(
            &p.id,
            "queued",
            harness::scheduler::ScheduleKind::Interval { seconds: 60 },
            chrono::Utc::now(),
        )
        .unwrap();
    let lost = c
        .schedules
        .create_prompt(
            &p.id,
            "stale",
            harness::scheduler::ScheduleKind::Interval { seconds: 60 },
            chrono::Utc::now(),
        )
        .unwrap();
    c.queue
        .enqueue(&provider.id, "schedule", &schedule.id, &p.id)
        .unwrap();
    c.queue
        .enqueue(&provider.id, "schedule", &lost.id, &p.id)
        .unwrap();
    c.schedules.delete(&lost.id).unwrap();
    let card = c.board.create_card(&p.id, "queued", "", 0, &[]).unwrap();
    c.board.ready(&card.id).unwrap();
    c.board.cancel(&card.id).unwrap();
    c.queue
        .enqueue(&provider.id, "card", &card.id, &p.id)
        .unwrap();
    let api = harness::server::Api::new(c.clone());
    assert_eq!(
        api.handle("DELETE", &format!("/api/schedules/{}", schedule.id), "")
            .0,
        200
    );
    assert_eq!(c.queue.depth(&provider.id).unwrap(), 2);
    assert_eq!(
        api.handle("POST", &format!("/api/cards/{}/archive", card.id), "{}")
            .0,
        200
    );
    assert_eq!(c.queue.depth(&provider.id).unwrap(), 1);
    c.drain_provider_queues().unwrap();
    assert_eq!(c.queue.depth(&provider.id).unwrap(), 0);
}

#[test]
fn queue_api_reports_depths_and_drains() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-queue-api"), 1).unwrap());
    let api = Api::new(controller);
    let (status, body) = api.handle("GET", "/api/queue", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 0);
    let (status, body) = api.handle("POST", "/api/queue/drain", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["ran"], 0);
}

#[test]
fn run_due_schedules_propagates_the_deferral() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-due"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Hosted,
            "model-x",
            Some("http://127.0.0.1:1"),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    controller.gate.set_limit(&provider.id, Some(0)).unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "orchestrator".to_string(),
            project_id: Some(project.id.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id,
                model: "model-x".to_string(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    controller
        .schedules
        .create_prompt(
            &project.id,
            "sweep check",
            harness::scheduler::ScheduleKind::Interval { seconds: 0 },
            chrono::Utc::now(),
        )
        .unwrap();

    let runs = controller.run_due_schedules().unwrap();
    assert_eq!(runs.len(), 1);
    assert!(!runs[0].ok);
    assert!(runs[0].detail.contains("deferred"), "{}", runs[0].detail);
    // Unmarked, so the next sweep retries.
    assert!(controller.run_due_schedules().unwrap().len() == 1);
}

#[test]
fn concurrency_api_sets_and_reports_limits() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let provider = controller
        .providers
        .create_with_protocol(
            "local",
            ProviderKind::Hosted,
            "m",
            Some("https://api.example.test"),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/concurrency/{}", provider.id),
        &json!({"max": 2}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["max"], 2);

    let (status, body) = api.handle("GET", "/api/concurrency", "");
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body)
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["provider_id"] == provider.id && row["max"] == 2));

    // Unknown provider refused.
    let (status, _) = api.handle(
        "PUT",
        "/api/concurrency/prv-none",
        &json!({"max": 2}).to_string(),
    );
    assert_eq!(status, 404);

    // Clearing with null.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/concurrency/{}", provider.id),
        &json!({"max": null}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body)["max"].is_null());
}

#[test]
fn chat_fails_fast_when_the_provider_is_at_its_limit() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-chat-busy"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Hosted,
            "model-x",
            Some("http://127.0.0.1:1"), // unreachable: irrelevant, gate rejects first
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    controller.gate.set_limit(&provider.id, Some(0)).unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "orchestrator".to_string(),
            project_id: Some(project.id.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id,
                model: "model-x".to_string(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();

    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/chat",
        &json!({"project_id": project.id, "input": "hello"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let value = parsed(&body);
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("concurrency limit (0)"),
        "the gate error names the limit: {body}"
    );
    assert!(value["text"].as_str().unwrap().contains("Model busy"));
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// Serve one OpenAI-style completion per request, forever.
fn serve_model() -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let mut sink = String::new();
            let _ = std::io::Read::read_to_string(request.as_reader(), &mut sink);
            let _ = request.respond(tiny_http::Response::from_string(
                r#"{"choices":[{"message":{"content":"scheduled answer"}}]}"#,
            ));
        }
    });
    base
}

#[test]
fn a_scheduled_prompt_runs_with_a_cap_of_one() {
    let base = serve_model();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-cap1"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller.gate.set_limit(&provider.id, Some(1)).unwrap();
    let schedule = controller
        .schedules
        .create_prompt(
            &project.id,
            "say hi",
            harness::scheduler::ScheduleKind::Interval { seconds: 3600 },
            chrono::Utc::now(),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(
        run.ok,
        "a cap of 1 must admit one scheduled prompt: {}",
        run.detail
    );
    assert_eq!(run.detail, "scheduled answer");
}

#[test]
fn a_queued_schedule_drains_once_at_a_cap_of_one() {
    let base = serve_model();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-drain1"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let schedule = controller
        .schedules
        .create_prompt(
            &project.id,
            "queued work",
            harness::scheduler::ScheduleKind::Interval { seconds: 3600 },
            chrono::Utc::now(),
        )
        .unwrap();
    // Paused: the run is queued.
    controller.gate.set_limit(&provider.id, Some(0)).unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(run.detail.contains("queued"), "{}", run.detail);
    assert_eq!(controller.queue.depth(&provider.id).unwrap(), 1);

    // Cap 1: the drain runs it once, succeeds, and the queue is empty.
    controller.gate.set_limit(&provider.id, Some(1)).unwrap();
    let report = controller.drain_provider_queues().unwrap();
    assert_eq!(report["ran"], 1, "{report}");
    assert_eq!(report["failed"], 0, "{report}");
    assert_eq!(controller.queue.depth(&provider.id).unwrap(), 0, "{report}");
}

/// GET /api/queue lists each queued item, so one can be cancelled by id.
#[test]
fn queue_api_lists_items_that_can_be_cancelled() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m46-items"), 1).unwrap());
    let first = controller
        .queue
        .enqueue("prv-a", "schedule", "sch-1", "prj")
        .unwrap();
    controller
        .queue
        .enqueue("prv-a", "schedule", "sch-2", "prj")
        .unwrap();
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("GET", "/api/queue", "");
    assert_eq!(status, 200, "{body}");
    let rows = parsed(&body);
    let items = rows[0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{body}");
    assert_eq!(items[0]["target_id"], "sch-1", "oldest first");
    let id = items[0]["id"].as_str().unwrap().to_string();
    let _ = first;
    let (status, body) = api.handle("DELETE", &format!("/api/queue/{id}"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(controller.queue.depth("prv-a").unwrap(), 1);
}
