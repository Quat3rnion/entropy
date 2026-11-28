//! M2.2 acceptance: ordering, wait reasons, single reservation, cycle reject.

use harness::board::{Board, BoardError, CardStatus};
use harness::dispatch::{Decision, Dispatcher, WaitReason};

#[test]
fn dispatch_ordering_and_wait_reasons_are_deterministic() {
    let board = std::sync::Arc::new(Board::open_in_memory().unwrap());
    let project = board.create_project("demo").unwrap();

    let done = board.create_card(&project.id, "done", "", 0, &[]).unwrap();
    board.ready(&done.id).unwrap();
    board.mark_running(&done.id).unwrap();
    board.request_review(&done.id).unwrap();
    board.mark_done(&done.id).unwrap();

    let high = board.create_card(&project.id, "high", "", 9, &[]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let tie_old = board
        .create_card(&project.id, "tie-old", "", 5, &[])
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let tie_new = board
        .create_card(&project.id, "tie-new", "", 5, &[])
        .unwrap();
    let low = board.create_card(&project.id, "low", "", 1, &[]).unwrap();
    let blocked = board
        .create_card(&project.id, "blocked", "", 100, &[&high.id])
        .unwrap();
    let draft = board
        .create_card(&project.id, "draft", "", 100, &[])
        .unwrap();
    let dep_ready = board
        .create_card(&project.id, "dep-ready", "", 0, &[&done.id])
        .unwrap();

    for card in [&high, &tie_old, &tie_new, &low, &blocked, &dep_ready] {
        board.ready(&card.id).unwrap();
    }

    let dispatcher = Dispatcher::new(board.clone(), 1);
    let plan = dispatcher.plan(&project.id).unwrap();
    println!("PLAN capacity=1");
    for decision in &plan {
        println!("  {} {:?}", decision.card_id(), decision);
    }
    let reserved: Vec<&str> = plan
        .iter()
        .filter_map(|d| match d {
            Decision::Reserved { card_id, .. } => Some(card_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reserved, vec![high.id.as_str()], "highest priority wins");

    assert!(plan.iter().any(|d| {
        matches!(
            d,
            Decision::Waiting {
                card_id,
                reason: WaitReason::UnfinishedDependencies(ids)
            } if card_id == &blocked.id && ids == &vec![high.id.clone()]
        )
    }));
    assert!(plan.iter().any(|d| {
        matches!(
            d,
            Decision::Waiting {
                card_id,
                reason: WaitReason::NotReady(CardStatus::Draft)
            } if card_id == &draft.id
        )
    }));
    assert!(
        plan.iter()
            .filter(|d| matches!(
                d,
                Decision::Waiting {
                    reason: WaitReason::CapacityFull { .. },
                    ..
                }
            ))
            .count()
            >= 1
    );

    let first = dispatcher.dispatch(&project.id).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].card_id, high.id);
    assert_eq!(board.card(&high.id).unwrap().status, CardStatus::Running);
    let second = dispatcher.dispatch(&project.id).unwrap();
    assert!(second.is_empty(), "no duplicate attempt for a running card");
    assert_eq!(board.attempts(&high.id).unwrap().len(), 1);

    // With more capacity the tied cards are chosen oldest first.
    let wide = Dispatcher::new(board.clone(), 5);
    let plan_wide = wide.plan(&project.id).unwrap();
    println!("PLAN capacity=5");
    for decision in &plan_wide {
        println!("  {} {:?}", decision.card_id(), decision);
    }
    let order: Vec<&str> = plan_wide
        .iter()
        .filter_map(|d| match d {
            Decision::Reserved { card_id, .. } => Some(card_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        vec![
            tie_old.id.as_str(),
            tie_new.id.as_str(),
            low.id.as_str(),
            dep_ready.id.as_str()
        ],
        "priority then oldest Ready wins"
    );
    let attempts = wide.dispatch(&project.id).unwrap();
    assert_eq!(attempts.len(), 4);
}

#[test]
fn dependency_cycles_are_rejected() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("cycle").unwrap();
    let a = board.create_card(&project.id, "a", "", 0, &[]).unwrap();
    let b = board
        .create_card(&project.id, "b", "", 0, &[&a.id])
        .unwrap();
    board.add_dependency(&a.id, &b.id).unwrap_err();
    assert_eq!(
        board.add_dependency(&a.id, &b.id),
        Err(BoardError::Cycle(format!("{} -> {}", a.id, b.id)))
    );
    assert!(board.card(&a.id).unwrap().dependencies.is_empty());
}
