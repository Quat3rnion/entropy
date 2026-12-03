//! Session search, explicit unknown outcomes and operator notifications.

use harness::controller::Controller;
use harness::notifications::{NotificationKind, NotificationStore};
use harness::server::Api;
use harness::sessions::{SessionRegistry, SessionStatus};
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

fn value(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn unknown_sessions_require_explicit_reconciliation_and_are_searchable() {
    let registry = SessionRegistry::open_in_memory().unwrap();
    let session = registry
        .create("reviewer", "demo", "review contracts")
        .unwrap();
    registry
        .append(&session.id, "assistant", "cache-hit rate is high")
        .unwrap();
    registry
        .set_status(&session.id, SessionStatus::Unknown)
        .unwrap();

    let found = registry.search("demo", "cache-hit").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, session.id);
    assert!(registry.search("other", "cache-hit").unwrap().is_empty());

    assert!(registry
        .reconcile(&session.id, SessionStatus::Running)
        .is_err());
    registry
        .reconcile(&session.id, SessionStatus::Failed)
        .unwrap();
    assert_eq!(
        registry.get(&session.id).unwrap().unwrap().status,
        SessionStatus::Failed
    );
    assert!(registry
        .reconcile(&session.id, SessionStatus::Completed)
        .is_err());
}

#[test]
fn notifications_persist_and_can_be_marked_read() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("m13-notifications-{}.db", Uuid::new_v4()));
    {
        let store = NotificationStore::open(&path).unwrap();
        let notice = store
            .append(
                NotificationKind::Question,
                "Operator question",
                "Which contract?",
                Some("card-1"),
                Some("ses-1"),
            )
            .unwrap();
        assert!(!notice.read);
        assert_eq!(store.list(true).unwrap().len(), 1);
        store.mark_read(&notice.id).unwrap();
        assert!(store.list(true).unwrap().is_empty());
        assert_eq!(store.list(false).unwrap().len(), 1);
    }
    {
        let reopened = NotificationStore::open(&path).unwrap();
        assert_eq!(reopened.list(false).unwrap()[0].title, "Operator question");
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn notification_and_search_are_reachable_through_the_api() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m13-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let session = controller
        .sessions
        .create("coder", "demo", "investigate")
        .unwrap();
    controller
        .sessions
        .set_status(&session.id, SessionStatus::Unknown)
        .unwrap();

    let (status, body) = api.handle("GET", "/api/notifications?unread=1", "");
    assert_eq!(status, 200);
    assert!(value(&body).is_array());

    let (status, body) = api.handle("GET", "/api/sessions/search?project=demo&q=investigate", "");
    assert_eq!(status, 200);
    assert_eq!(value(&body).as_array().unwrap().len(), 1);

    let (status, body) = api.handle(
        "POST",
        &format!("/api/sessions/{}/reconcile", session.id),
        &json!({"status":"completed"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        controller
            .sessions
            .get(&session.id)
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Completed
    );
}
