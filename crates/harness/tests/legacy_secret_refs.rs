//! Write-only runtime replacement for legacy env-only inputs: the legacy
//! GitLab token reference and provider env/file references.
//!
//! A binding belongs to one exact consumer (a project's GitLab host surface,
//! or one provider id). While a binding is active it replaces the host
//! reference for that consumer; a removed binding leaves a tombstone so the
//! consumer stops instead of silently falling back to the host environment.
//! Presence status never carries the secret, and a wrong consumer never sees
//! the value.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server, StatusCode};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// A loopback GitLab API that records the PRIVATE-TOKEN of every request.
struct MockGitLab {
    base: String,
    tokens: Arc<Mutex<Vec<Option<String>>>>,
}

impl MockGitLab {
    fn start() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let tokens: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = tokens.clone();
        std::thread::spawn(move || {
            while let Ok(request) = server.recv() {
                let token = request
                    .headers()
                    .iter()
                    .find(|header| header.field.to_string().to_lowercase() == "private-token")
                    .map(|header| header.value.as_str().to_string());
                sink.lock().unwrap().push(token);
                let response = if request.url() == "/api/v4/user" {
                    Response::from_string(
                        json!({"username": "legacy-fixture", "name": "Legacy Fixture"}).to_string(),
                    )
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                } else {
                    Response::from_string("{}").with_status_code(StatusCode(404))
                };
                let _ = request.respond(response);
            }
        });
        Self { base, tokens }
    }

    fn tokens_seen(&self) -> Vec<Option<String>> {
        self.tokens.lock().unwrap().clone()
    }
}

const STORED: &str = "fixture-stored-gitlab-token";
const ROTATED: &str = "fixture-rotated-gitlab-token";
const HOST_TOKEN: &str = "fixture-host-env-token";
const PROVIDER_KEY: &str = "fixture-stored-provider-key";

struct Session {
    api: Api,
    controller: Arc<Controller>,
    admin: String,
    operator: String,
}

fn session(name: &str) -> Session {
    let dir = Controller::scratch(name);
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap();
    use harness::auth::Role;
    controller
        .auth
        .set_password("admin", Role::Admin, "fixture-pass")
        .unwrap();
    controller
        .auth
        .set_password("operator", Role::Operator, "fixture-pass")
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let api = Api::new(controller.clone());
    let login = |who: &str| {
        let (status, body) = api.handle(
            "POST",
            "/api/auth/login",
            &json!({"name": who, "password": "fixture-pass"}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
        parsed(&body)["token"].as_str().unwrap().to_owned()
    };
    let admin = login("admin");
    let operator = login("operator");
    Session {
        api,
        controller,
        admin,
        operator,
    }
}

/// Every call checks that no response echoes a secret value.
fn call(
    session: &Session,
    method: &str,
    path: &str,
    body: &str,
    token: Option<&str>,
) -> (u16, Value) {
    let (status, raw) = session.api.handle_with_auth(method, path, body, token);
    for secret in [STORED, ROTATED, HOST_TOKEN, PROVIDER_KEY] {
        assert!(!raw.contains(secret), "response leaked {secret}: {raw}");
    }
    (status, parsed(&raw))
}

fn project(session: &Session, name: &str) -> String {
    let (status, body) = session.api.handle_with_auth(
        "POST",
        "/api/projects",
        &json!({"name": name}).to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 201, "{body}");
    parsed(&body)["id"].as_str().unwrap().to_owned()
}

#[test]
fn legacy_gitlab_token_is_write_only_and_bound_to_its_project_and_host() {
    let mock = MockGitLab::start();
    let previous_api = std::env::var("ENTROPY_GITLAB_API").ok();
    let previous_web = std::env::var("ENTROPY_GITLAB_WEB").ok();
    std::env::set_var("ENTROPY_GITLAB_API", format!("{}/api/v4", mock.base));
    std::env::set_var("ENTROPY_GITLAB_WEB", &mock.base);
    // A host token that must not be used while a binding is active, and must
    // not silently resume after the binding is removed.
    std::env::set_var("GITLAB_TOKEN", HOST_TOKEN);

    let session = session("legacy-gitlab-token");
    let host = mock.base.clone();
    let path = project(&session, "Legacy GitLab");
    let other = project(&session, "Other project");
    let route = format!("/api/projects/{path}/forge/gitlab/legacy-token");
    let other_route = format!("/api/projects/{other}/forge/gitlab/legacy-token");

    // No binding exists yet: presence only, never the value.
    let (status, body) = call(&session, "GET", &route, "", Some(&session.admin));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(false));
    assert_eq!(body["state"], Value::Null);
    assert_eq!(body["stale"], json!(false));
    assert_eq!(
        body["identity"],
        json!(host),
        "the bound host must be reported"
    );

    // Only a signed-in Admin may manage the token.
    assert_eq!(
        call(
            &session,
            "PUT",
            &route,
            &json!({"value": STORED}).to_string(),
            None
        )
        .0,
        401
    );
    assert_eq!(
        call(
            &session,
            "PUT",
            &route,
            &json!({"value": STORED}).to_string(),
            Some(&session.operator)
        )
        .0,
        403
    );
    assert_eq!(
        call(&session, "GET", &route, "", Some(&session.operator)).0,
        403
    );

    // Set: the consumer uses the stored value, not the host environment.
    let (status, body) = call(
        &session,
        "PUT",
        &route,
        &json!({"value": STORED}).to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(true));
    assert_eq!(body["state"], json!("active"));
    assert_eq!(body["stale"], json!(false));

    let whoami = |session: &Session, path: &str| {
        session.api.handle_with_auth(
            "GET",
            &format!("/api/forge/whoami?project={path}"),
            "",
            Some(&session.admin),
        )
    };
    let before = mock.tokens_seen().len();
    let (status, body) = whoami(&session, &path);
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["username"], json!("legacy-fixture"));
    let seen = &mock.tokens_seen()[before..];
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|token| token.as_deref() == Some(STORED)),
        "the host environment token was used"
    );

    // A wrong consumer cannot read the binding.
    let (status, body) = call(&session, "GET", &other_route, "", Some(&session.admin));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(false));
    assert_eq!(body["state"], Value::Null);

    // Rotate: the consumer uses the replacement.
    let (status, body) = call(
        &session,
        "POST",
        &format!("{route}/rotate"),
        &json!({"value": ROTATED}).to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(true));
    let before = mock.tokens_seen().len();
    let (status, body) = whoami(&session, &path);
    assert_eq!(status, 200, "{body}");
    let seen = &mock.tokens_seen()[before..];
    assert!(
        seen.iter().all(|token| token.as_deref() == Some(ROTATED)),
        "rotation did not reach the consumer"
    );

    // Removing leaves a tombstone: the consumer stops; the host environment
    // does not silently resume.
    let (status, body) = call(&session, "DELETE", &route, "", Some(&session.admin));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(false));
    assert_eq!(body["state"], json!("removed"));
    let before = mock.tokens_seen().len();
    let (status, _) = whoami(&session, &path);
    assert_ne!(
        status, 200,
        "a removed binding must not fall back to the host environment"
    );
    assert_eq!(
        mock.tokens_seen().len(),
        before,
        "a removed binding must not contact the forge"
    );

    // A second removal is refused; a new binding replaces the tombstone.
    assert_eq!(
        call(&session, "DELETE", &route, "", Some(&session.admin)).0,
        400
    );
    let (status, body) = call(
        &session,
        "PUT",
        &route,
        &json!({"value": STORED}).to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(true));
    assert_eq!(body["state"], json!("active"));

    // An active binding is replaced only by rotation.
    assert_eq!(
        call(
            &session,
            "PUT",
            &route,
            &json!({"value": STORED}).to_string(),
            Some(&session.admin)
        )
        .0,
        400
    );

    // A host change retargets the consumer: the stored binding is reported
    // stale (delivery fails closed) instead of following the new host.
    std::env::set_var("ENTROPY_GITLAB_WEB", "https://gitlab.example");
    let (status, body) = call(&session, "GET", &route, "", Some(&session.admin));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(true));
    assert_eq!(body["state"], json!("active"));
    assert_eq!(
        body["stale"],
        json!(true),
        "a retargeted binding must be reported stale"
    );
    let (status, _) = whoami(&session, &path);
    assert_ne!(status, 200, "a retargeted binding must fail closed");
    std::env::set_var("ENTROPY_GITLAB_WEB", &mock.base);

    // Without a binding the existing host environment reference keeps working
    // for another project.
    let (status, body) = whoami(&session, &other);
    assert_eq!(status, 200, "{body}");
    let seen = &mock.tokens_seen()[mock.tokens_seen().len() - 1..];
    assert_eq!(
        seen[0].as_deref(),
        Some(HOST_TOKEN),
        "the untouched project must use the host reference"
    );

    match previous_api {
        Some(value) => std::env::set_var("ENTROPY_GITLAB_API", value),
        None => std::env::remove_var("ENTROPY_GITLAB_API"),
    }
    match previous_web {
        Some(value) => std::env::set_var("ENTROPY_GITLAB_WEB", value),
        None => std::env::remove_var("ENTROPY_GITLAB_WEB"),
    }
}

#[test]
fn provider_env_reference_can_be_replaced_by_a_stored_secret() {
    let session = session("provider-stored-secret");
    // A provider whose auth is an environment variable reference.
    let (status, body) = session.api.handle_with_auth(
        "POST",
        "/api/providers",
        &json!({"name": "Env referenced", "kind": "hosted", "model": "fixture-model",
                 "endpoint": "https://provider.example/v1",
                 "auth": {"type": "env", "var": "FIXTURE_PROVIDER_KEY"}})
        .to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_owned();
    let route = format!("/api/providers/{id}/secret");

    // No binding yet: the reference identity is reported, never a value.
    let (status, body) = call(&session, "GET", &route, "", Some(&session.admin));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(false));
    assert_eq!(body["identity"], json!("env:FIXTURE_PROVIDER_KEY"));

    // Only Admin may manage the stored secret.
    assert_eq!(
        call(
            &session,
            "PUT",
            &route,
            &json!({"value": PROVIDER_KEY}).to_string(),
            Some(&session.operator)
        )
        .0,
        403
    );

    // Set while the environment reference is empty: the exact consumer
    // resolves the stored value.
    std::env::remove_var("FIXTURE_PROVIDER_KEY");
    let (status, body) = call(
        &session,
        "PUT",
        &route,
        &json!({"value": PROVIDER_KEY}).to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(true));
    assert_eq!(body["state"], json!("active"));
    assert_eq!(
        session
            .controller
            .providers
            .resolve_secret(&id)
            .unwrap()
            .as_deref(),
        Some(PROVIDER_KEY),
        "the stored secret must be used while the binding is active"
    );
    assert_eq!(
        session.controller.providers.auth_status(&id).unwrap(),
        harness::provider_config::AuthStatus::Present
    );

    // Rotate: the consumer resolves the replacement.
    let (status, body) = call(
        &session,
        "POST",
        &format!("{route}/rotate"),
        &json!({"value": "fixture-rotated-provider-key"}).to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        session
            .controller
            .providers
            .resolve_secret(&id)
            .unwrap()
            .as_deref(),
        Some("fixture-rotated-provider-key")
    );

    // Remove: a tombstone stops resolution; the environment does not resume.
    std::env::set_var("FIXTURE_PROVIDER_KEY", "fixture-host-key");
    let (status, body) = call(&session, "DELETE", &route, "", Some(&session.admin));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(false));
    assert_eq!(body["state"], json!("removed"));
    assert_eq!(
        session
            .controller
            .providers
            .resolve_secret(&id)
            .unwrap_err()
            .to_string()
            .contains("removed"),
        true,
        "a tombstone must stop resolution"
    );
    assert!(matches!(
        session.controller.providers.auth_status(&id).unwrap(),
        harness::provider_config::AuthStatus::Missing { .. }
    ));
    // Rotation needs an active binding.
    assert_eq!(
        call(
            &session,
            "POST",
            &format!("{route}/rotate"),
            &json!({"value": "x"}).to_string(),
            Some(&session.admin)
        )
        .0,
        400
    );

    // A wrong provider cannot see the binding.
    let (status, body) = session.api.handle_with_auth(
        "POST",
        "/api/providers",
        &json!({"name": "Other provider", "kind": "hosted", "model": "fixture-model",
                 "endpoint": "https://other.example/v1", "auth": {"type": "none"}})
        .to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 201, "{body}");
    let other = parsed(&body)["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        &session,
        "GET",
        &format!("/api/providers/{other}/secret"),
        "",
        Some(&session.admin),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["present"], json!(false));

    // An inline provider keeps its existing stored credential untouched.
    let (status, body) = session.api.handle_with_auth(
        "POST",
        "/api/providers",
        &json!({"name": "Inline provider", "kind": "hosted", "model": "fixture-model",
                 "endpoint": "https://inline.example/v1", "auth": {"type": "inline", "value": "fixture-inline-key"}})
            .to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 201, "{body}");
    let inline = parsed(&body)["id"].as_str().unwrap().to_owned();
    assert_eq!(
        call(
            &session,
            "PUT",
            &format!("/api/providers/{inline}/secret"),
            &json!({"value": "x"}).to_string(),
            Some(&session.admin)
        )
        .0,
        400
    );
    assert_eq!(
        session
            .controller
            .providers
            .resolve_secret(&inline)
            .unwrap()
            .as_deref(),
        Some("fixture-inline-key")
    );

    // A file reference works the same way.
    let file = session.controller.dir.join("provider-credential-file");
    std::fs::write(&file, "fixture-file-key\n").unwrap();
    let (status, body) = session.api.handle_with_auth(
        "POST",
        "/api/providers",
        &json!({"name": "File referenced", "kind": "hosted", "model": "fixture-model",
                 "endpoint": "https://file.example/v1",
                 "auth": {"type": "file", "path": file.to_str().unwrap()}})
        .to_string(),
        Some(&session.admin),
    );
    assert_eq!(status, 201, "{body}");
    let file_id = parsed(&body)["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        &session,
        "GET",
        &format!("/api/providers/{file_id}/secret"),
        "",
        Some(&session.admin),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["identity"],
        json!(format!("file:{}", file.to_str().unwrap()))
    );
    assert_eq!(
        session
            .controller
            .providers
            .resolve_secret(&file_id)
            .unwrap()
            .as_deref(),
        Some("fixture-file-key"),
        "the existing file reference must keep working without a binding"
    );
}
