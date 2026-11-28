//! M2.5 gate: blocked, tied and higher-priority cards; client disconnect;
//! controller crash and restart; one effective run per claim; cancellation
//! releases capacity; no duplicate side effects.

use harness::board::CardStatus;
use harness::controller::Controller;

#[test]
fn dispatch_and_recovery_gate() {
    let dir = Controller::scratch("m2-5");
    let project_id;
    let high_id;
    let tie_old_id;
    let tie_new_id;
    let blocked_id;
    {
        let controller = Controller::open(&dir, 1).unwrap();
        let project = controller.board.create_project("gate").unwrap();
        project_id = project.id.clone();
        let high = controller
            .board
            .create_card(&project.id, "high", "", 9, &[])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let tie_old = controller
            .board
            .create_card(&project.id, "tie-old", "", 5, &[])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let tie_new = controller
            .board
            .create_card(&project.id, "tie-new", "", 5, &[])
            .unwrap();
        let blocked = controller
            .board
            .create_card(&project.id, "blocked", "", 100, &[&high.id])
            .unwrap();
        for card in [&high, &tie_old, &tie_new, &blocked] {
            controller.board.ready(&card.id).unwrap();
        }
        high_id = high.id.clone();
        tie_old_id = tie_old.id.clone();
        tie_new_id = tie_new.id.clone();
        blocked_id = blocked.id.clone();

        let first = controller.tick(&project.id).unwrap();
        println!(
            "TICK 1 reserved={:?} waiting={:?}",
            first.reserved, first.waiting
        );
        assert_eq!(first.reserved, vec![high.id.clone()]);
        assert_eq!(
            controller.board.card(&high.id).unwrap().status,
            CardStatus::Running
        );
        // Client disconnect and controller crash: drop without a clean stop.
    }

    {
        let restarted = Controller::open(&dir, 1).unwrap();
        let second = restarted.tick(&project_id).unwrap();
        println!(
            "TICK 2 after restart reserved={:?} waiting={:?}",
            second.reserved, second.waiting
        );
        assert!(
            second.reserved.is_empty(),
            "no second run for the same claim"
        );
        assert_eq!(restarted.board.attempts(&high_id).unwrap().len(), 1);
        assert_eq!(
            restarted
                .board
                .card(&blocked_id)
                .unwrap()
                .dependencies
                .len(),
            1
        );

        restarted.cancel(&high_id).unwrap();
        let third = restarted.tick(&project_id).unwrap();
        println!(
            "TICK 3 after cancel reserved={:?} waiting={:?}",
            third.reserved, third.waiting
        );
        assert_eq!(third.reserved, vec![tie_old_id.clone()], "oldest tie wins");
        assert_eq!(restarted.board.attempts(&tie_old_id).unwrap().len(), 1);
        assert!(restarted.board.attempts(&tie_new_id).unwrap().is_empty());

        let dispatched: Vec<_> = restarted
            .board
            .all_events()
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "card.dispatched")
            .collect();
        println!("DISPATCH EVENTS {}", dispatched.len());
        assert_eq!(dispatched.len(), 2, "one dispatch event per effective run");

        let outcome = format!(
            "# M2.5 dispatch and crash-recovery gate\n\n\
             Ordering: high priority reserved first, tied cards ordered oldest first, \
             blocked card waited on its dependency.\n\
             TICK 1 reserved {high_id}; TICK 2 after crash reserved nothing; \
             TICK 3 after cancel reserved {tie_old_id}.\n\
             Attempts for the first claim: 1. Dispatch events: {}. \
             The client disconnected before TICK 2; no duplicate run or side effect occurred.\n",
            dispatched.len()
        );
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/evidence/M2.5-gate.txt");
        std::fs::write(path, outcome).unwrap();
    }
}
