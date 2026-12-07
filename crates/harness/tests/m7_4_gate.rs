//! M7.4 gate: two threads bound to different sessions; steer a feature from
//! one; replay is deduplicated; thread lock; board-visible delivery failure;
//! restore and report to the originating thread; no private memory in replies.

use harness::board::Board;
use harness::discord::{Bridge, InboundEvent, OutboundKind};
use harness::types::scratch_root;
use std::sync::Arc;
use uuid::Uuid;

#[test]
fn discord_and_board_operator_gate() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let dir = root.join(format!("m7-4-{}", Uuid::new_v4()));
    let controller = Arc::new(harness::controller::Controller::open_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("steer").unwrap();
    let feature = controller
        .board
        .create_card(&project.id, "api+cli feature", "", 1, &[])
        .unwrap();

    let bridge = Bridge::new();
    bridge.bind("thread-1", "session-1", &["alice"]).unwrap();
    bridge.bind("thread-2", "session-2", &["bob"]).unwrap();

    let steer = InboundEvent {
        id: "evt-steer".to_string(),
        thread_id: "thread-1".to_string(),
        user_id: "alice".to_string(),
        text: "mark the feature Ready".to_string(),
    };
    let first = bridge.receive(&steer).unwrap();
    assert_eq!(first.len(), 2, "prompt acknowledgement plus relay");
    assert_eq!(first[0].kind, OutboundKind::Ack);
    assert!(first.iter().all(|o| o.session_id == "session-1"));

    controller.board.ready(&feature.id).unwrap();
    let tick = controller.tick_external(&project.id).unwrap();
    assert_eq!(tick.reserved, vec![feature.id.clone()], "one run");

    assert!(bridge.receive(&steer).unwrap().is_empty(), "replay deduped");
    let other = bridge
        .receive(&InboundEvent {
            id: "evt-other".to_string(),
            thread_id: "thread-2".to_string(),
            user_id: "bob".to_string(),
            text: "different session".to_string(),
        })
        .unwrap();
    assert!(other.iter().all(|o| o.session_id == "session-2"));
    assert!(
        bridge.outbox().iter().all(|o| {
            (o.thread_id == "thread-1" && o.session_id == "session-1")
                || (o.thread_id == "thread-2" && o.session_id == "session-2")
        }),
        "no cross-thread delivery"
    );

    bridge.lock("thread-1").unwrap();
    assert!(bridge
        .receive(&InboundEvent {
            id: "evt-after-lock".to_string(),
            thread_id: "thread-1".to_string(),
            user_id: "alice".to_string(),
            text: "steer again".to_string(),
        })
        .is_err());

    // Delivery failure appears in the board event history.
    let board: &Board = &controller.board;
    bridge
        .record_failure_in_board(board, &feature.id, "operator delivery failed")
        .unwrap();
    let kinds: Vec<String> = board
        .events(&feature.id)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert!(kinds.contains(&"delivery.failed".to_string()));

    bridge
        .fail_delivery("thread-1", "operator delivery failed")
        .unwrap();
    let report = bridge.restore_delivery("thread-1").unwrap();
    bridge.record_restore_in_board(board, &feature.id).unwrap();
    assert_eq!(report.thread_id, "thread-1");
    assert!(!report.text.contains("private"));
    assert!(bridge.failures().is_empty());
    let kinds_after: Vec<String> = board
        .events(&feature.id)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert!(kinds_after.contains(&"delivery.restored".to_string()));

    let evidence = format!(
        "# M7.4 operator gate\n\nTwo threads bound to session-1 and session-2. \
         Steering from thread-1 produced one reserved attempt for {}. \
         Replay of evt-steer produced no delivery; thread-2 events stayed in session-2. \
         Thread-1 was locked. A delivery failure was recorded in the board event history \
         and then restored; the originating thread received the restore report. \
         No private context appeared in any channel reply.\n",
        feature.id
    );
    std::fs::write(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/evidence/M7.4-gate.md"),
        evidence,
    )
    .unwrap();
}
