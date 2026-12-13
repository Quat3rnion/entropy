//! 3.01 batch board metadata: one bounded, project-scoped summary replaces
//! the per-card owner/attempt reads. The owner is on card 81 of 100, beyond
//! any per-card display window, and a failed read is unavailable, not empty.
use harness::agents::{AgentDefinition, AgentScope};
use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;

fn get(api: &Api, path: &str, expected: u16) -> Value {
    let (status, body) = api.handle("GET", path, "");
    assert_eq!(status, expected, "{path}: {body}");
    serde_json::from_str(&body).unwrap()
}

/// Seeds one project with 100 cards. The 81st created card is a delegated
/// child owned by the named agent "x"; two cards carry one attempt each.
fn seeded() -> (Arc<Controller>, String, String, String) {
    let root = Controller::scratch("board-meta-batch");
    let controller = Arc::new(Controller::open_fixture(&root, 1).unwrap());
    let api = Api::new(controller.clone());
    let c = &api.controller;
    let project = c.board.create_project("Meta batch").unwrap().id;
    let mut def = AgentDefinition {
        name: "x".into(),
        soul_md: String::new(),
        system_prompt: "Review changes.".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec![],
        scope: AgentScope::Project(project.clone()),
    };
    c.create_named_agent(&def).unwrap();
    def.name = "parent".into();
    c.create_named_agent(&def).unwrap();
    let parent = c.board.create_card(&project, "Parent", "", 0, &[]).unwrap();
    for index in 0..79 {
        c.board
            .create_card(&project, &format!("Card {index}"), "", 0, &[])
            .unwrap();
    }
    let (status, body) = api.handle(
        "POST",
        &format!("/api/cards/{}/children", parent.id),
        &json!({"children": [{
            "title": "Owned review", "goal": "Review the batch contract.",
            "deliverable": "Summary", "owner": "x"
        }]})
        .to_string(),
    );
    assert_eq!(status, 201, "delegation failed: {body}");
    let owned: Value = serde_json::from_str(&body).unwrap();
    let owned_card = owned[0]["card_id"].as_str().unwrap().to_string();
    for index in 0..19 {
        c.board
            .create_card(&project, &format!("Tail {index}"), "", 0, &[])
            .unwrap();
    }
    let cards = c.board.cards(&project).unwrap();
    assert_eq!(cards.len(), 100, "fixture must seed exactly 100 cards");
    // One attempt each on the owned card and the first tail card.
    let conn = c.board.conn_for_events().unwrap();
    for (index, card) in [&owned_card, &cards[99].id].into_iter().enumerate() {
        conn.execute(
            "INSERT INTO attempts (id, card_id, status, payload) VALUES (?1, ?2, 'running', ?3)",
            (
                format!("attempt-{index}"),
                card,
                json!({
                    "id": format!("attempt-{index}"), "card_id": card,
                    "reserved_at": "2026-01-01T00:00:00Z", "finished_at": null
                })
                .to_string(),
            ),
        )
        .unwrap();
    }
    drop(conn);
    (controller, project, owned_card, parent.id)
}

#[test]
fn batch_summary_covers_every_card_and_finds_the_owner_beyond_the_window() {
    let (controller, project, owned_card, _parent) = seeded();
    let api = Api::new(controller);
    let payload = get(&api, &format!("/api/board/meta?project={project}"), 200);
    assert_eq!(payload["total"], 100, "coverage must count every card");
    let cards = payload["cards"].as_object().unwrap();
    assert_eq!(cards.len(), 100, "every card must have one entry");
    let owned: Vec<_> = cards
        .iter()
        .filter(|(_, entry)| entry["owner"].as_str().is_some_and(|o| !o.is_empty()))
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(owned, [owned_card.as_str()], "only card 81 is owned by x");
    assert_eq!(cards[&owned_card]["owner"], "x");
    let attempts: Vec<_> = cards
        .iter()
        .filter(|(_, entry)| entry["attempts"].as_u64().unwrap_or(0) > 0)
        .map(|(id, entry)| (id.as_str(), entry["attempts"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        attempts.len(),
        2,
        "attempt counts must be reported, not guessed"
    );
    assert!(attempts.iter().all(|(_, count)| *count == 1));
}

#[test]
fn a_failed_summary_read_is_unavailable_and_never_an_empty_board() {
    let (controller, project, _owned, _parent) = seeded();
    let api = Api::new(controller.clone());
    controller
        .board
        .conn_for_events()
        .unwrap()
        .execute_batch("DROP TABLE attempts;")
        .unwrap();
    let (status, body) = api.handle("GET", &format!("/api/board/meta?project={project}"), "");
    assert_eq!(status, 500, "a faulted read must not pass: {body}");
    let payload: Value = serde_json::from_str(&body).unwrap();
    assert!(
        payload["error"].as_str().is_some(),
        "the failure must be stated"
    );
    assert!(
        payload.get("cards").is_none(),
        "no partial list may masquerade"
    );
}

#[test]
fn the_batch_read_replaces_the_per_card_loop_and_is_measured() {
    let (controller, project, _owned, _parent) = seeded();
    let api = Api::new(controller);
    // Measure server-side board enrichment separately from metadata requests.
    let board_start = Instant::now();
    let board = get(&api, &format!("/api/board?project={project}"), 200);
    let board_ms = board_start.elapsed().as_secs_f64() * 1000.0;
    let legacy_start = Instant::now();
    let mut reads = 0;
    for card in board["cards"].as_array().unwrap().iter().take(60) {
        let id = card["id"].as_str().unwrap();
        for resource in ["workspace", "attempts"] {
            get(&api, &format!("/api/cards/{id}/{resource}"), 200);
            reads += 1;
        }
    }
    assert_eq!(reads, 120);
    let legacy_ms = legacy_start.elapsed().as_secs_f64() * 1000.0;
    let meta_start = Instant::now();
    get(&api, &format!("/api/board/meta?project={project}"), 200);
    let meta_ms = meta_start.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "board_with_enrichment_ms={board_ms:.3} legacy_60_ms={legacy_ms:.3} batch_100_ms={meta_ms:.3} legacy_requests={reads} batch_requests=1"
    );
}
