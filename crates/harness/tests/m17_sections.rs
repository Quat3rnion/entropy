//! Custom board sections and card moves through the API.

use harness::board::CardStatus;
use harness::controller::Controller;
use harness::sections::SectionStore;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn sections_persist_and_can_be_deleted() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m17-sections-{}.db", Uuid::new_v4()));
    {
        let store = SectionStore::open(&path).unwrap();
        let section = store
            .create("demo", "Intake", CardStatus::Triage, 10)
            .unwrap();
        assert_eq!(section.name, "Intake");
        assert_eq!(store.list("demo").unwrap().len(), 1);
        assert!(store.create("demo", "", CardStatus::Todo, 1).is_err());
    }
    {
        let reopened = SectionStore::open(&path).unwrap();
        let sections = reopened.list("demo").unwrap();
        assert_eq!(sections[0].name, "Intake");
        reopened.delete(&sections[0].id).unwrap();
        assert!(reopened.list("demo").unwrap().is_empty());
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn section_and_move_endpoints_work() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m17-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("sections").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "c", "", 0, &[])
        .unwrap();

    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{}/sections", project.id),
        &json!({"name":"Triage queue","status":"triage","position":1}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let section_id = parsed(&body)["id"].as_str().unwrap().to_string();

    let (status, body) = api.handle("GET", &format!("/api/projects/{}/sections", project.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)[0]["name"], "Triage queue");

    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{}/move", card.id),
        &json!({"status":"ready"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["status"], "ready");
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        CardStatus::Ready
    );

    let (status, _) = api.handle("DELETE", &format!("/api/sections/{section_id}"), "");
    assert_eq!(status, 200);
}
