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
