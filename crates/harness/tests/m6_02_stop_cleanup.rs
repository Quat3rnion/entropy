//! 6.02: a committed session stop stays committed when resource cleanup
//! fails, and a canceled card keeps honest capacity, reopen and history
//! semantics (t_8876a083).

use harness::board::CardStatus;
use harness::controller::Controller;
use harness::dispatch::{Decision, Dispatcher};
use harness::server::Api;
use harness::sessions::SessionStatus;
use rusqlite::Connection;
use serde_json::Value;
use std::sync::Arc;
use std::time::Instant;

fn fixture(tag: &str) -> (std::path::PathBuf, Controller) {
    let dir = Controller::scratch(tag);
    std::fs::create_dir_all(&dir).unwrap();
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    (dir, controller)
}

/// Hold the resource database write lock from another connection so the
/// post-stop cleanup release fails with "database is locked".
fn lock_resources(dir: &std::path::Path) -> Connection {
    let blocker = Connection::open(dir.join("resources.db")).unwrap();
    blocker.execute("BEGIN IMMEDIATE", []).unwrap();
    blocker
}

#[test]
fn stop_keeps_committed_status_when_cleanup_fails() {
    let (dir, controller) = fixture("m602-stop");
    let session = controller
        .sessions
        .create("operator", "demo", "goal")
        .unwrap();
    let _blocker = lock_resources(&dir);
    controller
        .sessions
        .set_status(&session.id, SessionStatus::Stopped)
        .expect("a committed stop reports instead of failing");
    // The durable stop is visible and never repeated by the caller.
    assert!(controller.sessions.is_stopped(&session.id));
    assert_eq!(
        controller
            .sessions
            .get(&session.id)
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Stopped
    );
}

#[test]
fn stop_route_reports_cleanup_state() {
    let (dir, controller) = fixture("m602-route");
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let session = controller
        .sessions
        .create("operator", "demo", "goal")
        .unwrap();
    let path = format!("/api/sessions/{}/stop", session.id);

    let (status, body) = api.handle("POST", &path, "");
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["status"], "stopped");
    assert_eq!(value["cleanup"]["state"], "clean");

    let _blocker = lock_resources(&dir);
    let (status, body) = api.handle("POST", &path, "");
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["status"], "stopped");
    assert_eq!(value["cleanup"]["state"], "failed");
    assert!(value["cleanup"]["error"].as_str().is_some());
}

#[test]
fn locked_stop_waits_once_for_the_resource_database() {
    let (dir, controller) = fixture("m602-lockwait");
    let session = controller
        .sessions
        .create("operator", "demo", "goal")
        .unwrap();
    let _blocker = lock_resources(&dir);
    let started = Instant::now();
    controller
        .sessions
        .set_status(&session.id, SessionStatus::Stopped)
        .expect("the committed stop reports its cleanup failure");
    // The durable commit waits once for the 5 s busy timeout. Terminal
    // logging must not repeat the release and wait a second time.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(9),
        "stop waited more than once for the locked database: {:?}",
        started.elapsed()
    );
}

#[test]
fn reconcile_route_reports_cleanup_failure() {
    let (dir, controller) = fixture("m602-reconcile");
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let session = controller
        .sessions
        .create("operator", "demo", "goal")
        .unwrap();
    controller
        .sessions
        .set_status(&session.id, SessionStatus::Unknown)
        .unwrap();
    let _blocker = lock_resources(&dir);
    let (status, body) = api.handle(
        "POST",
        &format!("/api/sessions/{}/reconcile", session.id),
        r#"{"status":"stopped"}"#,
    );
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["status"], "Stopped");
    assert_eq!(value["cleanup"]["state"], "failed");
    assert!(value["cleanup"]["error"].as_str().is_some());
}

#[test]
fn unreadable_session_reports_cleanup_failure_not_clean() {
    let (dir, controller) = fixture("m602-unreadable");
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let session = controller
        .sessions
        .create("operator", "demo", "goal")
        .unwrap();
    // A stored timestamp the registry cannot parse fails the post-stop read.
    // The SQL stop still commits, so the skipped family cleanup must be
    // reported, never silently clean.
    let db = Connection::open(dir.join("sessions.db")).unwrap();
    db.execute(
        "UPDATE sessions SET created_at = 'not-a-date' WHERE id = ?1",
        [&session.id],
    )
    .unwrap();
    drop(db);
    let (status, body) = api.handle("POST", &format!("/api/sessions/{}/stop", session.id), "");
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["status"], "stopped");
    assert_eq!(value["cleanup"]["state"], "failed");
    assert!(value["cleanup"]["error"].as_str().is_some());
}

#[test]
fn canceled_card_frees_capacity_and_keeps_attempt_history() {
    let (_dir, controller) = fixture("m602-cancel");
    let project = controller.board.create_project("work").unwrap();
    let card = controller
        .board
        .create_card(&project.id, "first", "", 1, &[])
        .unwrap();
    controller.board.ready(&card.id).unwrap();
    let dispatcher = Dispatcher::new(controller.board.clone(), 1);
    let dispatched = dispatcher.dispatch(&project.id).unwrap();
    assert_eq!(dispatched.len(), 1, "the card must run once before cancel");
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        CardStatus::Running
    );
    let open = controller.board.attempts(&card.id).unwrap();
    assert_eq!(open.len(), 1);
    assert!(open[0].finished_at.is_none());

    controller.cancel(&card.id).unwrap();
    assert_eq!(
        controller.board.card(&card.id).unwrap().status,
        CardStatus::Canceled
    );

    // Capacity: the freed slot admits another card and the canceled card is
    // never re-dispatched or re-ready.
    let second = controller
        .board
        .create_card(&project.id, "second", "", 1, &[])
        .unwrap();
    controller.board.ready(&second.id).unwrap();
    let plan = dispatcher.plan(&project.id).unwrap();
    assert!(
        plan.iter().any(|decision| matches!(decision, Decision::Reserved { card_id, .. } if card_id == &second.id)),
        "cancel must release the capacity slot: {plan:?}"
    );
    assert!(!plan.iter().any(
        |decision| matches!(decision, Decision::Reserved { card_id, .. } if card_id == &card.id)
    ));
    assert!(controller.board.ready(&card.id).is_err());

    // History: the canceled attempt stays as recorded evidence. Nothing
    // fabricates a finish and nothing replays the run.
    let attempts = controller.board.attempts(&card.id).unwrap();
    assert_eq!(attempts.len(), 1);
    assert!(attempts[0].finished_at.is_none());
    let events = controller.board.events(&card.id).unwrap();
    assert!(events.iter().any(|event| event.kind == "card.canceled"));
    assert!(events.iter().any(|event| event.kind == "attempt.reserved"));
}
