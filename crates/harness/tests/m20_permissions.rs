use harness::tool_permissions::{
    ApprovalState, PermissionSet, PermissionStore, ToolPermission, ToolRule,
};
use std::path::PathBuf;
use std::sync::Barrier;
use std::thread;
use std::time::Duration;
use ToolPermission::{Allow, Ask, Deny};

fn scratch_db_path() -> PathBuf {
    PathBuf::from("/arboretum").join(format!(
        "entropy-m20-permissions-{}.sqlite",
        uuid::Uuid::new_v4()
    ))
}

#[test]
fn most_specific_rule_wins_or_default_applies() {
    let mut set = PermissionSet {
        default: Ask,
        order: None,
        rules: [
            ("files.*", Deny),
            ("files.read*", Allow),
            ("files.read.secret*", Deny),
            ("files.read", Ask),
        ]
        .into_iter()
        .map(|(pattern, permission)| ToolRule::legacy(pattern, permission))
        .collect(),
    };

    assert_eq!(set.evaluate("files.read"), Ask);
    assert_eq!(set.evaluate("files.read.public"), Allow);
    assert_eq!(set.evaluate("files.read.secret.token"), Deny);
    assert_eq!(set.evaluate("files.write"), Deny);
    assert_eq!(set.evaluate("other"), Ask);
    set.rules.insert(0, ToolRule::legacy("*", Allow));
    assert_eq!(set.evaluate("other"), Allow);
    assert_eq!(set.evaluate("files.write"), Deny);
}

#[test]
fn stores_policy_per_agent_and_denies_when_unset() {
    let store = PermissionStore::open_in_memory().unwrap();
    let set: PermissionSet = serde_json::from_value(serde_json::json!({
        "default": "deny",
        "rules": [
            {"pattern": "files.read", "permission": "allow"},
            {"pattern": "files.*", "permission": "ask"}
        ]
    }))
    .unwrap();

    assert_eq!(store.get("unknown").unwrap().evaluate("files.read"), Deny);
    store.set("agent-a", &set).unwrap();
    assert_eq!(store.get("agent-a").unwrap(), set);
    assert_eq!(
        serde_json::to_value(store.get("agent-a").unwrap()).unwrap()["default"],
        "deny"
    );
    assert_eq!(store.get("agent-b").unwrap().evaluate("files.read"), Deny);

    let replacement = PermissionSet {
        default: Ask,
        order: None,
        rules: vec![],
    };
    store.set("agent-a", &replacement).unwrap();
    assert_eq!(store.get("agent-a").unwrap(), replacement);
}

#[test]
fn requests_are_deduplicated_and_only_pending_requests_can_change() {
    let store = PermissionStore::open_in_memory().unwrap();
    let request = store.request("agent-a", "files.read", "hash-1").unwrap();
    assert_eq!(request.state, ApprovalState::Pending);
    assert_eq!(request.agent, "agent-a");
    assert_eq!(request.tool, "files.read");
    assert_eq!(request.arguments_hash, "hash-1");
    assert_eq!(
        store.request("agent-a", "files.read", "hash-1").unwrap(),
        request
    );

    let approved = store.approve(&request.id).unwrap();
    assert_eq!(approved.state, ApprovalState::Approved);
    assert_eq!(approved.id, request.id);
    assert_eq!(approved.created_at, request.created_at);
    assert!(store.approve(&request.id).is_err());
    assert!(store.deny(&request.id).is_err());
    assert_eq!(
        store.request("agent-a", "files.read", "hash-1").unwrap(),
        approved
    );

    let other = store.request("agent-a", "files.read", "hash-2").unwrap();
    assert_ne!(other.id, request.id);
    let denied = store.deny(&other.id).unwrap();
    assert_eq!(denied.state, ApprovalState::Denied);
    assert!(store.approve(&other.id).is_err());
    assert!(store.deny(&other.id).is_err());
    assert_eq!(
        store.request("agent-a", "files.read", "hash-2").unwrap(),
        denied
    );
    assert!(store.approve("unknown").is_err());
}

#[test]
fn decisions_are_cached_only_for_the_exact_finalized_call() {
    let store = PermissionStore::open_in_memory().unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-1").unwrap(),
        None
    );
    let first = store.request("agent-a", "files.read", "hash-1").unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-1").unwrap(),
        None
    );
    store.approve(&first.id).unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-1").unwrap(),
        Some(true)
    );
    for (agent, tool, hash) in [
        ("agent-b", "files.read", "hash-1"),
        ("agent-a", "files.write", "hash-1"),
        ("agent-a", "files.read", "hash-2"),
    ] {
        assert_eq!(store.decision(agent, tool, hash).unwrap(), None);
    }

    let second = store.request("agent-a", "files.read", "hash-2").unwrap();
    store.deny(&second.id).unwrap();
    assert_eq!(
        store.decision("agent-a", "files.read", "hash-2").unwrap(),
        Some(false)
    );
}

#[test]
fn pending_lists_only_unresolved_requests_for_the_selected_agent() {
    let store = PermissionStore::open_in_memory().unwrap();
    let first = store.request("agent-a", "files.read", "hash-1").unwrap();
    let second = store.request("agent-b", "files.read", "hash-1").unwrap();
    assert_eq!(store.pending(None).unwrap().len(), 2);
    assert_eq!(store.pending(Some("agent-a")).unwrap(), vec![first.clone()]);
    assert!(store.pending(Some("unknown")).unwrap().is_empty());

    store.approve(&first.id).unwrap();
    assert_eq!(store.pending(None).unwrap(), vec![second.clone()]);
    store.deny(&second.id).unwrap();
    assert!(store.pending(None).unwrap().is_empty());
}

#[test]
fn policies_and_approval_records_survive_reopen() {
    let path = scratch_db_path();
    let set = PermissionSet {
        default: Deny,
        order: None,
        rules: vec![ToolRule::legacy("files.*", Ask)],
    };
    let (approved, pending) = {
        let store = PermissionStore::open(&path).unwrap();
        store.set("agent-a", &set).unwrap();
        let created = store.request("agent-a", "files.read", "hash-1").unwrap();
        let approved = store.approve(&created.id).unwrap();
        let pending = store.request("agent-a", "files.read", "hash-2").unwrap();
        (approved, pending)
    };
    {
        let store = PermissionStore::open(&path).unwrap();
        assert_eq!(store.get("agent-a").unwrap(), set);
        assert_eq!(
            store.decision("agent-a", "files.read", "hash-1").unwrap(),
            Some(true)
        );
        assert_eq!(
            store.request("agent-a", "files.read", "hash-1").unwrap(),
            approved
        );
        assert_eq!(store.pending(None).unwrap(), vec![pending]);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn request_waits_for_another_connection_to_release_the_write_lock() {
    let path = scratch_db_path();
    let store = PermissionStore::open(&path).unwrap();
    let mut blocker = rusqlite::Connection::open(&path).unwrap();
    let write_lock = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let start = Barrier::new(2);
    let request = thread::scope(|scope| {
        let requester = scope.spawn(|| {
            start.wait();
            store.request("agent", "files.read", "hash")
        });
        start.wait();
        // Hold the lock past the original five-second busy timeout.
        thread::sleep(Duration::from_secs(7));
        write_lock.rollback().unwrap();
        requester.join().unwrap()
    });

    drop((store, blocker));
    std::fs::remove_file(path).unwrap();
    assert_eq!(
        request
            .expect("request should wait for the write lock")
            .state,
        ApprovalState::Pending
    );
}

#[test]
fn concurrent_connections_share_one_request_and_one_final_decision() {
    let path = scratch_db_path();
    let first = PermissionStore::open(&path).unwrap();
    let second = PermissionStore::open(&path).unwrap();
    let start = Barrier::new(2);
    let resolve = Barrier::new(2);
    let (first_outcome, second_outcome) = thread::scope(|scope| {
        let handle = scope.spawn(|| {
            start.wait();
            let request = first.request("agent", "files.read", "hash");
            resolve.wait();
            let request = request.unwrap();
            let outcome = first.approve(&request.id).ok();
            (request, outcome)
        });
        start.wait();
        let request = second.request("agent", "files.read", "hash");
        resolve.wait();
        let request = request.unwrap();
        let outcome = second.deny(&request.id).ok();
        (handle.join().unwrap(), (request, outcome))
    });
    assert_eq!(first_outcome.0, second_outcome.0);
    let approved = first_outcome.1.is_some();
    assert_ne!(approved, second_outcome.1.is_some());
    assert_eq!(
        first.decision("agent", "files.read", "hash").unwrap(),
        Some(approved)
    );
    drop((first, second));
    std::fs::remove_file(path).unwrap();
}
