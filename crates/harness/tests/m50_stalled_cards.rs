//! A running card whose attempt has no live worker past the stall timeout is
//! reported as stalled; only an operator release frees its capacity slot.
//! Nothing is replayed automatically.

use harness::board::CardStatus;
use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn running_card(controller: &Controller) -> (String, String) {
    let project = controller.board.create_project("demo").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "stuck", "body", 3, &[])
        .unwrap();
    controller.board.ready(&card.id).unwrap();
    let tick = controller.tick_external(&project.id).unwrap();
    assert!(tick.reserved.contains(&card.id));
    (project.id, card.id)
}

#[test]
fn a_running_card_without_a_worker_is_stalled_and_release_frees_the_slot() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m50-stall"), 1).unwrap());
    let (project, card) = running_card(&controller);

    // Within the timeout nothing is stalled.
    assert!(controller
        .stalled_cards(&project, chrono::Duration::minutes(10))
        .unwrap()
        .is_empty());
    // With a zero timeout the worker-less attempt is stalled.
    let stalled = controller
        .stalled_cards(&project, chrono::Duration::zero())
        .unwrap();
    assert_eq!(stalled.len(), 1);
    assert_eq!(stalled[0]["card_id"], card.as_str());
    let reason = stalled[0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("heartbeat") || reason.contains("no worker"),
        "{reason}"
    );

    // Stalled is a report, never an automatic action: still running.
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Running
    );

    // Release returns the card to Ready and frees the slot.
    let released = controller.release_card(&card).unwrap();
    assert_eq!(released.status, CardStatus::Ready);
    let tick = controller.tick_external(&project).unwrap();
    assert!(tick.reserved.contains(&card), "{tick:?}");
}

#[test]
fn stalled_and_release_routes() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m50-api"), 1).unwrap());
    let (project, card) = running_card(&controller);
    let api = Api::new(controller);

    let (status, body) = api.handle(
        "GET",
        &format!("/api/projects/{project}/stalled?minutes=0"),
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1);

    let (status, body) = api.handle("POST", &format!("/api/cards/{card}/release"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["status"], "ready");

    // Releasing a card that is not running is refused.
    let (status, body) = api.handle("POST", &format!("/api/cards/{card}/release"), "");
    assert_eq!(status, 400, "{body}");
}

#[test]
fn reclaim_reports_both_retryable_and_blocked_cards() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m50-reclaim"), 2).unwrap());
    let (_, blocked) = running_card(&controller);
    let (_, reclaimed) = running_card(&controller);
    let first = controller
        .lifecycle
        .run_for_card(&blocked)
        .unwrap()
        .unwrap();
    let second = controller
        .lifecycle
        .run_for_card(&reclaimed)
        .unwrap()
        .unwrap();
    controller
        .lifecycle
        .fail(&first.id, "earlier failure")
        .unwrap();
    controller.heartbeat(&first.id, "resumed").unwrap();

    // The reclaim endpoint refuses non-positive thresholds, so age the
    // heartbeats past a 1-second timeout instead of asking for zero.
    let aged = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    for run_id in [first.id.as_str(), second.id.as_str()] {
        controller
            .lifecycle
            .conn_for_test()
            .execute(
                "UPDATE worker_runs SET last_heartbeat = ?1 WHERE id = ?2",
                rusqlite::params![aged, run_id],
            )
            .unwrap();
    }

    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/runs/reclaim",
        r#"{"timeout_secs":1,"failure_limit":2}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        parsed(&body),
        json!({"reclaimed":[reclaimed],"blocked":[blocked],"failed_runs":2})
    );
    assert_eq!(
        api.controller.board.card(&blocked).unwrap().status,
        CardStatus::Blocked
    );
    for run_id in [first.id, second.id] {
        let (status, body) = api.handle("GET", &format!("/api/runs/{run_id}"), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(parsed(&body)["state"], "stale");
    }
}

#[allow(dead_code)]
fn controller_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Controller>();
    check::<Api>();
}
