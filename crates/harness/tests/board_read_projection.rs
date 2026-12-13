//! Audit 1.12 (t_d41b4341): GET /api/board is a read-only, consistent
//! projection. Repeated viewer reads cannot change cards or events, and a
//! failed read is reported as unavailable instead of an empty board.

use harness::board::CardStatus;
use harness::controller::Controller;
use harness::server::Api;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

fn json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// One specified Todo card (promotable by the old read path) and one Ready
/// card in the same project.
fn fixture() -> (Arc<Controller>, PathBuf, String, String, String) {
    let dir = Controller::scratch("board-projection");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("viewer").unwrap();
    let todo = controller
        .board
        .create_triage_card(&project.id, "todo", "body", 3)
        .unwrap();
    controller
        .board
        .specify_card(&todo.id, "goal", "approach", "acceptance")
        .unwrap();
    assert_eq!(
        controller.board.card(&todo.id).unwrap().status,
        CardStatus::Todo
    );
    let ready = controller
        .board
        .create_card(&project.id, "ready", "body", 3, &[])
        .unwrap();
    controller.board.ready(&ready.id).unwrap();
    (controller, dir, project.id, todo.id, ready.id)
}

#[test]
fn repeated_viewer_gets_change_no_cards_or_events() {
    let (controller, _dir, project_id, todo_id, ready_id) = fixture();
    let api = Api::new(controller.clone());
    let path = format!("/api/board?project={project_id}");
    let events_before = controller.board.all_events().unwrap();

    let mut first: Option<Value> = None;
    for _ in 0..3 {
        let (status, body) = api.handle("GET", &path, "");
        assert_eq!(status, 200, "{body}");
        let payload = json(&body);
        // One consistent projection: every reserved decision names a card
        // that the same payload shows as ready.
        for decision in payload["decisions"].as_array().unwrap() {
            if decision["decision"] == "reserved" {
                let card = payload["cards"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|c| c["id"] == decision["card_id"])
                    .unwrap_or_else(|| panic!("reserved card missing from payload"));
                assert_eq!(card["status"], "ready", "inconsistent projection: {body}");
            }
        }
        if let Some(first) = &first {
            assert_eq!(*first, payload, "repeated GET changed the board");
        } else {
            first = Some(payload);
        }
    }

    // The read promoted nothing and wrote nothing.
    assert_eq!(
        controller.board.card(&todo_id).unwrap().status,
        CardStatus::Todo,
        "a viewer GET promoted a card"
    );
    assert_eq!(
        controller.board.all_events().unwrap(),
        events_before,
        "a viewer GET wrote events"
    );
    // The decision set is honest about the un-promoted Todo card and still
    // reserves the genuinely Ready card from the same snapshot.
    let payload = first.unwrap();
    let waiting: Vec<&Value> = payload["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["card_id"] == todo_id)
        .collect();
    assert_eq!(waiting.len(), 1, "todo card has no decision: {payload}");
    assert_eq!(waiting[0]["decision"], "waiting");
    let reserved: Vec<&Value> = payload["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["card_id"] == ready_id)
        .collect();
    assert_eq!(reserved.len(), 1, "ready card has no decision: {payload}");
    assert_eq!(reserved[0]["decision"], "reserved");
}

#[test]
fn only_candidate_attempts_must_have_valid_completion_evidence() {
    let (controller, dir, project, todo, ready) = fixture();
    let api = Api::new(controller);
    let path = format!("/api/board?project={project}");
    let conn = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    conn.execute(
        "INSERT INTO attempts VALUES ('unrelated', ?1, 'done', 'bad json')",
        [&todo],
    )
    .unwrap();
    assert_eq!(api.handle("GET", &path, "").0, 200);
    let invalid = serde_json::json!({
        "id": "corrupt", "card_id": ready, "reserved_at": "2026-01-01T00:00:00Z",
        "finished_at": "invalid"
    });
    conn.execute(
        "INSERT INTO attempts VALUES ('corrupt', ?1, 'done', ?2)",
        [&ready, &invalid.to_string()],
    )
    .unwrap();
    assert_eq!(api.handle("GET", &path, "").0, 500);
}

#[test]
fn failed_board_read_reports_unavailable_not_empty() {
    let (controller, dir, project_id, _todo, _ready) = fixture();
    let api = Api::new(controller.clone());
    let path = format!("/api/board?project={project_id}");
    let (status, _) = api.handle("GET", &path, "");
    assert_eq!(status, 200);

    // Drop the cards table so the snapshot read fails. The live connection
    // notices the schema change on its next read.
    {
        let conn = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        conn.execute_batch("DROP TABLE cards;").unwrap();
    }

    let (status, body) = api.handle("GET", &path, "");
    assert_ne!(
        status, 200,
        "a failed read must not look like an empty board"
    );
    assert!(
        json(&body)["error"].is_string(),
        "failure must carry an error message: {body}"
    );
    let message = json(&body)["error"].as_str().unwrap().to_lowercase();
    assert!(
        !message.contains("sqlite") && !message.contains("table"),
        "internal storage error leaked over HTTP: {body}"
    );
}

#[test]
fn decision_only_fault_reports_unavailable() {
    let (controller, dir, project_id, _todo, _ready) = fixture();
    let api = Api::new(controller.clone());
    let path = format!("/api/board?project={project_id}");
    let (status, body) = api.handle("GET", &path, "");
    assert_eq!(status, 200, "{body}");

    // Drop only the attempts table: the cards read still works, but a
    // decision input cannot be read, so the whole projection must fail.
    {
        let conn = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        conn.execute_batch("DROP TABLE attempts;").unwrap();
    }

    let (status, body) = api.handle("GET", &path, "");
    assert_ne!(
        status, 200,
        "a decision-read failure must not look like an empty board"
    );
    assert!(
        json(&body)["error"].is_string(),
        "failure must carry an error message: {body}"
    );
    let message = json(&body)["error"].as_str().unwrap().to_lowercase();
    assert!(
        !message.contains("sqlite") && !message.contains("table"),
        "internal storage error leaked over HTTP: {body}"
    );
}
