//! New management and context APIs are reachable through the controller.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn auth_commands_compaction_boards_and_schedules_are_exposed() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m19-api"), 1).unwrap());
    let api = Api::new(controller.clone());

    let (status, body) = api.handle(
        "POST",
        "/api/auth/password",
        &json!({"name":"operator","role":"owner","password":"correct horse"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle(
        "POST",
        "/api/auth/login",
        &json!({"name":"operator","password":"correct horse"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let token = parsed(&body)["token"].as_str().unwrap().to_string();
    let (status, _) = api.handle("GET", &format!("/api/auth/session?token={token}"), "");
    assert_eq!(status, 200);
    let (status, _) = api.handle(
        "POST",
        "/api/auth/revoke",
        &json!({"token":token}).to_string(),
    );
    assert_eq!(status, 200);

    let (status, body) = api.handle("GET", "/api/commands/catalog", "");
    assert_eq!(status, 200);
    assert!(!parsed(&body).as_array().unwrap().is_empty());
    let (status, body) = api.handle(
        "POST",
        "/api/commands/parse",
        &json!({"input":"/goal ship it"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["action"]["SetGoal"], "ship it");

    let messages = json!([{
        "id":"m1","role":"user","text":"a long instruction ".repeat(40),
        "images":0,"thinking":null,"protected":false
    }]);
    let (status, body) = api.handle(
        "POST",
        "/api/compaction",
        &json!({"messages":messages,"method":"soft","focus":"release"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["method"], "Soft");

    let (status, body) = api.handle("POST", "/api/boards", r#"{"slug":"main","name":"Main"}"#);
    assert_eq!(status, 201, "{body}");
    let (status, body) = api.handle("GET", "/api/boards/current", "");
    assert_eq!(status, 200, "{body}");

    let project = controller.board.create_project("schedule").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "c", "", 0, &[])
        .unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/schedules",
        &json!({"card_id":card.id,"project_id":project.id,"kind":{"type":"interval","seconds":3600}}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let (status, body) = api.handle("GET", &format!("/api/schedules?project={}", project.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1);
}
