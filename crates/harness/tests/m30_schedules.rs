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
fn running_a_card_schedule_readies_and_dispatches_it() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m30-card"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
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
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        harness::board::CardStatus::Running,
        "a scheduled card must be reserved by dispatch"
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
    assert_eq!(parsed(&body)["ok"], true, "{body}");
    let (status, _) = api.handle("POST", "/api/schedules/run-due", "");
    assert_eq!(status, 200);
}
