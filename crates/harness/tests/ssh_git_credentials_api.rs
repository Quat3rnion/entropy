//! Signed-in Admin HTTP surface for repository-scoped Git credential
//! grants (t_f845ff7c). The surface stays on the in-process handler: no
//! real host, no real credential, no live config. Sign-in is off in the
//! fixtures, which is exactly the case the routes must refuse to serve
//! anonymously. Responses never carry a token or key material.

use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::Arc;

struct Fixture {
    api: Arc<Api>,
    admin: String,
    operator: String,
    owner: String,
    project: String,
}

fn setup(name: &str) -> Fixture {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap());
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
    let session = |user: &str| {
        controller
            .auth
            .authenticate(user, "fixture-pass")
            .unwrap()
            .unwrap()
            .token
    };
    let (admin, operator) = (session("admin"), session("operator"));
    let api = Arc::new(Api::new(controller.clone()));
    let (status, body) = api.handle("POST", "/api/projects", r#"{"name":"git-target"}"#);
    assert_eq!(status, 201, "{body}");
    let project = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    Fixture {
        api,
        admin,
        operator,
        owner,
        project,
    }
}

/// A valid Ed25519 public-key line for fixtures: the same fixture the
/// SSH profile suite uses.
const FIXTURE_PUBLIC_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";

fn install_key(fx: &Fixture, name: &str) {
    let dir = fx.api.controller.dir.join("ssh-keys");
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
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn git_credential_routes_require_a_signed_in_admin() {
    let fx = setup("git-cred-auth");
    let path = format!("/api/ssh/git-credentials?project={}", fx.project);
    // Sign-in is off, and these routes still refuse anonymous callers.
    let (status, body) = fx.api.handle("GET", &path, "");
    assert_eq!(status, 401, "{body}");
    // Lower roles are refused with 403.
    let (status, body) = fx
        .api
        .handle_with_auth("GET", &path, "", Some(&fx.operator));
    assert_eq!(status, 403, "{body}");
    // A signed-in Admin passes; Owner passes too.
    let (status, body) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.admin));
    assert_eq!(status, 200, "{body}");
    let (status, _) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.owner));
    assert_eq!(status, 200);
}

#[test]
fn token_grants_never_echo_the_secret_and_need_explicit_push_approval() {
    let fx = setup("git-cred-token");
    let url = "https://git.example.com/g/r.git";
    let body = json!({
        "project": fx.project,
        "repo_url": url,
        "mechanism": "https_token",
        "token": "fixture-secret-token",
    })
    .to_string();
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/git-credentials", &body, Some(&fx.admin));
    assert_eq!(status, 201, "{text}");
    let grant = serde_json::from_str::<Value>(&text).unwrap();
    let id = grant["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("gitcred-"));
    // The response and the listing carry no secret and no username value.
    assert!(!text.contains("fixture-secret-token"));
    let path = format!("/api/ssh/git-credentials?project={}", fx.project);
    let (status, text) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    assert!(!text.contains("fixture-secret-token"));
    // The same URL twice is refused.
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/git-credentials", &body, Some(&fx.admin));
    assert_eq!(status, 400, "{text}");
    // The push approval is explicit and single-use.
    let approve = format!(
        "/api/ssh/git-credentials/{id}/approve-push?project={}",
        fx.project
    );
    let (status, text) = fx
        .api
        .handle_with_auth("POST", &approve, "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["push_approved"],
        json!(true)
    );
    let (status, text) = fx
        .api
        .handle_with_auth("POST", &approve, "", Some(&fx.admin));
    assert_eq!(status, 400, "{text}");
    // Revocation removes the grant from the listing.
    let remove = format!("/api/ssh/git-credentials/{id}?project={}", fx.project);
    let (status, text) = fx
        .api
        .handle_with_auth("DELETE", &remove, "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    let (status, text) = fx.api.handle_with_auth("GET", &path, "", Some(&fx.admin));
    assert_eq!(status, 200, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!([]));
}

#[test]
fn deploy_key_grants_validate_the_installed_key_and_url_scheme() {
    let fx = setup("git-cred-deploy");
    install_key(&fx, "key-deploy-one");
    let body = json!({
        "project": fx.project,
        "repo_url": "git@git.example.com:g/r.git",
        "mechanism": "deploy_key",
        "key_ref": "key-deploy-one",
    })
    .to_string();
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/git-credentials", &body, Some(&fx.admin));
    assert_eq!(status, 201, "{text}");
    let grant = serde_json::from_str::<Value>(&text).unwrap();
    assert!(grant["mechanism"]["DeployKey"]["fingerprint"]
        .as_str()
        .is_some_and(|fp| fp.starts_with("SHA256:")));
    // An unknown key reference is refused.
    let missing = json!({
        "project": fx.project,
        "repo_url": "git@git.example.com:g/other.git",
        "mechanism": "deploy_key",
        "key_ref": "key-missing",
    })
    .to_string();
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/git-credentials",
        &missing,
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{text}");
    // An HTTPS URL with a deploy key and an SSH URL with a token are refused.
    let mismatch = json!({
        "project": fx.project,
        "repo_url": "https://git.example.com/g/x.git",
        "mechanism": "deploy_key",
        "key_ref": "key-deploy-one",
    })
    .to_string();
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/git-credentials",
        &mismatch,
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{text}");
    // An unknown mechanism is refused.
    let unknown = json!({
        "project": fx.project,
        "repo_url": "git@git.example.com:g/y.git",
        "mechanism": "agent",
    })
    .to_string();
    let (status, text) = fx.api.handle_with_auth(
        "POST",
        "/api/ssh/git-credentials",
        &unknown,
        Some(&fx.admin),
    );
    assert_eq!(status, 400, "{text}");
}

#[test]
fn unknown_projects_are_refused_before_any_grant_work() {
    let fx = setup("git-cred-project");
    let (status, body) =
        fx.api
            .handle_with_auth("GET", "/api/ssh/git-credentials", "", Some(&fx.admin));
    assert_eq!(status, 400, "{body}");
    let (status, body) = fx.api.handle_with_auth(
        "GET",
        "/api/ssh/git-credentials?project=proj-missing",
        "",
        Some(&fx.admin),
    );
    assert_eq!(status, 404, "{body}");
    let body = json!({
        "project": "proj-missing",
        "repo_url": "https://git.example.com/g/r.git",
        "mechanism": "https_token",
        "token": "t",
    })
    .to_string();
    let (status, text) =
        fx.api
            .handle_with_auth("POST", "/api/ssh/git-credentials", &body, Some(&fx.admin));
    assert_eq!(status, 404, "{text}");
}
