//! M7.1/M7.2 acceptance: the web board uses the same API operations as the
//! CLI, and a missing check never displays as passed.

use harness::controller::Controller;
use harness::server::{check_display, Api};
use serde_json::Value;
use std::sync::Arc;

fn json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn web_api_matches_cli_board_operations() {
    let dir = Controller::scratch("m7-api");
    let controller = Arc::new(Controller::open_fixture(&dir, 2).unwrap());
    let api = Api::new(controller.clone());

    let (status, body) = api.handle("GET", "/api/health", "");
    assert_eq!(status, 200);
    assert_eq!(json(&body)["status"], "ok");

    let (status, body) = api.handle("POST", "/api/projects", r#"{"name":"web"}"#);
    assert_eq!(status, 201);
    let project_id = json(&body)["id"].as_str().unwrap().to_string();

    let path = format!("/api/projects/{project_id}/cards");
    let (status, body) = api.handle(
        "POST",
        &path,
        r#"{"title":"feature","body":"x","priority":4,"dependencies":[]}"#,
    );
    assert_eq!(status, 201);
    let card_id = json(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(json(&body)["status"], "draft");

    let (_, inspected) = api.handle("POST", &format!("/api/cards/{card_id}/inspect"), "");
    assert_eq!(json(&inspected)["status"], "draft");
    let (_, attempts) = api.handle("GET", &format!("/api/cards/{card_id}/attempts"), "");
    assert_eq!(json(&attempts).as_array().unwrap().len(), 0);

    let (status, ready) = api.handle("POST", &format!("/api/cards/{card_id}/ready"), "");
    assert_eq!(status, 200);
    assert_eq!(json(&ready)["status"], "ready");

    let (_, board) = api.handle("GET", &format!("/api/board?project={project_id}"), "");
    assert_eq!(json(&board)["cards"].as_array().unwrap().len(), 1);
    assert_eq!(json(&board)["decisions"][0]["decision"], "reserved");

    let (_, tick) = api.handle(
        "POST",
        "/api/tick",
        &format!(r#"{{"project_id":"{project_id}","external_worker":true}}"#),
    );
    assert_eq!(json(&tick)["reserved"][0], card_id);

    let (_, events) = api.handle("GET", &format!("/api/cards/{card_id}/events"), "");
    let events_value = json(&events);
    let kinds: Vec<&str> = events_value
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"card.inspected"));
    assert!(kinds.contains(&"card.dispatched"));

    let (_, body) = api.handle("GET", "/api/runs", "");
    let runs = json(&body);
    let run_id = runs[0]["id"].as_str().unwrap();
    assert_eq!(runs[0]["card_id"], card_id);
    for (action, body) in [
        ("heartbeat", r#"{"note":"external worker active"}"#),
        ("terminal", r#"{"kind":"review"}"#),
    ] {
        let (status, body) = api.handle("POST", &format!("/api/runs/{run_id}/{action}"), body);
        assert_eq!(status, 200, "{body}");
    }
    let (_, body) = api.handle("GET", &format!("/api/cards/{card_id}"), "");
    assert_eq!(json(&body)["status"], "review");
}

#[test]
fn missing_check_never_displays_as_passed() {
    let dir = Controller::scratch("m7-check");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("checks").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "c", "", 0, &[])
        .unwrap();

    let (_, body) = api.handle("GET", &format!("/api/checks/{}", card.id), "");
    assert!(json(&body).as_array().unwrap().is_empty());
    assert_eq!(check_display(None), "not_run");
    assert_eq!(
        check_display(Some(harness::verifier::CheckOutcome::NotRun)),
        "not_run"
    );
    assert_eq!(
        check_display(Some(harness::verifier::CheckOutcome::Passed)),
        "passed"
    );
}
