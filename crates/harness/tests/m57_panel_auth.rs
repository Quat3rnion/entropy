//! Optional panel authentication: an owner switches sign-in on from the
//! panel, the first owner is created from the panel while no user exists,
//! and roles limit what each signed-in user may do.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn api(label: &str) -> Api {
    std::env::remove_var("ENTROPY_REQUIRE_AUTH");
    Api::new(Arc::new(
        Controller::open_fixture(&Controller::scratch(label), 1).unwrap(),
    ))
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn login(api: &Api, name: &str, password: &str) -> String {
    let (status, body) = api.handle_with_auth(
        "POST",
        "/api/auth/login",
        &json!({"name": name, "password": password}).to_string(),
        None,
    );
    assert_eq!(status, 200, "{body}");
    parsed(&body)["token"].as_str().unwrap().to_string()
}

#[test]
fn state_reports_off_with_no_users_and_setup_creates_one_owner() {
    let api = api("m57-setup");
    let (status, body) = api.handle_with_auth("GET", "/api/auth/state", "", None);
    assert_eq!(status, 200, "{body}");
    let state = parsed(&body);
    assert_eq!(state["required"], false);
    assert_eq!(state["has_users"], false);
    assert!(state["principal"].is_null());

    let setup = json!({"name": "ada", "password": "correct horse"}).to_string();
    let (status, body) = api.handle_with_auth("POST", "/api/auth/setup", &setup, None);
    assert_eq!(status, 200, "{body}");
    let session = parsed(&body);
    assert_eq!(session["principal"]["role"], "owner");
    let token = session["token"].as_str().unwrap();

    // Setup closes once a user exists.
    let again = json!({"name": "eve", "password": "x"}).to_string();
    let (status, _) = api.handle_with_auth("POST", "/api/auth/setup", &again, None);
    assert_eq!(status, 409);

    let (_, body) = api.handle_with_auth("GET", "/api/auth/state", "", Some(token));
    let state = parsed(&body);
    assert_eq!(state["has_users"], true);
    assert_eq!(state["principal"]["name"], "ada");
}

#[test]
fn an_owner_switches_sign_in_on_and_it_persists() {
    let dir = Controller::scratch("m57-switch");
    std::env::remove_var("ENTROPY_REQUIRE_AUTH");
    let api = Api::new(Arc::new(Controller::open_fixture(&dir, 1).unwrap()));
    // Turning it on with no owner would lock everyone out.
    let on = json!({"required": true}).to_string();
    let (status, body) = api.handle_with_auth("PUT", "/api/auth/settings", &on, None);
    assert_eq!(status, 409, "{body}");

    let setup = json!({"name": "ada", "password": "pw"}).to_string();
    api.handle_with_auth("POST", "/api/auth/setup", &setup, None);
    let owner = login(&api, "ada", "pw");
    let (status, body) = api.handle_with_auth("PUT", "/api/auth/settings", &on, Some(&owner));
    assert_eq!(status, 200, "{body}");

    // Anonymous requests are refused now; the setting survives a restart.
    let (status, _) = api.handle_with_auth("GET", "/api/projects", "", None);
    assert_eq!(status, 401);
    drop(api);
    let api = Api::new(Arc::new(Controller::open_fixture(&dir, 1).unwrap()));
    let (status, _) = api.handle_with_auth("GET", "/api/projects", "", None);
    assert_eq!(status, 401);
    let (status, _) = api.handle_with_auth("GET", "/api/projects", "", Some(&owner));
    assert_eq!(status, 200);
    // Public routes stay public.
    let (status, _) = api.handle_with_auth("GET", "/api/auth/state", "", None);
    assert_eq!(status, 200);
    let (status, _) = api.handle_with_auth("GET", "/api/health", "", None);
    assert_eq!(status, 200);
}

#[test]
fn roles_limit_actions_when_sign_in_is_on() {
    let api = api("m57-roles");
    api.handle_with_auth(
        "POST",
        "/api/auth/setup",
        &json!({"name": "ada", "password": "pw"}).to_string(),
        None,
    );
    let owner = login(&api, "ada", "pw");
    for (name, role) in [("vic", "viewer"), ("opal", "operator"), ("adam", "admin")] {
        let (status, body) = api.handle_with_auth(
            "POST",
            "/api/auth/password",
            &json!({"name": name, "password": "pw", "role": role}).to_string(),
            Some(&owner),
        );
        assert_eq!(status, 200, "{body}");
    }
    api.handle_with_auth(
        "PUT",
        "/api/auth/settings",
        &json!({"required": true}).to_string(),
        Some(&owner),
    );
    let viewer = login(&api, "vic", "pw");
    let operator = login(&api, "opal", "pw");
    let admin = login(&api, "adam", "pw");

    let project = json!({"name": "demo"}).to_string();
    // Viewer: reads only.
    assert_eq!(
        api.handle_with_auth("GET", "/api/projects", "", Some(&viewer))
            .0,
        200
    );
    assert_eq!(
        api.handle_with_auth("POST", "/api/projects", &project, Some(&viewer))
            .0,
        403
    );
    // Operator: work, not configuration.
    let (status, body) = api.handle_with_auth("POST", "/api/projects", &project, Some(&operator));
    assert!((200..300).contains(&status), "{status} {body}");
    let project = parsed(&body);
    let settings = format!("/api/projects/{}/settings", project["id"].as_str().unwrap());
    assert_eq!(
        api.handle_with_auth("GET", &settings, "", Some(&viewer)).0,
        200
    );
    for method in ["PUT", "PATCH"] {
        let body = r#"{"sandbox":{"mode":"off"}}"#;
        assert_eq!(
            api.handle_with_auth(method, &settings, body, Some(&operator))
                .0,
            403
        );
        assert_eq!(
            api.handle_with_auth(method, &settings, body, Some(&admin))
                .0,
            200
        );
    }
    let provider = json!({"name": "p", "kind": "local", "model": "m", "endpoint": "http://127.0.0.1:9", "auth": {"type": "none"}}).to_string();
    assert_eq!(
        api.handle_with_auth("POST", "/api/providers", &provider, Some(&operator))
            .0,
        403
    );
    // Admin: configuration, not users or the switch.
    assert_ne!(
        api.handle_with_auth("POST", "/api/providers", &provider, Some(&admin))
            .0,
        403
    );
    let user = json!({"name": "z", "password": "pw", "role": "viewer"}).to_string();
    assert_eq!(
        api.handle_with_auth("POST", "/api/auth/password", &user, Some(&admin))
            .0,
        403
    );
    assert_eq!(
        api.handle_with_auth(
            "PUT",
            "/api/auth/settings",
            &json!({"required": false}).to_string(),
            Some(&admin)
        )
        .0,
        403
    );
    // Owner: users list.
    let (status, body) = api.handle_with_auth("GET", "/api/auth/users", "", Some(&owner));
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 4);
    assert_eq!(
        api.handle_with_auth("GET", "/api/auth/users", "", Some(&admin))
            .0,
        403
    );
}

#[test]
fn logout_revokes_the_session() {
    let api = api("m57-logout");
    api.handle_with_auth(
        "POST",
        "/api/auth/setup",
        &json!({"name": "ada", "password": "pw"}).to_string(),
        None,
    );
    let owner = login(&api, "ada", "pw");
    api.handle_with_auth(
        "PUT",
        "/api/auth/settings",
        &json!({"required": true}).to_string(),
        Some(&owner),
    );
    let (status, _) = api.handle_with_auth("POST", "/api/auth/logout", "", Some(&owner));
    assert_eq!(status, 200);
    assert_eq!(
        api.handle_with_auth("GET", "/api/projects", "", Some(&owner))
            .0,
        401
    );
}
