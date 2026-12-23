//! Settings-facing API gaps: extension config editing and owner-gated credentials.

use harness::auth::Role;
use harness::controller::Controller;
use harness::extension_catalog::ExtensionKind;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn extension_config_can_be_updated_from_settings() {
    let _guard = ENV_LOCK.lock().unwrap();
    std::env::remove_var("ENTROPY_REQUIRE_AUTH");
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m27-config"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (status, body) = api.handle(
        "POST",
        "/api/extensions",
        &json!({
            "kind": "skill", "name": "notes", "source": "settings",
            "scope": "user", "config": {"instructions": "original text"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/extensions/{id}/config"),
        &json!({"config": {"instructions": "updated text"}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["config"]["instructions"], "updated text");

    let records = controller
        .extensions
        .list(Some("user"), Some(ExtensionKind::Skill))
        .unwrap();
    assert_eq!(records[0].config["instructions"], "updated text");
    assert!(!records[0].trusted, "config edits must not grant trust");

    let (status, _) = api.handle(
        "PUT",
        &format!("/api/extensions/{id}/config"),
        &json!({"config": {"instructions": "   "}}).to_string(),
    );
    assert_eq!(status, 400);
}

#[test]
fn credential_changes_require_an_owner_session() {
    let _guard = ENV_LOCK.lock().unwrap();
    std::env::set_var("ENTROPY_REQUIRE_AUTH", "1");
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m27-auth"), 1).unwrap());
    controller
        .auth
        .set_password("owner", Role::Owner, "owner-secret")
        .unwrap();
    controller
        .auth
        .set_password("viewer", Role::Viewer, "viewer-secret")
        .unwrap();
    let owner = controller
        .auth
        .authenticate("owner", "owner-secret")
        .unwrap()
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "viewer-secret")
        .unwrap()
        .unwrap();
    let api = Api::new(controller);
    let body = json!({"name":"new-admin","role":"admin","password":"fixture-password"}).to_string();

    let (status, _) = api.handle_with_auth("POST", "/api/auth/password", &body, None);
    assert_eq!(status, 401);
    let (status, _) =
        api.handle_with_auth("POST", "/api/auth/password", &body, Some(&viewer.token));
    assert_eq!(
        status, 403,
        "a signed-in viewer is refused, not asked to sign in"
    );
    let (status, _) = api.handle_with_auth("POST", "/api/auth/password", &body, Some(&owner.token));
    assert_eq!(status, 200);
    std::env::remove_var("ENTROPY_REQUIRE_AUTH");
}
