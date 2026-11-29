use harness::auth::{AuthStore, Role};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};
use uuid::Uuid;

#[test]
fn valid_credentials_issue_distinct_sessions() {
    let store = AuthStore::open_in_memory().unwrap();
    let principal = store
        .set_password("alice", Role::Operator, "example password")
        .unwrap();
    assert_eq!(principal.name, "alice");
    assert_eq!(principal.role, Role::Operator);
    assert!(store.authenticate("alice", "wrong").unwrap().is_none());
    assert!(store.authenticate("missing", "wrong").unwrap().is_none());

    let before = chrono::Utc::now();
    let first = store
        .authenticate("alice", "example password")
        .unwrap()
        .unwrap();
    assert_eq!(first.principal, principal);
    assert!(first.created_at >= before && first.created_at <= chrono::Utc::now());
    assert_eq!(store.session(&first.token).unwrap(), Some(principal));

    let second = store
        .authenticate("alice", "example password")
        .unwrap()
        .unwrap();
    assert_ne!(first.token, second.token);
    assert!(store.session("unissued-token").unwrap().is_none());
}

#[test]
fn roles_are_ordered_and_revocation_removes_only_the_named_session() {
    assert!(Role::Viewer < Role::Operator);
    assert!(Role::Operator < Role::Admin);
    assert!(Role::Admin < Role::Owner);
    for (role, key) in [
        (Role::Viewer, "viewer"),
        (Role::Operator, "operator"),
        (Role::Admin, "admin"),
        (Role::Owner, "owner"),
    ] {
        let json = serde_json::Value::String(key.into());
        assert_eq!(serde_json::to_value(role).unwrap(), json);
        assert_eq!(serde_json::from_value::<Role>(json).unwrap(), role);
    }

    let store = AuthStore::open_in_memory().unwrap();
    let principal = store
        .set_password("alice", Role::Admin, "example password")
        .unwrap();
    let active = store
        .authenticate("alice", "example password")
        .unwrap()
        .unwrap();
    let revoked = store
        .authenticate("alice", "example password")
        .unwrap()
        .unwrap();

    assert_eq!(
        store.require(&active.token, Role::Viewer).unwrap(),
        principal
    );
    assert_eq!(
        store.require(&active.token, Role::Admin).unwrap(),
        principal
    );
    let insufficient = store.require(&active.token, Role::Owner).unwrap_err();
    assert!(insufficient.contains("Insufficient"));
    store.revoke(&revoked.token).unwrap();
    assert!(store.session(&revoked.token).unwrap().is_none());
    let missing = store.require(&revoked.token, Role::Viewer).unwrap_err();
    assert!(missing.contains("session"));
    assert_ne!(insufficient, missing);
    assert_eq!(store.session(&active.token).unwrap(), Some(principal));
    store.revoke(&revoked.token).unwrap();
}

#[test]
fn setting_the_same_name_updates_one_principal_and_invalidates_old_sessions() {
    let store = AuthStore::open_in_memory().unwrap();
    assert!(store.set_password(" \t", Role::Viewer, "password").is_err());
    assert!(store.set_password("alice", Role::Viewer, " \n").is_err());

    let original = store
        .set_password("alice", Role::Viewer, "first password")
        .unwrap();
    let previous = store
        .authenticate("alice", "first password")
        .unwrap()
        .unwrap();
    let updated = store
        .set_password("alice", Role::Admin, "second password")
        .unwrap();
    assert_eq!(updated.id, original.id);
    assert_eq!(updated.name, original.name);
    assert_eq!(updated.role, Role::Admin);
    assert!(store.session(&previous.token).unwrap().is_none());
    assert!(store
        .authenticate("alice", "first password")
        .unwrap()
        .is_none());

    let current = store
        .authenticate("alice", "second password")
        .unwrap()
        .unwrap();
    assert_eq!(current.principal, updated);
}

#[test]
fn credentials_and_sessions_persist_without_storing_plaintext() {
    let file = TestDb(PathBuf::from(format!(
        "/arboretum/entropy-m19-auth-{}.sqlite3",
        Uuid::new_v4()
    )));
    let password = "secret-password-for-storage-test";
    let issued = {
        let store = AuthStore::open(&file.0).unwrap();
        store.set_password("alice", Role::Owner, password).unwrap();
        store.set_password("bob", Role::Viewer, password).unwrap();
        store.authenticate("alice", password).unwrap().unwrap()
    };

    let raw = fs::read(&file.0).unwrap();
    for secret in [password, issued.token.as_str()] {
        assert!(!raw
            .windows(secret.len())
            .any(|bytes| bytes == secret.as_bytes()));
    }
    {
        let db = rusqlite::Connection::open(&file.0).unwrap();
        let read_hash = |name| {
            db.query_row(
                "SELECT password_hash FROM auth_principals WHERE name = ?1",
                [name],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
        };
        let alice_hash = read_hash("alice");
        let bob_hash = read_hash("bob");
        assert!(alice_hash.starts_with("$argon2id$"));
        assert!(bob_hash.starts_with("$argon2id$"));
        assert_ne!(alice_hash, bob_hash);
        let stored_token_hash: Vec<u8> = db
            .query_row("SELECT token_hash FROM auth_sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            stored_token_hash.as_slice(),
            Sha256::digest(issued.token.as_bytes()).as_slice()
        );
    }

    {
        let reopened = AuthStore::open(&file.0).unwrap();
        assert_eq!(
            reopened.require(&issued.token, Role::Owner).unwrap(),
            issued.principal
        );
        let signed_in = reopened.authenticate("alice", password).unwrap().unwrap();
        assert_eq!(signed_in.principal, issued.principal);
        reopened.revoke(&issued.token).unwrap();
    }
    let reopened = AuthStore::open(&file.0).unwrap();
    assert!(reopened.session(&issued.token).unwrap().is_none());
}

struct TestDb(PathBuf);

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
