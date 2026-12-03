//! Typed workflow routes must not be swallowed by the generic card action.

use harness::board::CardStatus;
use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn value(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn typed_workflow_actions_are_reachable() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m15-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("workflow").unwrap();
    let card = controller
        .board
        .create_triage_card(&project.id, "specify me", "", 1)
        .unwrap();
    assert_eq!(card.status, CardStatus::Triage);

    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{}/specify", card.id),
        &json!({"goal":"do it","approach":"carefully","acceptance":"green"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(value(&body)["status"], "todo");

    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{}/block", card.id),
        &json!({"kind":"needs_input","reason":"need a decision"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(value(&body)["status"], "blocked");

    let (status, body) = api.handle("POST", &format!("/api/cards/{}/unblock", card.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(value(&body)["status"], "ready");

    let (status, _) = api.handle(
        "POST",
        &format!("/api/cards/{}/block", card.id),
        &json!({"kind":"needs_input","reason":"still blocked"}).to_string(),
    );
    assert_eq!(status, 200);
    let (status, body) = api.handle("POST", &format!("/api/cards/{}/archive", card.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(value(&body)["status"], "archived");
}

#[test]
fn legacy_card_actions_still_work() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m15-legacy-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("legacy").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "c", "", 0, &[])
        .unwrap();
    let (status, body) = api.handle("POST", &format!("/api/cards/{}/ready", card.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(value(&body)["status"], "ready");
}
