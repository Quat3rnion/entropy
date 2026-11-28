//! M7.3/M7.4 acceptance: two threads bound to different sessions, replay
//! dedup, privacy filtering, locking and recoverable delivery failure.

use harness::discord::{Bridge, BridgeError, InboundEvent, OutboundKind};

fn event(id: &str, thread: &str, user: &str, text: &str) -> InboundEvent {
    InboundEvent {
        id: id.to_string(),
        thread_id: thread.to_string(),
        user_id: user.to_string(),
        text: text.to_string(),
    }
}

#[test]
fn two_threads_route_to_two_sessions_without_cross_delivery() {
    let bridge = Bridge::new();
    bridge.bind("thread-A", "session-A", &["user-1"]).unwrap();
    bridge.bind("thread-B", "session-B", &["user-2"]).unwrap();

    let received = bridge
        .receive(&event("evt-1", "thread-A", "user-1", "start the feature"))
        .unwrap();
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].kind, OutboundKind::Ack);
    assert!(received.iter().all(|o| o.session_id == "session-A"));
    assert!(received.iter().all(|o| o.thread_id == "thread-A"));

    let replayed = bridge
        .receive(&event("evt-1", "thread-A", "user-1", "start the feature"))
        .unwrap();
    assert!(replayed.is_empty(), "replayed event must not deliver twice");

    let unauthorized = bridge.receive(&event("evt-2", "thread-A", "user-2", "steer"));
    assert!(matches!(
        unauthorized,
        Err(BridgeError::Unauthorized { .. })
    ));

    let posted = bridge
        .post("thread-B", "https://example.test/card/1", None)
        .unwrap();
    assert_eq!(posted.session_id, "session-B");
    assert_eq!(posted.kind, OutboundKind::Link);
}

#[test]
fn private_context_and_approvals_stay_off_the_channel() {
    let bridge = Bridge::new();
    bridge.bind("thread-A", "session-A", &["user-1"]).unwrap();

    let private = bridge.post("thread-A", "summary", Some("private memory: secret"));
    assert!(matches!(private, Err(BridgeError::ApprovalOffChannel(_))));
    let approval = bridge.post("thread-A", "please approve merge", None);
    assert!(matches!(approval, Err(BridgeError::ApprovalOffChannel(_))));

    let posted = bridge
        .post(
            "thread-A",
            "worker used SECRET-DUMMY-1234 for login and api_key=abc123",
            None,
        )
        .unwrap();
    assert!(!posted.text.contains("SECRET-DUMMY-1234"));
    assert!(!posted.text.contains("abc123"));
    assert!(posted.text.contains("[redacted]"));
}

#[test]
fn delivery_failure_is_recoverable_and_thread_can_be_locked() {
    let bridge = Bridge::new();
    bridge.bind("thread-A", "session-A", &["user-1"]).unwrap();
    bridge
        .fail_delivery("thread-A", "board delivery failed")
        .unwrap();
    assert_eq!(bridge.failures(), vec!["thread-A".to_string()]);
    assert!(bridge
        .outbox()
        .iter()
        .any(|o| o.kind == OutboundKind::DeliveryFailure));

    let restored = bridge.restore_delivery("thread-A").unwrap();
    assert_eq!(restored.text, "delivery restored for this thread");
    assert!(bridge.failures().is_empty());

    bridge.lock("thread-A").unwrap();
    let locked = bridge.receive(&event("evt-3", "thread-A", "user-1", "steer"));
    assert!(matches!(locked, Err(BridgeError::Locked(_))));
}
