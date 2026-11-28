//! Project skill lifecycle and consumption provenance.

use harness::board::Board;
use harness::skills::{SkillError, SkillStore};
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn later_cards_load_automatic_and_requested_revisions() {
    let board = Board::open_in_memory().unwrap();
    let a = board.create_project("A").unwrap();
    let b = board.create_project("B").unwrap();
    let origin = board.create_card(&a.id, "Learn", "", 0, &[]).unwrap();
    let later = board.create_card(&a.id, "Reuse", "", 0, &[]).unwrap();
    let other = board.create_card(&b.id, "Other", "", 0, &[]).unwrap();
    let path = scratch_root().join(format!("m6-skills-{}.db", Uuid::new_v4()));
    let store = SkillStore::open(&path).unwrap();
    let v1 = store
        .publish(
            &board,
            &origin.id,
            "checklist",
            "Record exit status",
            Some("verify"),
        )
        .unwrap();
    let manual = store
        .publish(&board, &origin.id, "manual", "Review prerequisites", None)
        .unwrap();
    store
        .publish(
            &board,
            &other.id,
            "checklist",
            "B-only procedure",
            Some("verify"),
        )
        .unwrap();
    assert_eq!(v1.version, 1);
    assert_eq!(v1.origin_card, origin.id);
    assert_eq!(
        store
            .activate(&board, &later.id, "run-1", "verify patch", &[])
            .unwrap(),
        [v1.clone()]
    );
    assert_eq!(
        store
            .activate(&board, &later.id, "run-2", "review patch", &["manual"])
            .unwrap(),
        [manual]
    );
    assert_eq!(
        store
            .activate(&board, &other.id, "run-B", "verify patch", &[])
            .unwrap()[0]
            .procedure,
        "B-only procedure"
    );
    assert!(matches!(
        store.activate(&board, &other.id, "x", "", &["manual"]),
        Err(SkillError::Unavailable)
    ));

    let v2 = store
        .publish(
            &board,
            &later.id,
            "checklist",
            "Record revision",
            Some("verify"),
        )
        .unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(
        store
            .activate(&board, &later.id, "run-3", "verify patch", &[])
            .unwrap(),
        [v2]
    );
    store.disable(&board, &later.id, "checklist").unwrap();
    assert!(store
        .activate(&board, &later.id, "disabled", "verify patch", &[])
        .unwrap()
        .is_empty());
    assert!(matches!(
        store.activate(&board, &later.id, "disabled", "", &["checklist"]),
        Err(SkillError::Unavailable)
    ));
    drop(store);

    let store = SkillStore::open(&path).unwrap();
    assert!(store
        .activate(&board, &later.id, "disabled", "verify patch", &[])
        .unwrap()
        .is_empty());
    assert!(matches!(
        store.rollback(&board, &later.id, "checklist", 99),
        Err(SkillError::Unavailable)
    ));
    store.rollback(&board, &later.id, "checklist", 1).unwrap();
    for _ in 0..2 {
        assert_eq!(
            store
                .activate(&board, &later.id, "run-4", "verify patch", &[])
                .unwrap(),
            [v1.clone()]
        );
    }
    let uses = store.consumptions(&board, &later.id, "checklist").unwrap();
    assert!(uses.iter().all(|item| item.card_id == later.id));
    assert_eq!(
        uses.iter()
            .map(|item| (item.run_id.as_str(), item.version))
            .collect::<Vec<_>>(),
        [("run-1", 1), ("run-3", 2), ("run-4", 1)]
    );
    println!("skills: later card consumed revision 1, then 2; disable survived restart; rollback restored 1 and its origin");
}
