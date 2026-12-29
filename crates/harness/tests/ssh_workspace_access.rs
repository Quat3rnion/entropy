//! SSH workspace Files and Terminal guards (t_931834d1). An SSH project
//! has no local directory, so the file and terminal surface routes it
//! through the guarded workspace session. Original editing and PTY access
//! need a real signed-in Admin or Owner session: the launch-scoped loopback
//! proof never stands in for it. The access probe answers honestly from the
//! controller's own state: an SSH project is available only while its
//! profile is enrolled with a confirmed host-key pin. No real host runs
//! here; every refusal is decided before any remote call.

use harness::board::SshLocation;
use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

struct Fixture {
    controller: Arc<Controller>,
    project: String,
}

fn fixture() -> Fixture {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("ssh-ws-access"), 1).unwrap());
    let project = controller.board.create_project("remote").unwrap().id;
    controller
        .board
        .attach_ssh_location(
            &project,
            &SshLocation {
                profile_id: "sshprof-absent".into(),
                directory: "/srv/checkout".into(),
            },
        )
        .unwrap();
    Fixture {
        controller,
        project,
    }
}

fn direct() -> Option<harness::server::Transport> {
    Some(harness::server::Transport {
        loopback: true,
        direct_authority: true,
    })
}

#[test]
fn the_loopback_proof_never_stands_in_for_a_signed_in_admin_on_ssh() {
    let fixture = fixture();
    let api = Api::new(fixture.controller.clone());
    let proof = api.interactive_proof().to_string();
    let body = json!({"project": fixture.project, "path": "README.md"}).to_string();

    // Sign-in off: the interactive guard passes on the loopback proof, so
    // the request reaches the handler. The SSH branch must still refuse:
    // original editing needs a real signed-in Admin or Owner session.
    let (status, text) =
        api.handle_with_proof("POST", "/api/fs/edit", &body, None, Some(&proof), direct());
    assert_eq!(status, 403, "{text}");
    assert!(text.contains("signed-in admin"), "{text}");

    let (status, text) = api.handle_with_proof(
        "POST",
        "/api/terminal/open",
        &json!({"project": fixture.project, "cols": 80, "rows": 24}).to_string(),
        None,
        Some(&proof),
        direct(),
    );
    assert_eq!(status, 403, "{text}");
    assert!(text.contains("signed-in admin"), "{text}");
}

#[test]
fn a_signed_in_admin_is_not_refused_by_the_ssh_guard() {
    let fixture = fixture();
    fixture
        .controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    fixture.controller.auth.set_required(true).unwrap();
    let admin = fixture
        .controller
        .auth
        .authenticate("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let api = Api::new(fixture.controller.clone());
    // The guard passes; the remote call itself cannot resolve the absent
    // profile, so any refusal here is not the guard's 403.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/fs/edit",
        &json!({"project": fixture.project, "path": "README.md"}).to_string(),
        Some(&admin.token),
    );
    assert_ne!(status, 403, "{text}");
    assert!(!text.contains("signed-in admin"), "{text}");
}

#[test]
fn the_probe_answers_from_the_profile_store_without_touching_a_host() {
    let fixture = fixture();
    let api = Api::new(fixture.controller.clone());
    let body = json!({"project": fixture.project}).to_string();

    // An SSH project with no enrolled profile is unavailable: honest false,
    // never a local fallback and never a disclosure.
    let (status, text) =
        api.handle_with_proof("POST", "/api/fs/access", &body, None, None, direct());
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"edit": false, "terminal": false}),
        "an SSH project without a confirmed profile must not offer editing"
    );

    // Enrolling the referenced profile without a confirmed pin stays false.
    let store = harness::ssh_projects::ProfileStore::open(&fixture.controller.dir).unwrap();
    let keys = fixture.controller.dir.join("ssh-keys");
    std::fs::create_dir_all(&keys).unwrap();
    let key = keys.join("unit-test-key");
    std::fs::write(&key, b"unit test key\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let profile = store
        .enroll(harness::ssh_projects::NewProfile {
            project_id: fixture.project.clone(),
            name: "Unit".into(),
            alias: "unit".into(),
            address: "target.example".into(),
            user: "deploy".into(),
            port: 22,
            key_refs: vec!["unit-test-key".into()],
            agent_keys: vec![],
            jump: None,
        })
        .unwrap();
    // Re-point the location at the enrolled profile: attach refuses while a
    // location exists, so detach the placeholder first. An enrolled profile
    // forces sign-in on, so the honest probe now needs a signed-in admin.
    fixture
        .controller
        .board
        .detach_ssh_location(&fixture.project)
        .unwrap();
    fixture
        .controller
        .board
        .attach_ssh_location(
            &fixture.project,
            &SshLocation {
                profile_id: profile.id.clone(),
                directory: "/srv/checkout".into(),
            },
        )
        .unwrap();
    fixture
        .controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    fixture.controller.auth.set_required(true).unwrap();
    let admin = fixture
        .controller
        .auth
        .authenticate("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let (status, text) = api.handle_with_auth("POST", "/api/fs/access", &body, Some(&admin.token));
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"edit": false, "terminal": false}),
        "an unconfirmed host key must not offer editing"
    );

    // A confirmed pin makes the workspace available; the remote shell needs
    // no local PTY, so a probe that can edit can also run one.
    let db = rusqlite::Connection::open(fixture.controller.dir.join("ssh-projects.db")).unwrap();
    let data: String = db
        .query_row(
            "SELECT data FROM ssh_profiles WHERE id = ?1",
            [&profile.id],
            |row| row.get(0),
        )
        .unwrap();
    let mut value: Value = serde_json::from_str(&data).unwrap();
    value["pin"] = json!({"key": "ssh-ed25519 UNIT", "fingerprint": "SHA256:unit"});
    db.execute(
        "UPDATE ssh_profiles SET data = ?1 WHERE id = ?2",
        rusqlite::params![value.to_string(), profile.id],
    )
    .unwrap();
    drop(db);
    let (status, text) = api.handle_with_auth("POST", "/api/fs/access", &body, Some(&admin.token));
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"edit": true, "terminal": true}),
        "a confirmed SSH profile must offer editing and the remote shell"
    );
}
