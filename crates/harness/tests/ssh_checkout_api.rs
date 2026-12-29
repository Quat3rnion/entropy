//! POST /api/ssh/checkout (t_90b481d7): the explicit, signed-in admin
//! remote clone/init. The tests stay on the in-process handler with a dead
//! fixture endpoint: every refusal below happens before any transport, and
//! no project location is ever attached by this route.

use harness::{auth::Role, controller::Controller, server::Api, ssh_projects::ProfileStore};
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
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("admin", Role::Admin, "fixture-pass")
        .unwrap();
    let admin = controller
        .auth
        .authenticate("admin", "fixture-pass")
        .unwrap()
        .unwrap()
        .token;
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

const FIXTURE_PUBLIC_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";

fn enroll_profile(fx: &Fixture, alias: &str) -> String {
    let dir = fx.controller.dir.join("ssh-keys");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("key-{alias}"));
    std::fs::write(&path, b"dummy private key material\n").unwrap();
    std::fs::write(
        dir.join(format!("key-{alias}.pub")),
        format!("{FIXTURE_PUBLIC_KEY}\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for target in [path, dir.join(format!("key-{alias}.pub"))] {
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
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

fn checkout_body(fx: &Fixture, profile_id: &str, override_: Value) -> Value {
    let mut body = json!({
        "project": fx.project,
        "profile_id": profile_id,
        "directory": "/srv/checkout",
        "action": "clone",
        "name": "repo",
        "url": "git@example.com:group/repo.git",
        "approved": true,
    });
    if let Value::Object(map) = override_ {
        for (key, value) in map {
            body[key] = value;
        }
    }
    body
}

fn post(fx: &Fixture, body: Value) -> (u16, String) {
    fx.api.handle_with_auth(
        "POST",
        "/api/ssh/checkout",
        &body.to_string(),
        Some(&fx.admin),
    )
}

#[test]
fn checkout_refuses_anonymous_callers() {
    let fx = setup("ssh-checkout-anon");
    let (status, body) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/checkout",
        &checkout_body(&fx, "sshprof-x", json!({})).to_string(),
        None,
    );
    assert_eq!(status, 401, "{body}");
}

#[test]
fn checkout_validates_the_body_before_any_transport() {
    let fx = setup("ssh-checkout-validate");
    let profile = enroll_profile(&fx, "host-a");
    // Unknown fields are refused: the wire shape is closed.
    let (status, body) = post(&fx, checkout_body(&fx, &profile, json!({"extra": 1})));
    assert_eq!(status, 400, "{body}");
    // Approval is explicit.
    let (status, body) = post(
        &fx,
        checkout_body(&fx, &profile, json!({"approved": false})),
    );
    assert_eq!(status, 400, "{body}");
    // The action must be clone or init.
    let (status, body) = post(&fx, checkout_body(&fx, &profile, json!({"action": "push"})));
    assert_eq!(status, 400, "{body}");
    // A clone needs a URL; an init refuses one.
    let (status, body) = post(&fx, checkout_body(&fx, &profile, json!({"url": null})));
    assert_eq!(status, 400, "{body}");
    let (status, body) = post(&fx, checkout_body(&fx, &profile, json!({"action": "init"})));
    assert_eq!(status, 400, "{body}");
    // An init without a URL passes body validation and reaches the trust
    // checks below.
    let (status, body) = post(
        &fx,
        checkout_body(&fx, &profile, json!({"action": "init", "url": null})),
    );
    assert_eq!(status, 409, "{body}");
    // The parent must be an absolute canonical remote path.
    for directory in ["relative/path", "/srv/../checkout", "/srv/"] {
        let (status, body) = post(
            &fx,
            checkout_body(&fx, &profile, json!({"directory": directory})),
        );
        assert_eq!(status, 400, "{directory}: {body}");
    }
    // Unknown projects and profiles are refused.
    let (status, body) = post(
        &fx,
        checkout_body(&fx, &profile, json!({"project": "prj-x"})),
    );
    assert_eq!(status, 404, "{body}");
    let (status, body) = post(&fx, checkout_body(&fx, "sshprof-missing", json!({})));
    assert_eq!(status, 404, "{body}");
    // An unpinned profile is refused before any transport.
    let (status, body) = post(&fx, checkout_body(&fx, &profile, json!({})));
    assert_eq!(status, 409, "{body}");
    // A pinned profile without a stashed installation is refused too.
    pin_profile(&fx, &profile);
    let (status, body) = post(&fx, checkout_body(&fx, &profile, json!({})));
    assert_eq!(status, 409, "{body}");
    // No location was attached by any refused call.
    assert!(fx
        .controller
        .board
        .project(&fx.project)
        .unwrap()
        .ssh_location
        .is_none());
}

#[test]
fn checkout_with_a_trusted_profile_reaches_the_helper_without_a_host() {
    let fx = setup("ssh-checkout-reach");
    let profile = enroll_profile(&fx, "host-b");
    pin_profile(&fx, &profile);
    stash_installation(&fx, &profile);
    // The fixture endpoint refuses the connection immediately: the call is
    // never replayed and the project stays location-free.
    let (status, body) = post(&fx, checkout_body(&fx, &profile, json!({})));
    assert_eq!(status, 502, "{body}");
    assert!(fx
        .controller
        .board
        .project(&fx.project)
        .unwrap()
        .ssh_location
        .is_none());
}
