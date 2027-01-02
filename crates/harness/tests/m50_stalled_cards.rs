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
        assert_eq!(parsed(&body)["state"], "blocked");
        assert_eq!(parsed(&body)["terminal"], "blocked");
    }
}

#[test]
fn reclaim_stale_closes_attempt_and_transitions_card_out_of_running() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m50-reclaim-close"), 1).unwrap());
    let (project, card) = running_card(&controller);
    let age = |run_id: &str| {
        let aged = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        controller
            .lifecycle
            .conn_for_test()
            .execute(
                "UPDATE worker_runs SET last_heartbeat = ?1 WHERE id = ?2",
                rusqlite::params![aged, run_id],
            )
            .unwrap();
    };

    let run1 = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
    age(&run1.id);
    let first = controller
        .reclaim_stale(chrono::Duration::seconds(1), 2, None)
        .unwrap();
    assert!(first.reclaimed.contains(&card), "{first:?}");
    assert!(!first.blocked.contains(&card), "{first:?}");
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Ready
    );
    assert!(controller.board.attempts(&card).unwrap()[0]
        .finished_at
        .is_some());
    let closed1 = controller.lifecycle.get(&run1.id).unwrap().unwrap();
    assert_eq!(closed1.state, harness::lifecycle::RunState::Blocked);
    assert_eq!(
        closed1.terminal,
        Some(harness::lifecycle::TerminalKind::Blocked)
    );

    // Re-dispatch and expire again: failure_limit=2 must count across attempts.
    let tick = controller.tick_external(&project).unwrap();
    assert!(tick.reserved.contains(&card), "{tick:?}");
    let run2 = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
    assert_ne!(run2.id, run1.id);
    age(&run2.id);
    let second = controller
        .reclaim_stale(chrono::Duration::seconds(1), 2, None)
        .unwrap();
    assert!(second.blocked.contains(&card), "{second:?}");
    assert!(!second.reclaimed.contains(&card), "{second:?}");
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Blocked
    );
    assert!(controller
        .board
        .attempts(&card)
        .unwrap()
        .iter()
        .all(|a| a.finished_at.is_some()));
    let closed2 = controller.lifecycle.get(&run2.id).unwrap().unwrap();
    assert_eq!(closed2.state, harness::lifecycle::RunState::Blocked);
    assert_eq!(
        closed2.terminal,
        Some(harness::lifecycle::TerminalKind::Blocked)
    );
}

#[test]
fn release_card_stops_session_and_closes_worker_run_terminal() {
    use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel};
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::fixture::DisposableRepo;
    use harness::sessions::SessionStatus;
    use std::sync::mpsc;

    let repo = DisposableRepo::new("m50-release-stops");
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m50-release-stops"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let card = controller
        .board
        .create_card(&project, "stuck-session", "body", 3, &[])
        .unwrap()
        .id;
    controller.board.ready(&card).unwrap();

    let (started_tx, started_rx) = mpsc::channel();
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(std::sync::Mutex::new(gate_rx));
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
    let run = controller.lifecycle.run_for_card(&card).unwrap().unwrap();

    let released = controller.release_card(&card).unwrap();
    assert_eq!(released.status, CardStatus::Ready);
    let _ = gate_tx.send(());
    let _ = handle.join().unwrap();

    let session = controller.sessions.get(&session_ids[0]).unwrap().unwrap();
    assert_eq!(session.status, SessionStatus::Stopped);
    let closed_run = controller.lifecycle.get(&run.id).unwrap().unwrap();
    assert_eq!(closed_run.state, harness::lifecycle::RunState::Blocked);
    assert_eq!(
        closed_run.terminal,
        Some(harness::lifecycle::TerminalKind::Blocked)
    );
}

#[test]
fn restart_recovery_handles_operator_stopped_running_card() {
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::fixture::DisposableRepo;

    let dir = Controller::scratch("m50-restart-stopped");
    let repo = DisposableRepo::new("m50-restart-stopped-repo");
    let card_id;
    {
        let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
        let project = controller.board.create_project("demo").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project, "stopped-running", "body", 3, &[])
            .unwrap();
        controller.board.ready(&card.id).unwrap();
        card_id = card.id;
        let c = controller.clone();
        let id = card_id.clone();
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(move || {
                for sid in c.sessions.card_sessions(&id).unwrap() {
                    c.sessions
                        .set_status(&sid, harness::sessions::SessionStatus::Stopped)
                        .unwrap();
                }
                panic!("stop worker while leaving operator-stopped attempt open");
            })),
            ..Default::default()
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_card(&controller, &card_id, &policy)
        }));
        assert_eq!(
            controller.board.card(&card_id).unwrap().status,
            CardStatus::Running
        );
        assert!(controller.board.attempts(&card_id).unwrap()[0]
            .finished_at
            .is_none());
    }

    // Reopen triggers recover_stopped_work. Confined Linux attempts are proven
    // ended with the controller and must be closed instead of silently skipped.
    let reopened = Controller::open_fixture(&dir, 1).unwrap();
    let card = reopened.board.card(&card_id).unwrap();
    let attempts = reopened.board.attempts(&card_id).unwrap();
    if cfg!(any(target_os = "linux", target_os = "android")) {
        assert_eq!(card.status, CardStatus::Blocked);
        assert!(attempts[0].finished_at.is_some());
        let run = reopened.lifecycle.run_for_card(&card_id).unwrap().unwrap();
        assert_eq!(
            run.terminal,
            Some(harness::lifecycle::TerminalKind::Blocked)
        );
    } else {
        let notes = reopened
            .notifications
            .list(false)
            .unwrap()
            .into_iter()
            .filter(|n| {
                n.card_id.as_deref() == Some(card_id.as_str())
                    && n.title == "Running card needs a release"
            })
            .count();
        assert_eq!(notes, 1);
    }
}

#[test]
fn reclaim_stale_resets_after_unblock_and_ignores_classify_failure() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m50-reclaim-reset"), 1).unwrap());
    let (project, card) = running_card(&controller);
    let age = |run_id: &str| {
        let aged = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        controller
            .lifecycle
            .conn_for_test()
            .execute(
                "UPDATE worker_runs SET last_heartbeat = ?1 WHERE id = ?2",
                rusqlite::params![aged, run_id],
            )
            .unwrap();
    };

    // Attempt 1 -> reclaimed (1/2)
    let r1 = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
    age(&r1.id);
    assert!(controller
        .reclaim_stale(chrono::Duration::seconds(1), 2, None)
        .unwrap()
        .reclaimed
        .contains(&card));
    // Attempt 2 -> blocked (2/2)
    assert!(controller
        .tick_external(&project)
        .unwrap()
        .reserved
        .contains(&card));
    let r2 = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
    age(&r2.id);
    assert!(controller
        .reclaim_stale(chrono::Duration::seconds(1), 2, None)
        .unwrap()
        .blocked
        .contains(&card));
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Blocked
    );

    // Operator unblocks and starts attempt 3 -> must NOT immediately re-block.
    controller.board.ready(&card).unwrap();
    assert!(controller
        .tick_external(&project)
        .unwrap()
        .reserved
        .contains(&card));
    let r3 = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
    age(&r3.id);
    let res = controller
        .reclaim_stale(chrono::Duration::seconds(1), 2, None)
        .unwrap();
    assert!(res.reclaimed.contains(&card), "{res:?}");
    assert!(!res.blocked.contains(&card), "{res:?}");
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Ready
    );
}

#[test]
fn reclaim_stale_does_not_block_newer_attempt_or_swallow_board_errors() {
    // Case A: an older stale run must not block a card with a newer open attempt.
    let dir_a = Controller::scratch("m50-reclaim-newer");
    let controller = Arc::new(Controller::open_fixture(&dir_a, 1).unwrap());
    let (_, card) = running_card(&controller);
    let old_run = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
    let old_attempt = controller.board.attempts(&card).unwrap()[0].clone();
    // Replace old attempt with a newer open attempt + active worker run.
    let now = chrono::Utc::now();
    let new_attempt = harness::board::Attempt {
        id: "attempt-newer".into(),
        card_id: card.clone(),
        reserved_at: now,
        finished_at: None,
    };
    let board_db = rusqlite::Connection::open(dir_a.join("board.db")).unwrap();
    board_db
        .execute(
            "INSERT INTO attempts (id, card_id, status, payload) VALUES (?1, ?2, 'reserved', ?3)",
            rusqlite::params![
                new_attempt.id,
                card,
                serde_json::to_string(&new_attempt).unwrap()
            ],
        )
        .unwrap();
    let finished_old = harness::board::Attempt {
        finished_at: Some(now),
        ..old_attempt
    };
    board_db
        .execute(
            "UPDATE attempts SET status = 'released', payload = ?1 WHERE id = ?2",
            rusqlite::params![
                serde_json::to_string(&finished_old).unwrap(),
                finished_old.id
            ],
        )
        .unwrap();
    drop(board_db);
    let new_run = controller
        .lifecycle
        .start(&card, &new_attempt.id, "worker")
        .unwrap();
    let aged = (now - chrono::Duration::hours(1)).to_rfc3339();
    controller
        .lifecycle
        .conn_for_test()
        .execute(
            "UPDATE worker_runs SET last_heartbeat = ?1 WHERE id = ?2",
            rusqlite::params![aged, old_run.id],
        )
        .unwrap();
    let res = controller
        .reclaim_stale(chrono::Duration::seconds(1), 1, None)
        .unwrap();
    assert!(!res.blocked.contains(&card), "{res:?}");
    assert_eq!(
        controller.board.card(&card).unwrap().status,
        CardStatus::Running
    );
    assert_eq!(
        controller
            .lifecycle
            .get(&new_run.id)
            .unwrap()
            .unwrap()
            .state,
        harness::lifecycle::RunState::Active
    );
    assert_eq!(
        controller
            .lifecycle
            .get(&old_run.id)
            .unwrap()
            .unwrap()
            .terminal,
        Some(harness::lifecycle::TerminalKind::Blocked)
    );

    // Case B: board errors must propagate without closing the run or moving the card.
    for limit in [2, 1] {
        let dir_b = Controller::scratch(&format!("m50-reclaim-err-{limit}"));
        let controller = Arc::new(Controller::open_fixture(&dir_b, 1).unwrap());
        let (_, card) = running_card(&controller);
        let run = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
        let board_db = rusqlite::Connection::open(dir_b.join("board.db")).unwrap();
        board_db
            .execute_batch(
                "CREATE TRIGGER fail_release BEFORE UPDATE OF status ON attempts
                 WHEN NEW.status = 'released'
                 BEGIN SELECT RAISE(ABORT, 'injected release failure'); END;",
            )
            .unwrap();
        drop(board_db);
        controller
            .lifecycle
            .conn_for_test()
            .execute(
                "UPDATE worker_runs SET last_heartbeat = ?1 WHERE id = ?2",
                rusqlite::params![aged, run.id],
            )
            .unwrap();
        let err = controller
            .reclaim_stale(chrono::Duration::seconds(1), limit, None)
            .expect_err("reclaim_stale must propagate board errors");
        assert!(err.contains("injected release failure"), "{err}");
        assert_eq!(
            controller.board.card(&card).unwrap().status,
            CardStatus::Running
        );
        assert!(controller.board.attempts(&card).unwrap()[0]
            .finished_at
            .is_none());
        let after = controller.lifecycle.get(&run.id).unwrap().unwrap();
        assert_eq!(after.state, harness::lifecycle::RunState::Stale);
        assert_eq!(after.terminal, None);
    }
}

#[test]
fn release_card_closes_multiple_open_attempts_and_finishes_cleanup() {
    let dir = Controller::scratch("m50-release-multi");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let (_, card) = running_card(&controller);
    let run = controller.lifecycle.run_for_card(&card).unwrap().unwrap();
    let second = harness::board::Attempt {
        id: "attempt-second-open".into(),
        card_id: card.clone(),
        reserved_at: chrono::Utc::now(),
        finished_at: None,
    };
    let board_db = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    board_db
        .execute(
            "INSERT INTO attempts (id, card_id, status, payload) VALUES (?1, ?2, 'reserved', ?3)",
            rusqlite::params![second.id, card, serde_json::to_string(&second).unwrap()],
        )
        .unwrap();
    drop(board_db);

    let released = controller.release_card(&card).unwrap();
    assert_eq!(released.status, CardStatus::Ready);
    let attempts = controller.board.attempts(&card).unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(
        attempts.iter().all(|a| a.finished_at.is_some()),
        "{attempts:?}"
    );
    let closed_run = controller.lifecycle.get(&run.id).unwrap().unwrap();
    assert_eq!(closed_run.state, harness::lifecycle::RunState::Blocked);
    assert_eq!(
        closed_run.terminal,
        Some(harness::lifecycle::TerminalKind::Blocked)
    );
}

#[allow(dead_code)]
fn controller_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Controller>();
    check::<Api>();
}
