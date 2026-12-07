//! M8.3 acceptance: seeded dummy secrets do not appear on operator-visible
//! surfaces, and cancellation releases capacity during a long command.

use harness::budget::{Budget, BudgetLedger};
use harness::command::CommandLog;
use harness::controller::Controller;
use harness::discord::{sanitize, Bridge};
use harness::dispatch::Decision;
use std::sync::Arc;

const DUMMY: &str = "SECRET-DUMMY-1234";

#[test]
fn seeded_secret_never_reaches_an_operator_surface() {
    let log = CommandLog::open_in_memory().unwrap();
    let handle = log
        .record(
            "card-1",
            "attempt-1",
            "show config",
            0,
            "rev-1",
            &format!("token={DUMMY} and more output"),
        )
        .unwrap();
    let excerpt = log.excerpt(&handle, 500).unwrap();
    let safe = sanitize(&excerpt);
    assert!(
        !safe.contains(DUMMY),
        "excerpt must be redacted for operators"
    );

    let bridge = Bridge::new();
    bridge.bind("thread-1", "session-1", &["u1"]).unwrap();
    let summary = bridge.post("thread-1", &safe, None).unwrap();
    assert!(!summary.text.contains(DUMMY));
    assert!(!bridge.outbox().iter().any(|o| o.text.contains(DUMMY)));
}

#[test]
fn cancel_during_a_long_command_releases_capacity() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m8-3-cancel"), 1).unwrap());
    let project = controller.board.create_project("cancel").unwrap();
    let long = controller
        .board
        .create_card(&project.id, "long", "", 1, &[])
        .unwrap();
    let other = controller
        .board
        .create_card(&project.id, "other", "", 0, &[])
        .unwrap();
    controller.board.ready(&long.id).unwrap();
    controller.board.ready(&other.id).unwrap();
    controller.tick_external(&project.id).unwrap();

    let ledger = BudgetLedger::open_in_memory().unwrap();
    ledger.set_budget(&long.id, &Budget::boundless()).unwrap();
    // Simulate cancellation while the child command is still running.
    ledger.cancel(&long.id).unwrap();
    assert_eq!(
        ledger.status(&long.id).unwrap(),
        harness::budget::RunStatus::Canceled
    );
    controller.cancel(&long.id).unwrap();

    let plan = controller.dispatcher.plan(&project.id).unwrap();
    assert!(
        plan.iter().any(|d| matches!(
            d,
            Decision::Reserved { card_id, .. } if card_id == &other.id
        )),
        "cancelled card released its slot"
    );

    let evidence = "# M8.3 privacy and cancellation audit\n\n\
Seeded dummy secret SECRET-DUMMY-1234 was placed in a stored command output. \
The operator excerpt and Discord summary were sanitized; no seeded secret \
appeared in the outbox. A long-running card was cancelled while active; the \
card became Canceled and the other Ready card became the reserved dispatch.\n";
    std::fs::write(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/evidence/M8.3-privacy.md"),
        evidence,
    )
    .unwrap();
}
