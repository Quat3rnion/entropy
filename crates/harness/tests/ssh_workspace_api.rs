//! Controller SSH workspace routes (t_47ae3c2b, corrected by t_92e11dc6):
//! approved helper install, remote browse and the project location
//! transitions. The surface stays on the in-process handler: no real SSH,
//! no timed retries. Sign-in is the only trust: every route refuses
//! anonymous callers even while sign-in is off. Location transitions are
//! guarded compare-and-set: `expected_directory` is the LOCAL directory the
//! client last saw (null while the project is on an SSH remote) and
//! `expected_ssh_location` the SSH location it last saw; an untrusted,
//! unprovisioned or unreachable target is never attached, and one project
//! lane serializes session use.

use harness::{
    auth::Role, board::SshLocation, controller::Controller, server::Api, ssh_projects::ProfileStore,
};
use serde_json::{json, Value};
use std::sync::Arc;

struct Fixture {
    api: Arc<Api>,
    controller: Arc<Controller>,
    admin: String,
    project: String,
}

fn setup(name: &str) -> Fixture {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap());
    // setup_owner is closed once any user exists, so it goes first.
    let _owner = controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap()
        .token;
    controller
        .auth
        .set_password("admin", Role::Admin, "fixture-pass")
        .unwrap();
    let session = |user: &str| {
        controller
            .auth
            .authenticate(user, "fixture-pass")
            .unwrap()
            .unwrap()
            .token
    };
    let admin = session("admin");
    let api = Arc::new(Api::new(controller.clone()));
    let (status, body) = api.handle("POST", "/api/projects", r#"{"name":"ssh-target"}"#);
    assert_eq!(status, 201, "{body}");
    let project = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    Fixture {
        api,
        controller,
        admin,
        project,
    }
}

/// A valid Ed25519 public-key line for fixtures.
const FIXTURE_PUBLIC_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";

fn install_key(fx: &Fixture, name: &str) {
    let dir = fx.controller.dir.join("ssh-keys");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, b"dummy private key material\n").unwrap();
    std::fs::write(
        dir.join(format!("{name}.pub")),
        format!("{FIXTURE_PUBLIC_KEY}\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for target in [path, dir.join(format!("{name}.pub"))] {
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
}

/// Enroll one key-reference profile on a dead endpoint (connection refused
/// is immediate) and return its id.
fn enroll_profile(fx: &Fixture, alias: &str) -> String {
    install_key(fx, &format!("key-{alias}"));
    let body = json!({
        "project_id": fx.project,
        "name": "Test host",
        "alias": alias,
        "address": "127.0.0.1",
        "user": "deploy",
        "port": 1,
        "key_refs": [format!("key-{alias}")],
        "agent_keys": [],
        "jump": null,
    });
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/profiles",
        &body.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 201, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Confirm the fixture host-key pin without a host (test seam).
fn pin_profile(fx: &Fixture, profile_id: &str) {
    ProfileStore::open(&fx.controller.dir)
        .unwrap()
        .pin_fixture(
            &fx.project,
            profile_id,
            "ssh-ed25519 FIXTURE",
            "SHA256:fixture",
        )
        .unwrap();
}

/// Stash a verified installation record for a profile without provisioning.
fn stash_installation(fx: &Fixture, profile_id: &str) {
    let dir = fx.controller.dir.join("ssh-workspaces");
    std::fs::create_dir_all(&dir).unwrap();
    let installation = json!({
        "project_id": fx.project,
        "profile_id": profile_id,
        "host_fingerprint": "SHA256:fixture",
        "arch": "X86_64",
        "digest": "0".repeat(64),
        "remote_path": "/home/deploy/.entropy/ssh-helper/x/entropy-ssh-helper",
        "installed_at": 0,
    });
    std::fs::write(
        dir.join(format!("{profile_id}.json")),
        installation.to_string(),
    )
    .unwrap();
}

/// A fully trusted profile: pinned and installed, but unreachable.
fn enroll_pinned_installed(fx: &Fixture, alias: &str) -> String {
    let profile = enroll_profile(fx, alias);
    pin_profile(fx, &profile);
    stash_installation(fx, &profile);
    profile
}

fn location_body(project: &str, profile_id: Value, directory: Value) -> Value {
    json!({
        "project": project,
        "profile_id": profile_id,
        "directory": directory,
        "approved": true,
        "expected_directory": Value::Null,
        "expected_ssh_location": Value::Null,
    })
}

#[test]
fn workspace_routes_fail_closed_while_sign_in_is_off() {
    // No users at all: sign-in is off, and the SSH workspace routes must
    // still refuse anonymous callers.
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("ssh-ws-anon"), 1).unwrap());
    let api = Arc::new(Api::new(controller.clone()));
    let (status, body) = api.handle("POST", "/api/projects", r#"{"name":"ssh-target"}"#);
    assert_eq!(status, 201, "{body}");
    let project = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    for (path, body) in [
        (
            "/api/ssh/provision",
            json!({"project": project, "profile_id": "sshprof-x", "approved": true}),
        ),
        (
            "/api/ssh/browse",
            json!({"project": project, "profile_id": "sshprof-x", "directory": ""}),
        ),
        (
            "/api/ssh/location",
            json!({
                "project": project,
                "profile_id": null,
                "directory": null,
                "approved": true,
                "expected_directory": null,
                "expected_ssh_location": null,
            }),
        ),
    ] {
        let (status, body) = api.handle_with_auth("POST", &path, &body.to_string(), None);
        assert_eq!(status, 401, "{path}: {body}");
    }
}

#[test]
fn provision_requires_explicit_approval_and_known_records() {
    let fx = setup("ssh-ws-provision");
    let profile = enroll_profile(&fx, "host-a");
    // approved must be exactly true: an explicit trusted adjacent install.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/provision",
        &json!({"project": fx.project, "profile_id": profile, "approved": false}).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{body}");
    // Unknown project and unknown profile are refused before any transport.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/provision",
        &json!({"project": "prj-missing", "profile_id": profile, "approved": true}).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/provision",
        &json!({"project": fx.project, "profile_id": "sshprof-missing", "approved": true})
            .to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    // Without a confirmed host key the install is refused before any
    // transport, and no installation record is persisted.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/provision",
        &json!({"project": fx.project, "profile_id": profile, "approved": true}).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    assert!(!fx
        .controller
        .dir
        .join("ssh-workspaces")
        .join(format!("{profile}.json"))
        .exists());
}

#[test]
fn browse_validates_input_before_any_transport() {
    let fx = setup("ssh-ws-browse");
    let profile = enroll_profile(&fx, "host-a");
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/browse",
        &json!({"project": "prj-missing", "profile_id": profile, "directory": ""}).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/browse",
        &json!({"project": fx.project, "profile_id": "sshprof-missing", "directory": ""})
            .to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    // A non-empty directory must be an absolute canonical remote path.
    for directory in [
        "relative/path",
        "/srv/../checkout",
        "/srv/",
        "/srv//checkout",
    ] {
        let (status, body) = fx.api.handle_with_auth(
            "POST",
            "/api/ssh/browse",
            &json!({"project": fx.project, "profile_id": profile, "directory": directory})
                .to_string(),
            Some(&fx.admin),
        );
        assert_eq!(status, 400, "{directory}: {body}");
    }
    // An unpinned profile is refused before any transport.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/browse",
        &json!({"project": fx.project, "profile_id": profile, "directory": "/srv/checkout"})
            .to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    // A pinned profile without a stashed installation is refused too.
    pin_profile(&fx, &profile);
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/browse",
        &json!({"project": fx.project, "profile_id": profile, "directory": "/srv/checkout"})
            .to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
}

#[test]
fn location_rejects_stale_untrusted_and_unreachable_targets() {
    let fx = setup("ssh-ws-location-guard");
    let profile = enroll_profile(&fx, "host-a");
    // Approval is explicit.
    let mut body = location_body(&fx.project, json!(profile), json!("/srv/checkout"));
    body["approved"] = json!(false);
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &body.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{body}");
    // Unknown project and unknown profile.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &location_body("prj-missing", json!(profile), json!("/srv/checkout")).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &location_body(
            &fx.project,
            json!("sshprof-missing"),
            json!("/srv/checkout"),
        )
        .to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    // Non-canonical directories are refused.
    for directory in ["relative", "/srv/../x", "/srv/", "/srv//x"] {
        let (status, body) = fx.api.handle_with_auth(
            "POST",
            "/api/ssh/location",
            &location_body(&fx.project, json!(profile), json!(directory)).to_string(),
            Some(&fx.admin),
        );
        assert_eq!(status, 400, "{directory}: {body}");
    }
    // A stale LOCAL expectation (the row has no local directory) is refused.
    let mut stale_local = location_body(&fx.project, json!(profile), json!("/srv/checkout"));
    stale_local["expected_directory"] = json!("/stale/local");
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &stale_local.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    // A stale REMOTE expectation (the project has no SSH remote) is refused.
    let mut stale_remote = location_body(&fx.project, json!(profile), json!("/srv/checkout"));
    stale_remote["expected_ssh_location"] =
        json!({"profile_id": "sshprof-old", "directory": "/srv/old"});
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &stale_remote.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    // An unpinned profile is never attached.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &location_body(&fx.project, json!(profile), json!("/srv/checkout")).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    // A pinned profile without a stashed installation is never attached.
    pin_profile(&fx, &profile);
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &location_body(&fx.project, json!(profile), json!("/srv/checkout")).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    // A trusted but unreachable target fails closed and leaves the board.
    stash_installation(&fx, &profile);
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &location_body(&fx.project, json!(profile), json!("/srv/checkout")).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 502, "{body}");
    let project = fx.controller.board.project(&fx.project).unwrap();
    assert_eq!(project.ssh_location, None);
}

#[test]
fn location_detach_and_relocate_use_local_and_remote_guards() {
    let fx = setup("ssh-ws-location-detach");
    let profile = enroll_pinned_installed(&fx, "host-a");
    let other = enroll_pinned_installed(&fx, "host-b");
    let current = SshLocation {
        profile_id: profile.clone(),
        directory: "/srv/checkout".to_string(),
    };
    // Enroll directly on the board so the guarded API paths can be tested.
    fx.controller
        .board
        .attach_ssh_location(&fx.project, &current)
        .unwrap();
    // While enrolled, the local row directory is NULL: a remote directory
    // in `expected_directory` (the inverted reading) is a stale read.
    let mut detached = json!({
        "project": fx.project,
        "profile_id": Value::Null,
        "directory": Value::Null,
        "approved": true,
        "expected_directory": "/srv/checkout",
        "expected_ssh_location": {"profile_id": profile, "directory": "/srv/checkout"},
    });
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &detached.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    // The correct guards detach: no local directory is invented.
    detached["expected_directory"] = Value::Null;
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &detached.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 200, "{body}");
    let project: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(project["ssh_location"], Value::Null);
    assert_eq!(project["directory"], Value::Null);
    // Detaching an unenrolled project is a conflict.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &detached.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
    // Relocating to an unreachable target fails closed and keeps the board.
    fx.controller
        .board
        .attach_ssh_location(&fx.project, &current)
        .unwrap();
    let mut relocated = json!({
        "project": fx.project,
        "profile_id": other,
        "directory": "/srv/b",
        "approved": true,
        "expected_directory": Value::Null,
        "expected_ssh_location": {"profile_id": profile, "directory": "/srv/checkout"},
    });
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &relocated.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 502, "{body}");
    let project = fx.controller.board.project(&fx.project).unwrap();
    assert_eq!(project.ssh_location, Some(current.clone()));
    // A stale remote expectation is refused before any transport.
    relocated["expected_ssh_location"] =
        json!({"profile_id": "sshprof-old", "directory": "/srv/old"});
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &relocated.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 409, "{body}");
}

#[test]
fn concurrent_session_use_is_serialized() {
    let fx = setup("ssh-ws-concurrent");
    let profile = enroll_pinned_installed(&fx, "host-a");
    // Eight concurrent browses share one project lane: every reply is a
    // busy conflict or a refused connect, never a second concurrent
    // session and never a crash.
    let mut handles = Vec::new();
    for _ in 0..8 {
        let api = fx.api.clone();
        let project = fx.project.clone();
        let profile = profile.clone();
        let admin = fx.admin.clone();
        handles.push(std::thread::spawn(move || {
            let body = json!({"project": project, "profile_id": profile, "directory": "/srv"});
            api.handle_with_auth("POST", "/api/ssh/browse", &body.to_string(), Some(&admin))
        }));
    }
    let mut saw_refused_connect = false;
    for handle in handles {
        let (status, body) = handle.join().unwrap();
        assert!(matches!(status, 409 | 502), "unexpected {status}: {body}");
        saw_refused_connect |= status == 502;
    }
    assert!(
        saw_refused_connect,
        "at least one request must reach the connect"
    );
}

#[test]
fn location_refuses_mixed_shapes() {
    let fx = setup("ssh-ws-location-shapes");
    let profile = enroll_profile(&fx, "host-a");
    // A profile without a directory (and the mirror) is not a transition.
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &location_body(&fx.project, json!(profile), Value::Null).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/location",
        &location_body(&fx.project, Value::Null, json!("/srv/checkout")).to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{body}");
}
