//! Worker lifecycle: heartbeat, terminal handoff and bounded failure policy.

use chrono::Duration;
use harness::lifecycle::{Lifecycle, LifecycleError, RunState, TerminalKind};
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn heartbeat_keeps_a_run_active_and_missing_heartbeat_marks_it_stale() {
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start("card-1", "attempt-1", "coder").unwrap();
    assert_eq!(run.state, RunState::Active);
    lifecycle
        .heartbeat(&run.id, "halfway", Some("rev-1"))
        .unwrap();
    assert_eq!(lifecycle.heartbeats(&run.id).unwrap().len(), 1);
    assert!(lifecycle
        .stale_runs(Duration::seconds(60))
        .unwrap()
        .is_empty());

    {
        let conn = lifecycle.conn_for_test();
        conn.execute(
            "UPDATE worker_runs SET last_heartbeat = '2020-01-01T00:00:00Z' WHERE id = ?1",
            rusqlite::params![run.id],
        )
        .unwrap();
    }
    let stale = lifecycle.stale_runs(Duration::seconds(60)).unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].id, run.id);
}

#[test]
fn terminal_handoff_is_required_and_final() {
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start("card-2", "attempt-2", "coder").unwrap();
    let closed = lifecycle.terminal(&run.id, TerminalKind::Review).unwrap();
    assert_eq!(closed.terminal, Some(TerminalKind::Review));
    assert_eq!(closed.state, RunState::Terminated);
    assert!(matches!(
        lifecycle.terminal(&run.id, TerminalKind::Completed),
        Err(LifecycleError::InvalidHandoff { .. })
    ));
    assert!(lifecycle
        .stale_runs(Duration::seconds(0))
        .unwrap()
        .is_empty());
}

#[test]
fn failures_park_the_card_after_the_limit_and_state_survives_restart() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m10-lifecycle-{}.db", Uuid::new_v4()));
    {
        let lifecycle = Lifecycle::open(&path).unwrap();
        let run = lifecycle.start("card-3", "attempt-3", "coder").unwrap();
        lifecycle.fail(&run.id, "provider timeout").unwrap();
        lifecycle.fail(&run.id, "provider timeout").unwrap();
        assert!(lifecycle.should_block(&run.id, 2).unwrap());
    }
    {
        let reopened = Lifecycle::open(&path).unwrap();
        let run = reopened.run_for_card("card-3").unwrap().unwrap();
        assert_eq!(run.failures, 2);
        assert_eq!(run.state, RunState::Stale);
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn heartbeat_extends_lease_expires_at_and_classify_failure_releases_resources() {
    use harness::controller::Controller;
    use harness::lifecycle::FailureKind;
    use harness::server::Api;
    use serde_json::{json, Value};
    use std::sync::Arc;

    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle
        .start("card-lease", "attempt-lease", "coder")
        .unwrap();
    let expired = (chrono::Utc::now() - Duration::minutes(10)).to_rfc3339();
    {
        let conn = lifecycle.conn_for_test();
        conn.execute(
            "UPDATE worker_runs SET last_heartbeat = ?1, lease_expires_at = ?1 WHERE id = ?2",
            rusqlite::params![expired, run.id],
        )
        .unwrap();
    }
    let before = chrono::Utc::now() + Duration::hours(3);
    lifecycle.heartbeat(&run.id, "still alive", None).unwrap();
    let updated = lifecycle.get(&run.id).unwrap().unwrap();
    let lease = updated
        .lease_expires_at
        .expect("lease_expires_at must be populated");
    assert!(
        lease > before,
        "heartbeat must extend lease_expires_at, got {lease} <= {before}"
    );

    let dir = Controller::scratch("m10-classify-resources");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let owner = controller
        .auth
        .setup_owner("m10-owner", "fixture-password")
        .unwrap()
        .unwrap();
    let api = Api::new(controller.clone());
    let (status, body) = api.handle_with_auth(
        "PUT",
        "/api/resources/build",
        &json!({"capacity": 1}).to_string(),
        Some(&owner.token),
    );
    assert_eq!(status, 200, "{body}");

    let held_run = controller
        .lifecycle
        .start("card-res", "attempt-res", "worker")
        .unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let res_db = rusqlite::Connection::open(dir.join("resources.db")).unwrap();
    res_db
        .execute(
            "INSERT INTO tickets (id, resource, instance, run_id, card_id, exclusive, state, created, polled, wait_until, granted, due, hold, command, started)
             VALUES ('ticket-res', 'build', 'inst-1', ?1, 'card-res', 1, 'held', ?2, ?2, ?3, ?2, ?3, 1, 0, 0)",
            rusqlite::params![held_run.id, now, now + 3_600_000],
        )
        .unwrap();
    drop(res_db);

    let (status, body) = api.handle("GET", "/api/resources", "");
    assert_eq!(status, 200, "{body}");
    let snap: Value = serde_json::from_str(&body).unwrap();
    let build = snap["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "build")
        .unwrap();
    assert!(
        !build["holders"].as_array().unwrap().is_empty(),
        "expected active holder before classify_failure: {build}"
    );

    controller
        .lifecycle
        .classify_failure(&held_run.id, FailureKind::Transient, "boom")
        .unwrap();
    let (status, body) = api.handle("GET", "/api/resources", "");
    assert_eq!(status, 200, "{body}");
    let snap: Value = serde_json::from_str(&body).unwrap();
    let build = snap["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "build")
        .unwrap();
    assert!(
        build["holders"].as_array().unwrap().is_empty(),
        "classify_failure must release run resource holds: {build}"
    );
}

#[test]
fn archive_card_stops_active_sessions() {
    use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel};
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::controller::Controller;
    use harness::fixture::DisposableRepo;
    use harness::server::Api;
    use harness::sessions::SessionStatus;
    use std::sync::{mpsc, Arc, Mutex};

    let repo = DisposableRepo::new("m10-archive-stop");
    let dir = Controller::scratch("m10-archive-stop");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "archive-me", "body", 3, &[])
        .unwrap()
        .id;
    controller.board.ready(&card).unwrap();

    let (started_tx, started_rx) = mpsc::channel();
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            let _ = started_tx.send(());
            let _ = gate_rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(10));
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::Text("done".into()),
            ]))])
        })),
        ..Default::default()
    };
    let runner = controller.clone();
    let card_id = card.clone();
    let handle = std::thread::spawn(move || run_card(&runner, &card_id, &policy));
    started_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("worker started");
    let session_ids = controller.sessions.card_sessions(&card).unwrap();
    assert!(!session_ids.is_empty());

    controller.board.block(&card).unwrap();
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("POST", &format!("/api/cards/{card}/archive"), "");
    assert_eq!(status, 200, "{body}");

    let _ = gate_tx.send(());
    let _ = handle.join().unwrap();

    let session = controller.sessions.get(&session_ids[0]).unwrap().unwrap();
    assert_eq!(session.status, SessionStatus::Stopped);
}
