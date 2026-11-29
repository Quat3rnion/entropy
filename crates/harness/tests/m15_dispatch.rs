use chrono::{Duration, Utc};
use harness::board::{Board, CardStatus};
use harness::dispatch::{Decision, Dispatcher, WaitReason};
use harness::lifecycle::{FailureKind, Lifecycle, RecoveryAction, RunState, TerminalKind};
use std::sync::{Arc, Barrier};

#[test]
fn plan_promotes_unblocked_todo_and_keeps_priority_then_age_order() {
    let board = Arc::new(Board::open_in_memory().unwrap());
    let project = board.create_project("planning").unwrap();
    let waiting = board
        .create_triage_card(&project.id, "triage", "", 20)
        .unwrap();
    let parent = board
        .create_card(&project.id, "parent", "", 0, &[])
        .unwrap();
    let child = board
        .create_triage_card(&project.id, "child", "", 10)
        .unwrap();
    board.link(&parent.id, &child.id).unwrap();
    board
        .specify_card(&child.id, "goal", "approach", "acceptance")
        .unwrap();
    let old = board.create_card(&project.id, "old", "", 5, &[]).unwrap();
    let new = board.create_card(&project.id, "new", "", 5, &[]).unwrap();
    for card in [&old, &new] {
        board.ready(&card.id).unwrap();
    }
    let dispatcher = Dispatcher::new(board.clone(), 1);
    let plan = dispatcher.plan(&project.id).unwrap();
    assert!(plan.contains(&Decision::Waiting {
        card_id: waiting.id,
        reason: WaitReason::NotReady(CardStatus::Triage),
    }));
    assert!(plan.contains(&Decision::Waiting {
        card_id: child.id.clone(),
        reason: WaitReason::UnfinishedDependencies(vec![parent.id.clone()]),
    }));
    assert!(plan.contains(&Decision::Waiting {
        card_id: new.id,
        reason: WaitReason::CapacityFull {
            active: 0,
            capacity: 1
        },
    }));
    assert_eq!(planned_cards(&plan), vec![old.id.as_str()]);

    board.ready(&parent.id).unwrap();
    board.mark_running(&parent.id).unwrap();
    board.request_review(&parent.id).unwrap();
    board.mark_done(&parent.id).unwrap();
    board.archive(&parent.id).unwrap();
    // Completion can already release its children. Specify an independent
    // card so the dispatcher itself has a Todo card left to promote.
    let todo = board
        .create_triage_card(&project.id, "unblocked todo", "", 11)
        .unwrap();
    board
        .specify_card(&todo.id, "goal", "approach", "acceptance")
        .unwrap();
    assert_eq!(board.card(&todo.id).unwrap().status, CardStatus::Todo);
    let plan = dispatcher.plan(&project.id).unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Ready);
    assert_eq!(board.card(&todo.id).unwrap().status, CardStatus::Ready);
    assert!(plan.contains(&Decision::Waiting {
        card_id: parent.id,
        reason: WaitReason::NotReady(CardStatus::Archived),
    }));
    assert_eq!(planned_cards(&plan), vec![todo.id.as_str()]);
}

fn planned_cards(plan: &[Decision]) -> Vec<&str> {
    plan.iter()
        .filter_map(|decision| match decision {
            Decision::Reserved { card_id, .. } => Some(card_id.as_str()),
            Decision::Waiting { .. } => None,
        })
        .collect()
}

#[test]
fn concurrent_previews_yield_one_claim_across_independent_connections() {
    let path = Board::scratch_db("m15-dispatch");
    let board = Board::open(&path).unwrap();
    let project = board.create_project("shared").unwrap();
    let card = board.create_card(&project.id, "work", "", 1, &[]).unwrap();
    board.ready(&card.id).unwrap();
    let barrier = Barrier::new(2);
    let claims = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    let board = Arc::new(Board::open(&path).unwrap());
                    let dispatcher = Dispatcher::new(board, 1);
                    let plan = dispatcher.plan(&project.id).unwrap();
                    barrier.wait();
                    assert!(matches!(plan.as_slice(), [Decision::Reserved { .. }]));
                    dispatcher.dispatch(&project.id).unwrap().len()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .sum::<usize>()
    });
    assert_eq!(claims, 1);
    assert_eq!(board.card(&card.id).unwrap().status, CardStatus::Running);
    let attempts = board.attempts(&card.id).unwrap();
    assert_eq!(attempts.len(), 1);
    let lifecycle = Lifecycle::open(&path).unwrap();
    let runs = lifecycle.list().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].attempt_id, attempts[0].id);
    assert!(runs[0].lease_expires_at.unwrap() > runs[0].started_at);
    drop(lifecycle);
    drop(board);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn controller_claim_rejects_a_changed_capacity_and_replayed_reservation() {
    let board = Arc::new(Board::open_in_memory().unwrap());
    let project = board.create_project("external lifecycle").unwrap();
    let first = board.create_card(&project.id, "first", "", 2, &[]).unwrap();
    let second = board
        .create_card(&project.id, "second", "", 1, &[])
        .unwrap();
    board.ready(&first.id).unwrap();
    board.ready(&second.id).unwrap();
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let wide = Dispatcher::new(board.clone(), 2);
    let narrow = Dispatcher::new(board.clone(), 1);
    let plan = wide.plan(&project.id).unwrap();
    let [Decision::Reserved {
        attempt_id: first_attempt,
        ..
    }, Decision::Reserved {
        attempt_id: second_attempt,
        ..
    }] = plan.as_slice()
    else {
        panic!("wide preview should propose both cards");
    };
    assert!(narrow
        .claim(&project.id, &first.id, first_attempt, &lifecycle)
        .unwrap()
        .is_some());
    assert!(narrow
        .claim(&project.id, &first.id, first_attempt, &lifecycle)
        .unwrap()
        .is_none());
    assert!(narrow
        .claim(&project.id, &second.id, second_attempt, &lifecycle)
        .unwrap()
        .is_none());
    assert_eq!(board.card(&second.id).unwrap().status, CardStatus::Ready);
    let runs = lifecycle.list().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(&runs[0].attempt_id, first_attempt);
    assert!(runs[0].lease_expires_at.unwrap() > runs[0].started_at);
}

#[test]
fn transient_failure_requeues_without_counting_against_spawn_limit() {
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let first = lifecycle.start("card", "first", "worker").unwrap();
    assert_eq!(
        lifecycle.classify_failure(&first.id, FailureKind::Spawn, "spawn failed"),
        Ok(RecoveryAction::Requeue)
    );

    let transient = lifecycle.start("card", "transient", "worker").unwrap();
    assert_eq!(
        lifecycle.classify_failure(&transient.id, FailureKind::Transient, "provider overloaded"),
        Ok(RecoveryAction::Requeue)
    );
    let recorded = lifecycle.get(&transient.id).unwrap().unwrap();
    assert_eq!(recorded.failures, 0);
    assert_eq!(
        recorded.failure_reason.as_deref(),
        Some("provider overloaded")
    );
    assert!(!lifecycle.needs_terminal(&transient.id).unwrap());

    let retry = lifecycle.start("card", "retry", "worker").unwrap();
    assert_eq!(
        lifecycle.classify_failure(&retry.id, FailureKind::Spawn, "still cannot spawn"),
        Ok(RecoveryAction::Block)
    );
    let recorded = lifecycle.get(&retry.id).unwrap().unwrap();
    assert_eq!(recorded.failures, 2);
    assert_eq!(recorded.state, RunState::Blocked);
}

#[test]
fn spawn_limit_is_configurable_and_protocol_violations_block_at_three() {
    let lifecycle = Lifecycle::open_in_memory()
        .unwrap()
        .with_failure_limits(1, 3);
    let spawn = lifecycle.start("spawn", "first", "worker").unwrap();
    assert_eq!(
        lifecycle.classify_failure(&spawn.id, FailureKind::Spawn, "cannot spawn"),
        Ok(RecoveryAction::Block)
    );

    let lifecycle = Lifecycle::open_in_memory().unwrap();
    for (attempt, expected) in [
        ("first", RecoveryAction::Requeue),
        ("second", RecoveryAction::Requeue),
        ("third", RecoveryAction::Block),
    ] {
        let run = lifecycle.start("protocol", attempt, "worker").unwrap();
        assert_eq!(
            lifecycle.classify_failure(&run.id, FailureKind::ProtocolViolation, "no handoff"),
            Ok(expected)
        );
    }
}

#[test]
fn terminal_provider_failure_blocks_immediately() {
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start("card", "first", "worker").unwrap();
    assert_eq!(
        lifecycle.classify_failure(&run.id, FailureKind::TerminalProvider, "invalid account"),
        Ok(RecoveryAction::Block)
    );
    let run = lifecycle.get(&run.id).unwrap().unwrap();
    assert_eq!(run.state, RunState::Blocked);
    assert_eq!(run.terminal, Some(TerminalKind::Blocked));
    assert_eq!(run.failure_reason.as_deref(), Some("invalid account"));
}

#[test]
fn expiry_requires_both_excessive_runtime_and_old_heartbeat() {
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start("card", "first", "worker").unwrap();
    let runtime = Duration::hours(4);
    let window = Duration::hours(1);
    let old = (Utc::now() - Duration::hours(5)).to_rfc3339();
    lifecycle
        .conn_for_test()
        .execute(
            "UPDATE worker_runs SET started_at = ?1 WHERE id = ?2",
            rusqlite::params![old, run.id],
        )
        .unwrap();
    assert!(!lifecycle.is_expired(&run.id, runtime, window).unwrap());
    lifecycle
        .conn_for_test()
        .execute(
            "UPDATE worker_runs SET last_heartbeat = ?1 WHERE id = ?2",
            rusqlite::params![old, run.id],
        )
        .unwrap();
    assert!(lifecycle.is_expired(&run.id, runtime, window).unwrap());
    assert!(!lifecycle
        .is_expired(&run.id, Duration::hours(6), window)
        .unwrap());
    lifecycle
        .terminal(&run.id, TerminalKind::Completed)
        .unwrap();
    assert!(!lifecycle.is_expired(&run.id, runtime, window).unwrap());
}

#[test]
fn active_and_stale_runs_need_a_handoff_but_terminal_runs_are_final() {
    let lifecycle = Lifecycle::open_in_memory().unwrap();
    let run = lifecycle.start("card", "first", "worker").unwrap();
    assert!(lifecycle.needs_terminal(&run.id).unwrap());
    lifecycle.fail(&run.id, "legacy failure").unwrap();
    assert!(lifecycle.needs_terminal(&run.id).unwrap());
    lifecycle.terminal(&run.id, TerminalKind::Review).unwrap();
    assert!(!lifecycle.needs_terminal(&run.id).unwrap());
    assert!(lifecycle
        .heartbeat(&run.id, "late heartbeat", None)
        .is_err());
    assert!(lifecycle.fail(&run.id, "late failure").is_err());
    assert!(lifecycle
        .terminal(&run.id, TerminalKind::Completed)
        .is_err());
}
