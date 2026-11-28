//! M2.1 acceptance: durable board state and lifecycle operations, with no
//! implicit dispatch on create or inspect.

use harness::board::{Board, BoardError, CardStatus};
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn create_and_inspect_never_start_a_card() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("demo").unwrap();
    let card = board
        .create_card(&project.id, "fix bug", "body", 3, &[])
        .unwrap();
    assert_eq!(card.status, CardStatus::Draft);
    assert!(board.attempts(&card.id).unwrap().is_empty());

    let viewed = board.inspect(&card.id).unwrap();
    assert_eq!(viewed.status, CardStatus::Draft);
    assert!(board.attempts(&card.id).unwrap().is_empty());
    assert!(board
        .events(&card.id)
        .unwrap()
        .iter()
        .any(|e| e.kind == "card.inspected"));
}

#[test]
fn lifecycle_transitions_and_events_are_ordered() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("demo").unwrap();
    let card = board
        .create_card(&project.id, "feature", "body", 1, &[])
        .unwrap();
    board.inspect(&card.id).unwrap();
    assert_eq!(board.ready(&card.id).unwrap().status, CardStatus::Ready);
    assert_eq!(board.pause(&card.id).unwrap().status, CardStatus::Paused);
    assert_eq!(board.resume(&card.id).unwrap().status, CardStatus::Ready);

    let events = board.events(&card.id).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "card.created",
            "card.inspected",
            "card.ready",
            "card.paused",
            "card.resumed"
        ]
    );
    assert!(events.windows(2).all(|w| w[0].seq < w[1].seq));
    assert_eq!(board.ready_cards(&project.id).unwrap().len(), 1);
}

#[test]
fn pause_cancel_resume_and_review_follow_the_state_machine() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("demo").unwrap();
    let a = board.create_card(&project.id, "a", "", 0, &[]).unwrap();
    let b = board.create_card(&project.id, "b", "", 0, &[]).unwrap();
    let c = board.create_card(&project.id, "c", "", 0, &[]).unwrap();

    board.ready(&a.id).unwrap();
    board.cancel(&a.id).unwrap();
    assert_eq!(a.status, CardStatus::Draft);
    assert_eq!(board.card(&a.id).unwrap().status, CardStatus::Canceled);

    board.ready(&b.id).unwrap();
    assert!(matches!(
        board.resume(&b.id),
        Err(BoardError::InvalidTransition { .. })
    ));

    let dep = board
        .create_card(&project.id, "dep", "", 0, &[&c.id])
        .unwrap();
    assert_eq!(dep.dependencies, vec![c.id.clone()]);
    assert_eq!(board.card(&c.id).unwrap().status, CardStatus::Draft);
}

#[test]
fn board_state_survives_reopen() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m2-1-{}.db", Uuid::new_v4()));
    let project = {
        let board = Board::open(&path).unwrap();
        let project = board.create_project("persist").unwrap();
        let card = board
            .create_card(&project.id, "durable", "body", 7, &[])
            .unwrap();
        board.ready(&card.id).unwrap();
        project
    };
    let reopened = Board::open(&path).unwrap();
    assert_eq!(reopened.project(&project.id).unwrap().name, "persist");
    assert_eq!(reopened.ready_cards(&project.id).unwrap().len(), 1);
    assert!(reopened
        .all_events()
        .unwrap()
        .iter()
        .any(|e| e.kind == "card.ready"));
    std::fs::remove_file(&path).ok();
}
