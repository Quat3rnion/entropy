//! Operator broadcast: stable message IDs, receipts, explicit recipients.

use harness::messaging::Messaging;
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn broadcast_deduplicates_and_returns_one_receipt_per_recipient() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m9-broadcast-{}.db", Uuid::new_v4()));

    let first = {
        let messaging = Messaging::open(&path).unwrap();
        let receipts = messaging
            .broadcast(
                "operator",
                "demo",
                "release",
                "freeze the target branch",
                &["worker-b", "worker-a", "worker-a"],
            )
            .unwrap();
        assert_eq!(receipts.len(), 2, "duplicate recipients collapse");
        assert!(receipts.iter().all(|r| r.state == "delivered"));
        assert_eq!(receipts[0].recipient, "worker-a");
        assert_eq!(receipts[1].recipient, "worker-b");
        receipts[0].message_id
    };

    {
        let reopened = Messaging::open(&path).unwrap();
        let replay = reopened
            .broadcast(
                "operator",
                "demo",
                "release",
                "freeze the target branch",
                &["worker-a", "worker-b"],
            )
            .unwrap();
        assert_eq!(replay[0].message_id, first, "same broadcast, same message");
        let reader = reopened.worker("demo", "worker-a").unwrap();
        let unread = reader
            .call(harness::messaging::MessagingTool::Unread { limit: 10 })
            .unwrap();
        assert!(unread.to_string().contains("freeze the target branch"));
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn broadcast_rejects_empty_recipients() {
    let messaging = Messaging::open_in_memory().unwrap();
    let err = messaging.broadcast("operator", "demo", "all", "hello", &[]);
    assert!(err.is_err());
}
