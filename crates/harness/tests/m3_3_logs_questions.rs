//! M3.3 acceptance: full command output is durable, the model gets a bounded
//! excerpt and handle, and a headless question pauses and resumes cleanly.

use harness::board::{Board, CardStatus};
use harness::command::CommandLog;
use harness::dispatch::Dispatcher;
use harness::journal::Journal;

#[test]
fn full_output_is_persisted_and_excerpt_is_bounded() {
    let path = CommandLog::scratch("m3-3");
    let output = "x".repeat(10_000);
    let handle = {
        let log = CommandLog::open(&path).unwrap();
        log.record("card-1", "attempt-1", "cargo test", 1, "rev-1", &output)
            .unwrap()
    };
    {
        let reopened = CommandLog::open(&path).unwrap();
        let full = reopened.full(&handle).unwrap();
        assert_eq!(full.full_output.len(), 10_000);
        assert_eq!(full.exit_status, 1);
        assert_eq!(full.revision, "rev-1");
        let excerpt = reopened.excerpt(&handle, 200).unwrap();
        assert!(excerpt.len() < 400, "excerpt must stay bounded");
        assert!(excerpt.contains("[truncated]"));
        assert!(excerpt.contains(&format!("[log: {handle}]")));
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn headless_question_releases_capacity_and_resumes_with_context() {
    let board = std::sync::Arc::new(Board::open_in_memory().unwrap());
    let journal = Journal::open_in_memory().unwrap();
    let project = board.create_project("question").unwrap();
    let card = board.create_card(&project.id, "fix", "", 1, &[]).unwrap();
    let other = board.create_card(&project.id, "other", "", 0, &[]).unwrap();
    board.ready(&card.id).unwrap();
    board.ready(&other.id).unwrap();
    board.mark_running(&card.id).unwrap();

    let dispatcher = Dispatcher::new(board.clone(), 1);
    assert!(
        dispatcher
            .plan(&project.id)
            .unwrap()
            .iter()
            .all(|d| { !matches!(d, harness::dispatch::Decision::Reserved { .. }) }),
        "running card uses the only slot"
    );

    let question = journal.ask(&card.id, "Which API shape?").unwrap();
    board.pause(&card.id).unwrap();
    assert_eq!(board.card(&card.id).unwrap().status, CardStatus::Paused);
    let plan = dispatcher.plan(&project.id).unwrap();
    assert!(
        !plan.iter().any(|d| matches!(
            d,
            harness::dispatch::Decision::Reserved { card_id, .. } if card_id == &card.id
        )),
        "paused card is no longer dispatched"
    );
    assert!(
        plan.iter().any(|d| matches!(
            d,
            harness::dispatch::Decision::Reserved { card_id, .. } if card_id == &other.id
        )),
        "the freed slot went to the other Ready card"
    );

    journal
        .record_check(&harness::journal::Check {
            card_id: card.id.clone(),
            name: "cargo test".to_string(),
            passed: true,
            revision: "rev-1".to_string(),
            recorded_at: chrono::Utc::now(),
        })
        .unwrap();

    journal.answer(&question.id, "versioned contract").unwrap();
    board.resume(&card.id).unwrap();
    let recovered = journal.recover(&card.id).unwrap();
    assert!(recovered.unread_questions.is_empty());
    assert_eq!(recovered.checks.len(), 1, "context survives the pause");
    assert_eq!(
        recovered.next_action,
        harness::journal::RecoveryAction::AwaitReview
    );
}
