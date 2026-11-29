use harness::board::{Block, BlockKind, Board, BoardError, Card, CardStatus};

fn draft(board: &Board, project: &str, title: &str) -> Card {
    board.create_card(project, title, "", 0, &[]).unwrap()
}

fn ready(board: &Board, project: &str, title: &str) -> Card {
    board.ready(&draft(board, project, title).id).unwrap()
}

fn review(board: &Board, card_id: &str) {
    board.mark_running(card_id).unwrap();
    board.request_review(card_id).unwrap();
}

#[test]
fn triage_requires_specification_before_promotion() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("workflow").unwrap();
    let card = board
        .create_triage_card(&project.id, "Investigate", "Original brief", 5)
        .unwrap();

    assert_eq!(card.status, CardStatus::Triage);
    assert!(board.ready(&card.id).is_err());
    assert!(board.promote_ready(&project.id).unwrap().is_empty());
    assert_eq!(
        board
            .specify_card(
                &card.id,
                "Fix the issue",
                "Use a regression test",
                "Test passes"
            )
            .unwrap()
            .status,
        CardStatus::Todo
    );
    let promoted = board.promote_ready(&project.id).unwrap();
    assert_eq!(promoted.len(), 1);
    assert_eq!(promoted[0].id, card.id);
    assert_eq!(promoted[0].status, CardStatus::Ready);
    assert_eq!(promoted[0].body, "Original brief");
    assert!(board.promote_ready(&project.id).unwrap().is_empty());
    assert_eq!(
        board
            .events(&card.id)
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        ["card.created", "card.specified", "card.promoted"]
    );
}

#[test]
fn decomposition_waits_for_every_parent_before_automatic_promotion() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("workflow").unwrap().id;
    let parent = ready(&board, &project, "Parent");
    let second = ready(&board, &project, "Second parent");
    let child = ready(&board, &project, "Child");

    board.decompose(&parent.id, &child.id).unwrap();
    board.link(&second.id, &child.id).unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Todo);
    assert!(board.promote_ready(&project).unwrap().is_empty());
    assert!(board.mark_running(&child.id).is_err());
    assert!(matches!(
        board.link(&child.id, &parent.id),
        Err(BoardError::Cycle(_))
    ));

    review(&board, &parent.id);
    board.mark_done(&parent.id).unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Todo);
    board.cancel(&second.id).unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Todo);
    board.archive(&second.id).unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Ready);
    let events = board.all_events().unwrap();
    let archive = events.iter().find(|e| e.kind == "card.archived").unwrap();
    let promoted = events.iter().find(|e| e.kind == "card.promoted").unwrap();
    assert!(archive.seq < promoted.seq);
}

#[test]
fn links_demote_and_unlinks_release_but_running_children_reject_new_edges() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("workflow").unwrap().id;
    let parent = draft(&board, &project, "Parent");
    let child = ready(&board, &project, "Child");
    board.link(&parent.id, &child.id).unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Todo);
    assert!(board.ready(&child.id).is_err());
    assert_eq!(
        board.card(&child.id).unwrap().dependencies,
        [parent.id.clone()]
    );
    assert!(board
        .events(&child.id)
        .unwrap()
        .iter()
        .any(|e| e.kind == "dependency_wait" && e.detail == parent.id));

    board.unlink(&parent.id, &child.id).unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Ready);
    assert!(board.card(&child.id).unwrap().dependencies.is_empty());
    board.mark_running(&child.id).unwrap();
    assert_eq!(
        board.link(&parent.id, &child.id),
        Err(BoardError::RunningChild(child.id.clone()))
    );
    assert!(board.card(&child.id).unwrap().dependencies.is_empty());
}

#[test]
fn review_can_be_reopened_or_returned_for_changes_without_reopening_done() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("workflow").unwrap().id;
    let child = ready(&board, &project, "Child");
    let parent = draft(&board, &project, "Parent");

    review(&board, &child.id);
    assert_eq!(
        board.reopen_review(&child.id).unwrap().status,
        CardStatus::Review
    );
    assert_eq!(
        board
            .request_changes(&child.id, "Reviewer", "Fix the wording")
            .unwrap()
            .status,
        CardStatus::Ready
    );
    review(&board, &child.id);
    board.link(&parent.id, &child.id).unwrap();
    assert_eq!(
        board
            .request_changes(&child.id, "Reviewer", "Wait for the input")
            .unwrap()
            .status,
        CardStatus::Todo
    );
    board.unlink(&parent.id, &child.id).unwrap();
    review(&board, &child.id);
    board.mark_done(&child.id).unwrap();
    assert!(board.reopen_review(&child.id).is_err());
    assert!(board
        .request_changes(&child.id, "Reviewer", "Too late")
        .is_err());
    assert_eq!(
        board.archive(&child.id).unwrap().status,
        CardStatus::Archived
    );
    assert!(board.events(&child.id).unwrap().iter().any(|event| {
        event.kind == "review.changes_requested"
            && event.detail.contains("Reviewer")
            && event.detail.contains("Wait for the input")
    }));
}

#[test]
fn completion_contract_checks_apply_to_both_completion_paths() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("workflow").unwrap().id;
    let card = ready(&board, &project, "Child");
    board
        .set_completion_contract(&card.id, &["tests", "review"])
        .unwrap();
    review(&board, &card.id);
    assert_eq!(
        board.complete_card(&card.id, "Incomplete", r#"{"checks_passed":["tests"]}"#),
        Err(BoardError::MissingCompletionChecks(vec![
            "review".to_string()
        ]))
    );
    assert!(matches!(
        board.mark_done(&card.id),
        Err(BoardError::MissingCompletionChecks(_))
    ));
    assert!(matches!(
        board.complete_card(&card.id, "Bad metadata", "{"),
        Err(BoardError::InvalidCompletionMetadata(_))
    ));
    assert_eq!(board.card(&card.id).unwrap().status, CardStatus::Review);
    assert_eq!(
        board
            .complete_card(
                &card.id,
                "Checks passed",
                r#"{"checks_passed":["review","tests"]}"#
            )
            .unwrap()
            .status,
        CardStatus::Done
    );
    assert_eq!(
        board
            .events(&card.id)
            .unwrap()
            .iter()
            .filter(|event| event.kind == "card.done")
            .count(),
        1
    );
}

#[test]
fn a_second_same_cause_block_after_unblock_requires_triage() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("workflow").unwrap().id;
    let card = ready(&board, &project, "Child");
    review(&board, &card.id);
    assert_eq!(
        board
            .block_card(&card.id, BlockKind::NeedsInput, "No answer")
            .unwrap()
            .status,
        CardStatus::Blocked
    );
    assert_eq!(
        board.unblock_card(&card.id).unwrap().status,
        CardStatus::Review
    );
    assert_eq!(
        board
            .block_card(&card.id, BlockKind::Capability, "No answer")
            .unwrap()
            .status,
        CardStatus::Blocked
    );
    assert_eq!(board.resume(&card.id).unwrap().status, CardStatus::Review);
    assert_eq!(
        board
            .block_card(&card.id, BlockKind::NeedsInput, "No answer")
            .unwrap()
            .status,
        CardStatus::Triage
    );
    assert!(board.unblock_card(&card.id).is_err());
    let last = board.events(&card.id).unwrap().pop().unwrap();
    assert_eq!(last.kind, "block.recurrence_triage");
    let block: Block = serde_json::from_str(&last.detail).unwrap();
    assert_eq!(block.card_id, card.id);
    assert_eq!(block.count, 2);
    assert_eq!(block.kind, BlockKind::NeedsInput);
    assert_eq!(block.source_phase, CardStatus::Review);
}

#[test]
fn dependency_blocks_wait_and_unblock_respects_open_parents() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("workflow").unwrap().id;
    let parent = ready(&board, &project, "Parent");
    let child = ready(&board, &project, "Dependency block");
    let other = ready(&board, &project, "Input block");
    board.link(&parent.id, &child.id).unwrap();
    board.link(&parent.id, &other.id).unwrap();
    assert_eq!(
        board
            .block_card(&child.id, BlockKind::Dependency, "Parent is open")
            .unwrap()
            .status,
        CardStatus::Todo
    );
    assert_eq!(
        board
            .block_card(&other.id, BlockKind::NeedsInput, "Need approval")
            .unwrap()
            .status,
        CardStatus::Blocked
    );
    assert_eq!(
        board.unblock_card(&other.id).unwrap().status,
        CardStatus::Todo
    );
    board.mark_running(&parent.id).unwrap();
    board.complete_card(&parent.id, "Finished", "{}").unwrap();
    assert_eq!(board.card(&child.id).unwrap().status, CardStatus::Ready);
    assert_eq!(board.card(&other.id).unwrap().status, CardStatus::Ready);
    assert!(board.unblock_card(&child.id).is_err());

    board.mark_running(&child.id).unwrap();
    let blocked = board
        .block_card(&child.id, BlockKind::Transient, "Timeout")
        .unwrap();
    assert_eq!(blocked.status, CardStatus::Blocked);
    assert_eq!(
        board.unblock_card(&child.id).unwrap().status,
        CardStatus::Ready
    );
    board
        .block_card(&child.id, BlockKind::Transient, "New timeout")
        .unwrap();
    assert_eq!(
        board.archive(&child.id).unwrap().status,
        CardStatus::Archived
    );
    assert!(board.unblock_card(&child.id).is_err());
}

#[test]
fn workflow_state_and_events_survive_migration_and_reopen() {
    let path = Board::scratch_db("m15-workflow");
    let (project, parent) = {
        let board = Board::open(&path).unwrap();
        let project = board.create_project("Legacy project").unwrap().id;
        let parent = ready(&board, &project, "Legacy card").id;
        // Remove the additive tables to simulate the old schema without changing its data.
        board
            .conn_for_events()
            .unwrap()
            .execute_batch(
                "DROP TABLE blocks; DROP TABLE card_specs;
             DROP TABLE card_handoffs; DROP TABLE completion_contracts;",
            )
            .unwrap();
        (project, parent)
    };
    let child = {
        let board = Board::open(&path).unwrap();
        assert_eq!(board.card(&parent).unwrap().status, CardStatus::Ready);
        let child = board
            .create_triage_card(&project, "Child", "", 0)
            .unwrap()
            .id;
        board
            .specify_card(&child, "Goal", "Approach", "Acceptance")
            .unwrap();
        board.decompose(&parent, &child).unwrap();
        board.set_completion_contract(&parent, &["tests"]).unwrap();
        review(&board, &parent);
        board
            .block_card(&parent, BlockKind::Transient, "Timeout")
            .unwrap();
        child
    };
    let handoff = r#"{"checks_passed":["tests"],"artifact":"report.txt"}"#;
    {
        let board = Board::open(&path).unwrap();
        assert_eq!(board.card(&child).unwrap().status, CardStatus::Todo);
        assert_eq!(
            board.unblock_card(&parent).unwrap().status,
            CardStatus::Review
        );
        assert_eq!(
            board
                .block_card(&parent, BlockKind::Transient, "Timeout")
                .unwrap()
                .status,
            CardStatus::Triage
        );
        let last = board.events(&parent).unwrap().pop().unwrap();
        assert_eq!(
            serde_json::from_str::<Block>(&last.detail).unwrap().count,
            2
        );
        board
            .specify_card(&parent, "Retry", "Prepare", "Tests pass")
            .unwrap();
        board.promote_ready(&project).unwrap();
        review(&board, &parent);
        assert!(matches!(
            board.complete_card(&parent, "Missing tests", "{}"),
            Err(BoardError::MissingCompletionChecks(_))
        ));
        assert_eq!(board.card(&child).unwrap().status, CardStatus::Todo);
        board.complete_card(&parent, "Verified", handoff).unwrap();
        assert_eq!(board.card(&child).unwrap().status, CardStatus::Ready);
    }
    let board = Board::open(&path).unwrap();
    assert_eq!(board.card(&parent).unwrap().status, CardStatus::Done);
    assert_eq!(board.card(&child).unwrap().status, CardStatus::Ready);
    assert!(board
        .all_events()
        .unwrap()
        .windows(2)
        .all(|pair| pair[0].seq < pair[1].seq));
    // These durable records currently have no separate public read method.
    let conn = board.conn_for_events().unwrap();
    let spec: (String, String, String) = conn
        .query_row(
            "SELECT goal, approach, acceptance FROM card_specs WHERE card_id = ?1",
            [&child],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        spec,
        ("Goal".into(), "Approach".into(), "Acceptance".into())
    );
    let saved: (String, String) = conn
        .query_row(
            "SELECT summary, metadata_json FROM card_handoffs WHERE card_id = ?1",
            [&parent],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(saved, ("Verified".into(), handoff.into()));
    let blocks: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM blocks WHERE card_id = ?1",
            [&parent],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(blocks, 0);
    drop(conn);
    drop(board);
    std::fs::remove_file(path).unwrap();
}
