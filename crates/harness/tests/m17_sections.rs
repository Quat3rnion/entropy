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
fn operator_recovers_recurrence_triage_without_replaying_attempts() {
    use harness::board::{Attempt, BlockKind};
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("recurrence-move"), 1).unwrap());
    let api = Api::new(controller.clone());
    let board = &controller.board;
    let project = board.create_project("recovery").unwrap();
    let original = board
        .create_card(&project.id, "Retry", "Keep this brief", 4, &[])
        .unwrap();
    let id = &original.id;
    board.ready(id).unwrap();
    for n in 0..2 {
        board.mark_running(id).unwrap();
        let attempt = Attempt {
            id: Uuid::new_v4().to_string(),
            card_id: id.clone(),
            reserved_at: chrono::Utc::now(),
            finished_at: None,
        };
        board.insert_attempt(&attempt).unwrap();
        board.retry_attempt(&attempt.id).unwrap();
        board
            .block_card(id, BlockKind::Transient, "worker stopped")
            .unwrap();
        if n == 0 {
            board.unblock_card(id).unwrap();
        }
    }
    assert_eq!(
        board.events(id).unwrap().last().unwrap().kind,
        "block.recurrence_triage"
    );
    let attempts = board.attempts(id).unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts.iter().all(|a| a.finished_at.is_some()));
    let mut settings = board.project_settings(&project.id).unwrap();
    settings.auto_dispatch = true;
    settings.auto_triage = true;
    settings.offline = true; // Exercise promotion but never start inference in this fixture.
    board.set_project_settings(&project.id, &settings).unwrap();
    controller.sweep_auto_work().unwrap();
    assert_eq!(board.card(id).unwrap().status, CardStatus::Triage);
    let db = board.conn_for_events().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM auto_triage_claims WHERE card_id=?1",
            [id],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT active FROM blocks WHERE card_id=?1", [id], |r| r
            .get::<_, bool>(
            0
        ))
        .unwrap(),
        false
    );
    drop(db);
    for _ in 0..2 {
        let (status, body) = api.handle(
            "POST",
            &format!("/api/cards/{id}/move"),
            r#"{"status":"todo"}"#,
        );
        assert_eq!(status, 200, "{body}");
    }
    let mut expected = original;
    expected.status = CardStatus::Todo;
    assert_eq!(board.card(&expected.id).unwrap(), expected);
    for _ in 0..2 {
        controller.sweep_auto_work().unwrap();
    }
    assert_eq!(board.card(&expected.id).unwrap().status, CardStatus::Ready);
    let events = board.events(&expected.id).unwrap();
    for kind in ["card.moved", "card.promoted"] {
        assert_eq!(events.iter().filter(|event| event.kind == kind).count(), 1);
    }
    assert_eq!(board.attempts(&expected.id).unwrap(), attempts);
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
fn operator_moves_use_real_blocks_and_require_action_owned_phases() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("operator-phases"), 1).unwrap());
    let board = &controller.board;
    let project = board.create_project("manual").unwrap();
    let card = board
        .create_card(&project.id, "Card", "Brief", 2, &[])
        .unwrap();
    let api = Api::new(controller.clone());
    let route = format!("/api/cards/{}/move", card.id);
    let move_to = |status: &str| api.handle("POST", &route, &json!({"status":status}).to_string());
    for (target, error) in [
        ("running", "worker"),
        ("review", "running"),
        ("done", "handoff"),
        ("plan_ready", "proposal"),
        ("unknown", "valid"),
    ] {
        let (code, body) = move_to(target);
        assert_eq!(code, 400);
        assert!(body.contains(error), "{body}");
        assert_eq!(board.card(&card.id).unwrap(), card);
    }
    for target in [
        "blocked", "paused", "blocked", "triage", "todo", "ready", "archived", "draft",
    ] {
        let (code, body) = move_to(target);
        assert_eq!(code, 200, "{body}");
        assert_eq!(parsed(&body)["status"], target);
    }
    board
        .force_block(&card.id, harness::board::BlockKind::SpendingLimit, "budget")
        .unwrap();
    assert!(move_to("todo").1.contains("spending limit"));
    assert_eq!(board.card(&card.id).unwrap().status, CardStatus::Blocked);
    // Use an independent idle card for dependency and reopen checks.
    let other = board
        .create_card(&project.id, "Dependent", "", 0, &[])
        .unwrap();
    let blocks = board.blocks(&card.id).unwrap();
    assert!(blocks
        .iter()
        .any(|b| b.kind == harness::board::BlockKind::NeedsInput && b.count == 2));
    assert!(board.unblock_card(&card.id).is_err());
    assert!(board.attempts(&card.id).unwrap().is_empty());

    let card = other;
    let route = format!("/api/cards/{}/move", card.id);
    let move_to = |status: &str| api.handle("POST", &route, &json!({"status":status}).to_string());
    let parent = board
        .create_card(&project.id, "Parent", "", 0, &[])
        .unwrap();
    board.link(&parent.id, &card.id).unwrap();
    assert!(move_to("ready").1.contains("unfinished dependency"));
    board.unlink(&parent.id, &card.id).unwrap();
    board.ready(&card.id).unwrap();
    board.mark_running(&card.id).unwrap();
    assert!(move_to("draft").1.contains("worker"));
    board.request_review(&card.id).unwrap();
    assert!(move_to("archived").1.contains("review controls"));
    board.set_completion_contract(&card.id, &["test"]).unwrap();
    board
        .complete_card(&card.id, "First result", r#"{"checks_passed":["test"]}"#)
        .unwrap();
    assert_eq!(move_to("ready").0, 200);
    assert!(board
        .events(&card.id)
        .unwrap()
        .iter()
        .any(|e| e.kind == "card.reopened" && e.detail.contains("First result")));
    board.mark_running(&card.id).unwrap();
    board.request_review(&card.id).unwrap();
    assert!(board.mark_done(&card.id).is_err());
    board
        .complete_card(&card.id, "Second result", r#"{"checks_passed":["test"]}"#)
        .unwrap();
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
