//! Signed-in Admin SSH profile management endpoints (t_d3e5c97a). The
//! surface stays on the in-process handler: no real SSH, no timed retries.
//! Sign-in is off in every fixture, which is exactly the case the routes
//! must refuse to serve anonymously.

use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::Arc;

struct Fixture {
    api: Arc<Api>,
    controller: Arc<Controller>,
    admin: String,
    operator: String,
    viewer: String,
    owner: String,
    project: String,
}

fn setup(name: &str) -> Fixture {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap());
    // setup_owner is closed once any user exists, so it goes first.
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap()
        .token;
    controller
        .auth
        .set_password("admin", Role::Admin, "fixture-pass")
        .unwrap();
    controller
        .auth
        .set_password("operator", Role::Operator, "fixture-pass")
        .unwrap();
    controller
        .auth
        .set_password("viewer", Role::Viewer, "fixture-pass")
        .unwrap();
    let session = |user: &str| {
        controller
            .auth
            .authenticate(user, "fixture-pass")
            .unwrap()
            .unwrap()
            .token
    };
    let (admin, operator, viewer) = (session("admin"), session("operator"), session("viewer"));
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
        operator,
        viewer,
        owner,
        project,
    }
}

/// A valid Ed25519 public-key line for fixtures and its `SHA256:`
/// fingerprint. Agent identities are keyed by the fingerprint of the
/// presented public key; no private key is required on disk.
const FIXTURE_PUBLIC_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";
const FIXTURE_FINGERPRINT: &str = "SHA256:gNSIRW+2Iyiuvsdp/bgjy38bvWHw6wQm3tuoXrl3WjQ";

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

/// Agent-only selection: no installed key reference at all.
fn agent_only_profile(fx: &Fixture, alias: &str, project: &str) -> Value {
    let _ = fx;
    json!({
        "project_id": project,
        "name": "Test host",
        "alias": alias,
        "address": "target.example",
        "user": "deploy",
        "port": 22,
        "key_refs": [],
        "agent_keys": [{"key_ref": FIXTURE_FINGERPRINT, "public_key": FIXTURE_PUBLIC_KEY}],
        "jump": null,
    })
}

/// Key-reference-only selection: accepted without any agent identity.
fn key_refs_profile(fx: &Fixture, alias: &str, project: &str) -> Value {
    let _ = fx;
    json!({
        "project_id": project,
        "name": "Test host",
        "alias": alias,
        "address": "target.example",
        "user": "deploy",
        "port": 22,
        "key_refs": ["key-test-one"],
        "agent_keys": [],
        "jump": null,
    })
}

#[test]
fn ssh_routes_require_a_signed_in_admin_even_with_sign_in_off() {
    let fx = setup("ssh-api-auth");
    let path = format!("/api/ssh/profiles?project={}", fx.project);
    // Sign-in is off, and these routes still refuse anonymous callers.
    let (status, body) = fx.api.handle("GET", &path, "");
    assert_eq!(status, 401, "{body}");
    // Scoped, non-session credentials are refused the same way.
    let (status, body) = fx
        .api
        .handle_with_auth("GET", &path, "", Some("not-a-session-token"));
    assert_eq!(status, 401, "{body}");
    // The launch-scoped loopback proof stands in for interactive routes
    // only; these admin routes never accept it.
    let (status, body) = fx.api.handle_with_proof(
        "GET",
        &path,
        "",
        None,
        Some(fx.api.interactive_proof()),
        Some(harness::server::Transport {
            loopback: true,
            direct_authority: true,
        }),
    );
    assert_eq!(status, 401, "{body}");
    // Lower roles are refused with 403.
    for token in [&fx.viewer, &fx.operator] {
        let (status, body) = fx.api.handle_with_auth("GET", &path, "", Some(token));
        assert_eq!(status, 403, "{body}");
    }
    // A signed-in Admin passes; Owner passes too.
    let (status, body) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.admin));
    assert_eq!(status, 200, "{body}");
    let (status, _) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.owner));
    assert_eq!(status, 200);
    // The keys surface uses the same policy.
    let (status, _) = fx.api.handle("GET", "/api/ssh/keys", "");
    assert_eq!(status, 401);
    let (status, _) = fx
        .api
        .handle_with_auth("GET", "/api/ssh/keys", "", Some(&fx.operator));
    assert_eq!(status, 403);
    let (status, body) = fx
        .api
        .handle_with_auth("GET", "/api/ssh/keys", "", Some(&fx.admin));
    assert_eq!(status, 200, "{body}");
}

#[test]
fn ssh_profile_listing_requires_a_valid_project() {
    let fx = setup("ssh-api-project");
    let (status, body) = fx
        .api
        .handle_with_auth("GET", "/api/ssh/profiles", "", Some(&fx.admin));
    assert_eq!(status, 400, "{body}");
    let (status, body) = fx.api.handle_with_auth(
        "GET",
        "/api/ssh/profiles?project=proj-missing",
        "",
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    let path = format!("/api/ssh/profiles?project={}", fx.project);
    let (status, body) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.admin));
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!([]));
}

#[test]
fn ssh_profile_enroll_hides_key_material_and_guards_sign_in() {
    let fx = setup("ssh-api-enroll");
    install_key(&fx, "key-test-one");
    // With no profiles enrolled, sign-in may be switched off.
    let (status, body) = fx.api.handle_with_auth(
        "PUT",
        "/api/auth/settings",
        r#"{"required":false}"#,
        Some(&fx.owner),
    );
    assert_eq!(status, 200, "{body}");
    // An agent-only selection enrolls without any installed key reference.
    let body = agent_only_profile(&fx, "web-1", &fx.project).to_string();
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/profiles", &body, Some(&fx.admin));
    assert_eq!(status, 201, "{text}");
    let profile = serde_json::from_str::<Value>(&text).unwrap();
    assert!(profile["id"]
        .as_str()
        .is_some_and(|id| id.starts_with("sshprof-")));
    assert_eq!(profile["key_refs"], json!([]));
    assert_eq!(
        profile["agent_keys"],
        json!([{"key_ref": FIXTURE_FINGERPRINT, "public_key": FIXTURE_PUBLIC_KEY}])
    );
    assert!(!text.contains("dummy private key material"), "{text}");
    // Key references alone are accepted too, with no agent identities.
    let body = key_refs_profile(&fx, "web-2", &fx.project).to_string();
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/profiles", &body, Some(&fx.admin));
    assert_eq!(status, 201, "{text}");
    let profile = serde_json::from_str::<Value>(&text).unwrap();
    assert_eq!(profile["key_refs"], json!(["key-test-one"]));
    assert_eq!(profile["agent_keys"], json!([]));
    assert!(!text.contains("dummy private key material"), "{text}");
    // A body for an unknown project is refused before the store sees it.
    let body = agent_only_profile(&fx, "web-3", "proj-missing").to_string();
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/profiles", &body, Some(&fx.admin));
    assert_eq!(status, 404, "{text}");
    // Unknown fields are refused: the enrolment form is strict.
    let mut strict = agent_only_profile(&fx, "web-4", &fx.project);
    strict["extra"] = json!(true);
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/profiles",
        &strict.to_string(),
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{text}");
    // The listing shows the enrolled profiles for its project.
    let path = format!("/api/ssh/profiles?project={}", fx.project);
    let (status, text) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // While a profile is enrolled, sign-in stays required.
    let (status, text) = fx.api.handle_with_auth(
        "PUT",
        "/api/auth/settings",
        r#"{"required":false}"#,
        Some(&fx.owner),
    );
    assert_eq!(status, 409, "{text}");
    assert!(text.contains("SSH profiles"), "{text}");
    let (status, text) = fx
        .api
        .handle_with_auth("GET", "/api/auth/state", "", Some(&fx.owner));
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["required"],
        json!(true)
    );
}

#[test]
fn ssh_scan_and_confirm_validate_project_and_profile() {
    let fx = setup("ssh-api-scan");
    let body = agent_only_profile(&fx, "web-1", &fx.project).to_string();
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/profiles", &body, Some(&fx.admin));
    assert_eq!(status, 201, "{text}");
    let id = serde_json::from_str::<Value>(&text).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // An unknown project is refused before the store is touched.
    let scan = json!({"project": "proj-missing"}).to_string();
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        &format!("/api/ssh/profiles/{id}/scan"),
        &scan,
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{text}");
    let confirm = json!({"project": "proj-missing", "fingerprint": "SHA256:x"}).to_string();
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        &format!("/api/ssh/profiles/{id}/confirm"),
        &confirm,
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{text}");
    // An unknown profile in a valid project fails closed without SSH.
    let scan = json!({"project": fx.project}).to_string();
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/profiles/sshprof-missing/scan",
        &scan,
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{text}");
    // Confirm without a scanned candidate is refused before any keyscan.
    let confirm = json!({"project": fx.project, "fingerprint": "SHA256:wrong"}).to_string();
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        &format!("/api/ssh/profiles/{id}/confirm"),
        &confirm,
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{text}");
}

#[test]
fn ssh_agent_keys_listing_shows_trusted_agent_identities_only() {
    let fx = setup("ssh-api-agent-keys");
    // The same signed-in Admin policy guards this listing.
    let (status, _) = fx.api.handle("GET", "/api/ssh/agent-keys", "");
    assert_eq!(status, 401);
    let (status, _) = fx
        .api
        .handle_with_auth("GET", "/api/ssh/agent-keys", "", Some(&fx.operator));
    assert_eq!(status, 403);
    // Without a trusted SSH agent the listing is honestly empty, never
    // synthetic, and never key material.
    std::env::remove_var("SSH_AUTH_SOCK");
    let (status, text) = fx
        .api
        .handle_with_auth("GET", "/api/ssh/agent-keys", "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!([]));
    assert!(!text.contains("PRIVATE KEY"), "{text}");
}

#[test]
fn ssh_key_endpoints_list_names_only_and_generate_public_material() {
    let fx = setup("ssh-api-keys");
    install_key(&fx, "key-two");
    install_key(&fx, "key-one");
    install_key(&fx, "key-one.pub");
    install_key(&fx, ".staging-1");
    install_key(&fx, "bad name!");
    let (status, text) = fx
        .api
        .handle_with_auth("GET", "/api/ssh/keys", "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    let names = serde_json::from_str::<Value>(&text).unwrap();
    assert_eq!(
        names,
        json!(["key-one", "key-two"]),
        "sidecars, dotfiles and invalid names stay out of the listing"
    );
    if !std::path::Path::new("/usr/bin/ssh-keygen").exists() {
        return;
    }
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/keys/generate", "", Some(&fx.admin));
    assert_eq!(status, 201, "{text}");
    let generated = serde_json::from_str::<Value>(&text).unwrap();
    assert!(generated["key_ref"]
        .as_str()
        .is_some_and(|reference| reference.starts_with("key-")));
    assert!(generated["public_key"]
        .as_str()
        .is_some_and(|public| public.starts_with("ssh-ed25519 ")));
    assert!(generated["fingerprint"]
        .as_str()
        .is_some_and(|fingerprint| fingerprint.starts_with("SHA256:")));
    assert!(!text.contains("PRIVATE KEY"), "{text}");
    // The generated reference is listed by name and usable for enrolment.
    let (status, text) = fx
        .api
        .handle_with_auth("GET", "/api/ssh/keys", "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    let listed = serde_json::from_str::<Value>(&text).unwrap();
    assert!(listed
        .as_array()
        .is_some_and(|rows| rows.contains(&generated["key_ref"])));
}
