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

const DAY: i64 = 24 * 60 * 60;

fn scratch_db(name: &str) -> TestDb {
    TestDb(std::env::temp_dir().join(format!("entropy-m19-{name}-{}.sqlite3", Uuid::new_v4())))
}

fn age_session(path: &std::path::Path, token: &str, seconds: i64) {
    let changed = rusqlite::Connection::open(path)
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET last_used_at = ?1 WHERE token_hash = ?2",
            rusqlite::params![
                chrono::Utc::now().timestamp() - seconds,
                Sha256::digest(token.as_bytes()).as_slice()
            ],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

fn session_rows(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM auth_sessions", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_session_ends_after_thirty_days_without_use() {
    let file = scratch_db("idle");
    let store = AuthStore::open(&file.0).unwrap();
    store
        .set_password("alice", Role::Operator, "example password")
        .unwrap();
    let sign_in = || {
        store
            .authenticate("alice", "example password")
            .unwrap()
            .unwrap()
            .token
    };
    let (idle, used) = (sign_in(), sign_in());
    store
        .register_push(&idle, "https://push.example/a", None)
        .unwrap();

    age_session(&file.0, &idle, 31 * DAY);
    age_session(&file.0, &used, 29 * DAY);
    assert!(store.session(&idle).unwrap().is_none());
    assert!(store.session(&used).unwrap().is_some());
    assert!(store.active_push_registrations().unwrap().is_empty());
    sign_in();
    assert_eq!(session_rows(&file.0), 2);

    // A use starts the idle time again.
    let last_used: i64 = rusqlite::Connection::open(&file.0)
        .unwrap()
        .query_row(
            "SELECT last_used_at FROM auth_sessions WHERE token_hash = ?1",
            [Sha256::digest(used.as_bytes()).as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(chrono::Utc::now().timestamp() - last_used < 60);

    // A sign-in also removes the sessions that nobody presents again.
    age_session(&file.0, &used, 31 * DAY);
    sign_in();
    assert_eq!(session_rows(&file.0), 2);

    // A session stays valid when its use cannot be recorded.
    let blocked = sign_in();
    age_session(&file.0, &blocked, DAY);
    rusqlite::Connection::open(&file.0)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER full BEFORE UPDATE ON auth_sessions
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    assert!(store.session(&blocked).unwrap().is_some());
    rusqlite::Connection::open(&file.0)
        .unwrap()
        .execute_batch("DROP TRIGGER full;")
        .unwrap();

    // A clock that goes back does not end a session.
    let ahead = sign_in();
    age_session(&file.0, &ahead, -90 * DAY);
    assert!(store.session(&ahead).unwrap().is_some());
}

#[test]
fn an_upgrade_keeps_sessions_push_registrations_and_old_passwords() {
    use argon2::password_hash::PasswordHasher;
    let file = scratch_db("upgrade");
    let hash = argon2::Argon2::default()
        .hash_password(b"pw")
        .unwrap()
        .to_string();
    let token = "a-session-from-the-earlier-release";
    {
        let db = rusqlite::Connection::open(&file.0).unwrap();
        db.execute_batch(
            "CREATE TABLE auth_principals (
                 id TEXT PRIMARY KEY NOT NULL,
                 name TEXT UNIQUE NOT NULL,
                 role TEXT NOT NULL CHECK (role IN ('viewer', 'operator', 'admin', 'owner')),
                 password_hash TEXT NOT NULL
             );
             CREATE TABLE auth_sessions (
                 token_hash BLOB PRIMARY KEY NOT NULL,
                 principal_id TEXT NOT NULL REFERENCES auth_principals (id),
                 created_at TEXT NOT NULL
             );
             CREATE TABLE auth_push_registrations (
                 id TEXT PRIMARY KEY NOT NULL,
                 controller_id TEXT NOT NULL,
                 session_token_hash BLOB NOT NULL
                 REFERENCES auth_sessions (token_hash) ON DELETE CASCADE,
                 endpoint TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 expires_at TEXT NOT NULL
             );",
        )
        .unwrap();
        db.execute(
            "INSERT INTO auth_principals VALUES ('p1', 'alice', 'owner', ?1)",
            [&hash],
        )
        .unwrap();
        db.execute(
            "INSERT INTO auth_sessions VALUES (?1, 'p1', '2020-01-01T00:00:00+00:00')",
            [Sha256::digest(token.as_bytes()).as_slice()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO auth_push_registrations VALUES
             ('r1', 'c1', ?1, 'https://push.example/a',
              '2020-01-01T00:00:00+00:00', '2999-01-01T00:00:00+00:00')",
            [Sha256::digest(token.as_bytes()).as_slice()],
        )
        .unwrap();
    }

    let store = AuthStore::open(&file.0).unwrap();
    assert!(store.session(token).unwrap().is_some());
    assert_eq!(store.active_push_registrations().unwrap().len(), 1);
    assert!(store.authenticate("alice", "pw").unwrap().is_some());
    let last_used: i64 = rusqlite::Connection::open(&file.0)
        .unwrap()
        .query_row(
            "SELECT last_used_at FROM auth_sessions WHERE created_at LIKE '2020%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(chrono::Utc::now().timestamp() - last_used < 60);
}

fn median(mut run: impl FnMut()) -> std::time::Duration {
    let mut times: Vec<_> = (0..5)
        .map(|_| {
            let start = std::time::Instant::now();
            run();
            start.elapsed()
        })
        .collect();
    times.sort();
    times[2]
}

#[test]
fn an_unknown_name_and_a_closed_setup_do_not_answer_differently() {
    let store = AuthStore::open_in_memory().unwrap();
    store
        .set_password("alice", Role::Owner, "example password")
        .unwrap();
    let known = median(|| assert!(store.authenticate("alice", "wrong").unwrap().is_none()));
    let unknown = median(|| assert!(store.authenticate("nobody", "wrong").unwrap().is_none()));
    assert!(unknown * 4 >= known, "{unknown:?} against {known:?}");

    // A closed setup refuses before it hashes the password.
    let closed = median(|| {
        assert!(store
            .setup_owner("eve", "another password")
            .unwrap()
            .is_none())
    });
    assert!(closed * 4 < known, "{closed:?} against {known:?}");
}

#[test]
fn a_new_password_has_at_least_twelve_characters() {
    let store = AuthStore::open_in_memory().unwrap();
    let short = "elevenchars";
    let refused = |result: Result<(), String>| {
        let error = result.unwrap_err();
        assert!(error.contains("12 characters"), "{error}");
    };
    refused(store.setup_owner("root", short).map(drop));
    let owner = store.setup_owner("root", "twelve chars").unwrap().unwrap();
    refused(store.set_password("bo", Role::Viewer, short).map(drop));
    store
        .set_password("bo", Role::Viewer, "éééééééééééé")
        .unwrap();
    refused(store.set_password("bo", Role::Viewer, short).map(drop));
    let link = store
        .issue_link(&owner.token, "bo", Role::Viewer, true)
        .unwrap();
    refused(store.redeem_link(&link, short).map(drop));
    store.redeem_link(&link, "a long enough one").unwrap();
}
