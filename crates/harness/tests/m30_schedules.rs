//! Schedules execute cards or raw prompts and can be created from a card.

use chrono::{TimeDelta, Utc};
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::scheduler::{ScheduleKind, ScheduleStore, ScheduleTarget};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server, StatusCode};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn mock_model() -> (String, Arc<Mutex<usize>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let calls = Arc::new(Mutex::new(0));
    let sink = calls.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            *sink.lock().unwrap() += 1;
            let body = r#"{"choices":[{"message":{"content":"scheduled answer"}}],"usage":{"prompt_tokens":8,"completion_tokens":3}}"#;
            if request
                .respond(Response::from_string(body).with_status_code(StatusCode(200)))
                .is_err()
            {
                break;
            }
        }
    });
    (base, calls)
}

#[test]
fn prompt_schedules_are_stored_and_due() {
    let store = ScheduleStore::open_in_memory().unwrap();
    let schedule = store
        .create_prompt(
            "demo",
            "summarise the release",
            ScheduleKind::Interval { seconds: 3600 },
            Utc::now(),
        )
        .unwrap();
    assert_eq!(
        schedule.target,
        ScheduleTarget::Prompt {
            text: "summarise the release".to_string()
        }
    );
    assert!(store.get(&schedule.id).unwrap().is_some());
    let soon = store.due(Utc::now() + TimeDelta::seconds(7200)).unwrap();
    assert_eq!(soon.len(), 1);
    let run = store.mark_run(&schedule.id, Utc::now()).unwrap();
    assert!(run.next_at > Utc::now());
    assert!(run.last_at.is_some());
}

#[test]
fn a_scheduled_prompt_cannot_run_the_native_dispatch_command() {
    let controller =
        Controller::open_fixture(&Controller::scratch("m30-prompt-dispatch"), 1).unwrap();
    let project = controller.board.create_project("demo").unwrap();
    let repo = harness::fixture::DisposableRepo::new("m30-prompt-dispatch");
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "keep Ready", "", 0, &[])
        .unwrap();
    controller.board.ready(&card.id).unwrap();
    let schedule = controller
        .schedules
        .create_prompt(
            &project.id,
            "/dispatch",
            ScheduleKind::Interval { seconds: 60 },
            Utc::now(),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(!run.ok && run.detail.contains("operator"), "{run:?}");
    assert!(controller.board.attempts(&card.id).unwrap().is_empty());
}

#[test]
fn a_card_schedule_refreshes_an_expired_spending_hold() {
    let controller = Controller::open_fixture(&Controller::scratch("m30-spend-hold"), 1).unwrap();
    let project = controller.board.create_project("demo").unwrap();
    let repo = harness::fixture::DisposableRepo::new("m30-spend-hold");
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "resume eligible work", "", 0, &[])
        .unwrap();
    controller.board.ready(&card.id).unwrap();
    controller
        .board
        .force_block(
            &card.id,
            harness::board::BlockKind::SpendingLimit,
            "prior spending cap",
        )
        .unwrap();
    let schedule = controller
        .schedules
        .create(
            &card.id,
            &project.id,
            ScheduleKind::Interval { seconds: 60 },
            Utc::now(),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(run.ok, "{run:?}");
    assert_eq!(controller.board.attempts(&card.id).unwrap().len(), 1);
}

#[test]
fn a_card_schedule_stays_due_when_project_capacity_is_full() {
    let controller =
        Controller::open_fixture(&Controller::scratch("m30-capacity-wait"), 1).unwrap();
    let project = controller.board.create_project("demo").unwrap();
    let repo = harness::fixture::DisposableRepo::new("m30-capacity-wait");
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let busy = controller
        .board
        .create_card(&project.id, "occupied", "", 0, &[])
        .unwrap();
    controller.board.ready(&busy.id).unwrap();
    assert_eq!(
        controller.tick_external(&project.id).unwrap().reserved,
        [busy.id]
    );
    let card = controller
        .board
        .create_card(&project.id, "scheduled", "", 0, &[])
        .unwrap();
    let schedule = controller
        .schedules
        .create(
            &card.id,
            &project.id,
            ScheduleKind::Interval { seconds: 60 },
            Utc::now() - TimeDelta::seconds(120),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(
        !run.ok && run.detail.starts_with("deferred:") && run.detail.contains("capacity full"),
        "{run:?}"
    );
    assert!(controller
        .schedules
        .get(&schedule.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_none());
    controller
        .schedules
        .set_enabled(&schedule.id, false)
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(
        !run.ok && run.detail.starts_with("not retried:") && run.detail.contains("disabled"),
        "{run:?}"
    );
    assert!(controller
        .schedules
        .get(&schedule.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_none());
}

#[test]
fn a_card_schedule_stays_due_when_provider_is_busy_or_queued() {
    let controller =
        Controller::open_fixture(&Controller::scratch("m30-provider-wait"), 1).unwrap();
    let project = controller.board.create_project("demo").unwrap();
    let repo = harness::fixture::DisposableRepo::new("m30-provider-wait");
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "scheduled", "", 0, &[])
        .unwrap();
    let (base, _) = mock_model();
    let provider = controller
        .providers
        .create_with_protocol(
            "local",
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
        .create(
            &card.id,
            &project.id,
            ScheduleKind::Interval { seconds: 60 },
            Utc::now() - TimeDelta::seconds(120),
        )
        .unwrap();
    let held = controller.gate.try_acquire(&provider.id).unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(
        !run.ok
            && run
                .detail
                .starts_with("deferred: Waiting for provider capacity"),
        "{run:?}"
    );
    drop(held);
    let other = controller
        .board
        .create_card(&project.id, "queued ahead", "", 0, &[])
        .unwrap();
    controller.board.ready(&other.id).unwrap();
    let queued = controller
        .queue
        .enqueue(&provider.id, "card", &other.id, &project.id)
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(
        !run.ok
            && run
                .detail
                .starts_with("deferred: Waiting for the local provider queue"),
        "{run:?}"
    );
    assert!(controller
        .schedules
        .get(&schedule.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_none());
    controller.queue.remove(&queued.id).unwrap();
    assert!(controller.run_schedule(&schedule.id).unwrap().ok);
    assert!(controller
        .schedules
        .get(&schedule.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_some());
}

#[test]
fn running_a_prompt_schedule_calls_the_model() {
    let (base, calls) = mock_model();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m30-prompt"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    std::env::set_var("ENTROPY_M30_TOKEN", "token");
    let provider = controller
        .providers
        .create_with_protocol(
            "local",
            ProviderKind::Hosted,
            "model-x",
            Some(&base),
            AuthSource::Env {
                var: "ENTROPY_M30_TOKEN".to_string(),
            },
            ProviderProtocol::OpenAI,
        )
        .unwrap();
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
    let schedule = controller
        .schedules
        .create_prompt(
            &project.id,
            "say hello",
            ScheduleKind::Interval { seconds: 3600 },
            Utc::now(),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    std::env::remove_var("ENTROPY_M30_TOKEN");
    assert!(run.ok, "{}", run.detail);
    assert_eq!(run.detail, "scheduled answer");
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(controller
        .schedules
        .get(&schedule.id)
        .unwrap()
        .unwrap()
        .last_at
        .is_some());
}

#[test]
fn running_a_card_schedule_starts_the_owner_agent() {
    let (base, calls) = mock_model();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m30-card"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let repo = harness::fixture::DisposableRepo::new("m30-card");
    std::fs::write(
        repo.root.join("Cargo.toml"),
        "[package]\nname = \"scheduled-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\npath = \"app.rs\"\n",
    )
    .unwrap();
    repo.git_ok(&["add", "Cargo.toml"]);
    repo.git_ok(&["commit", "-q", "-m", "add fixture manifest"]);
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "fixture",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&harness::model_routing::ModelRoute {
            key: "worker".into(),
            project_id: Some(project.id.clone()),
            primary: harness::model_routing::ModelTarget {
                provider_id: provider.id,
                model: "model-x".into(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "Scheduled work", "body", 3, &[])
        .unwrap();
    let schedule = controller
        .schedules
        .create(
            &card.id,
            &project.id,
            ScheduleKind::Interval { seconds: 3600 },
            Utc::now(),
        )
        .unwrap();
    let run = controller.run_schedule(&schedule.id).unwrap();
    assert!(run.ok, "{}", run.detail);
    assert!(run.detail.contains(&card.id));
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        harness::board::CardStatus::Review,
        "{:?}",
        controller.board.events(&card.id).unwrap()
    );
    let sessions = controller.sessions.list(Some(&project.id)).unwrap();
    assert!(
        sessions.iter().any(|session| {
            session.card_id.as_deref() == Some(&card.id)
                && session.profile_id == "general"
                && session.agent == "worker"
        }),
        "{sessions:?}"
    );
}

#[test]
fn agents_can_create_and_manage_schedules() {
    use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
    use std::path::PathBuf;

    let registry = ToolRegistry::builtins();
    assert!(registry.names().contains(&"schedule"));
    let store = Arc::new(ScheduleStore::open_in_memory().unwrap());
    let ctx = ToolContext {
        root: PathBuf::from("/arboretum/entropy-schedule-tool"),
        workspace: Arc::new(harness::workspace::Workspace::new(PathBuf::from(
            "/arboretum/entropy-schedule-tool",
        ))),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            schedules: Some(store.clone()),
            project: Some("demo".to_string()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    let (status, body) = registry
        .call(
            "schedule",
            &json!({
                "action":"create",
                "target":{"type":"prompt","text":"nightly check"},
                "kind":{"type":"interval","seconds":3600}
            }),
            &ctx,
            &egress,
        )
        .map(|result| (200, result.output))
        .unwrap_or_else(|err| (400, err.to_string()));
    assert_eq!(status, 200, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(store.list(None).unwrap().len(), 1);

    let listed = registry
        .call("schedule", &json!({"action":"list"}), &ctx, &egress)
        .unwrap();
    assert_eq!(parsed(&listed.output).as_array().unwrap().len(), 1);

    let disabled = registry
        .call(
            "schedule",
            &json!({"action":"enable","id":id,"enabled":false}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert_eq!(parsed(&disabled.output)["enabled"], false);

    // The explicit disable action turns a schedule off too.
    let enabled = registry
        .call(
            "schedule",
            &json!({"action":"enable","id":id,"enabled":true}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert_eq!(parsed(&enabled.output)["enabled"], true);
    let disabled = registry
        .call(
            "schedule",
            &json!({"action":"disable","id":id}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert_eq!(parsed(&disabled.output)["enabled"], false);

    let denied = registry.call(
        "schedule",
        &json!({
            "action":"create","project_id":"other",
            "target":{"type":"prompt","text":"bad"},
            "kind":{"type":"interval","seconds":60}
        }),
        &ctx,
        &egress,
    );
    assert!(
        denied.is_err(),
        "agent must not schedule outside its project"
    );
}

#[test]
fn manual_schedule_run_requires_the_controller_tool_loop() {
    use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
    use std::path::PathBuf;

    let registry = ToolRegistry::builtins();
    let store = Arc::new(ScheduleStore::open_in_memory().unwrap());
    let ctx = ToolContext {
        root: PathBuf::from("/arboretum/entropy-schedule-tool"),
        workspace: Arc::new(harness::workspace::Workspace::new(PathBuf::from(
            "/arboretum/entropy-schedule-tool",
        ))),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            schedules: Some(store.clone()),
            project: Some("demo".to_string()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    let created = registry
        .call(
            "schedule",
            &json!({
                "action":"create",
                "target":{"type":"prompt","text":"manual run probe"},
                "kind":{"type":"interval","seconds":3600}
            }),
            &ctx,
            &egress,
        )
        .map(|result| result.output)
        .unwrap();
    let id = parsed(&created)["id"].as_str().unwrap().to_string();
    let before = store.get(&id).unwrap().unwrap();
    let err = registry
        .call("schedule", &json!({"action":"run","id":id}), &ctx, &egress)
        .unwrap_err();
    assert!(err.to_string().contains("tool loop"), "{err}");
    let after = store.get(&id).unwrap().unwrap();
    assert_eq!(
        after.next_at, before.next_at,
        "a manual run must not advance the schedule without dispatching"
    );
    assert_eq!(after.last_at, before.last_at);
}

#[test]
fn schedules_can_be_created_from_a_card_and_run_through_the_api() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m30-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("demo").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "Nightly", "body", 3, &[])
        .unwrap();

    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{}/schedule", card.id),
        &json!({"kind":{"type":"interval","seconds":3600}}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(parsed(&body)["target"]["type"], "card");

    let (status, body) = api.handle(
        "POST",
        "/api/schedules",
        &json!({
            "project_id": project.id,
            "target": {"type":"prompt","text":"check the build"},
            "kind": {"type":"interval","seconds":3600}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    assert_eq!(parsed(&body)["target"]["type"], "prompt");

    let (status, body) = api.handle("POST", &format!("/api/schedules/{id}/run"), "");
    assert_eq!(status, 200, "{body}");
    let run = parsed(&body);
    assert_eq!(run["ok"], false, "{body}");
    let reason = run["detail"].as_str().unwrap();
    assert!(reason.contains("no enrolled directory"), "{reason}");
    let (status, body) = api.handle("GET", &format!("/api/cards/{}/events", card.id), "");
    assert_eq!(status, 200, "{body}");
    assert!(
        parsed(&body)
            .as_array()
            .unwrap()
            .iter()
            .any(|event| { event["kind"] == "schedule.card_failed" && event["detail"] == reason }),
        "{body}"
    );
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        harness::board::CardStatus::Ready
    );
    assert!(controller.board.attempts(&card.id).unwrap().is_empty());
    let (status, _) = api.handle("POST", "/api/schedules/run-due", "");
    assert_eq!(status, 200);
}
