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
fn automatic_triage_defaults_on_and_preserves_admin_opt_out() {
    use harness::auth::Role;

    let dir = Controller::scratch("m57-auto-triage");
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let legacy = controller.board.create_project("Legacy").unwrap();
    let new = controller.board.create_project("New").unwrap();
    let legacy_settings = format!("/api/projects/{}/settings", legacy.id);
    let new_settings = format!("/api/projects/{}/settings", new.id);
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    for (name, role) in [("operator", Role::Operator), ("admin", Role::Admin)] {
        controller
            .auth
            .set_password(name, role, "fixture-pass")
            .unwrap();
    }
    controller.auth.set_required(true).unwrap();
    drop(controller);

    // Seed a persisted settings document from before auto_triage existed.
    let conn = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    assert_eq!(
        conn.execute(
            "UPDATE projects SET worker_settings = ?1 WHERE id = ?2",
            [r#"{"local_only":true}"#, legacy.id.as_str()],
        )
        .unwrap(),
        1
    );
    drop(conn);

    let open = || Api::new(Arc::new(Controller::open_fixture(&dir, 1).unwrap()));
    let api = open();
    let admin = login(&api, "admin", "fixture-pass");
    let operator = login(&api, "operator", "fixture-pass");
    let call = |api: &Api, method: &str, path: &str, body: &str, token: &str| {
        let (status, body) = api.handle_with_auth(method, path, body, Some(token));
        (status, parsed(&body))
    };
    let denied = call(
        &api,
        "PATCH",
        &legacy_settings,
        r#"{"auto_triage":false}"#,
        &operator,
    );
    assert_eq!(denied.0, 403, "{}", denied.1);
    for path in [&legacy_settings, &new_settings] {
        let (status, body) = call(&api, "GET", path, "", &operator);
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["auto_triage"], true, "{body}");
    }

    let (status, disabled) = call(
        &api,
        "PATCH",
        &legacy_settings,
        r#"{"auto_triage":false}"#,
        &admin,
    );
    assert_eq!(status, 200, "{disabled}");
    assert_eq!(disabled["auto_triage"], false);
    assert_eq!(disabled["local_only"], true);
    let (status, patched) = call(
        &api,
        "PATCH",
        &legacy_settings,
        r#"{"plan_mode":true}"#,
        &admin,
    );
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["auto_triage"], false);
    assert_eq!(patched["plan_mode"], true);
    for invalid in [Value::Null, json!("false"), json!(0), json!([]), json!({})] {
        let payload = json!({"auto_triage":invalid, "plan_mode":false}).to_string();
        let (status, body) = call(&api, "PATCH", &legacy_settings, &payload, &admin);
        assert_eq!(status, 400, "{payload}: {body}");
    }
    drop(api);
    let api = open();
    assert_eq!(
        call(&api, "GET", &legacy_settings, "", &operator),
        (200, patched)
    );
    assert_eq!(
        call(&api, "GET", &new_settings, "", &operator).1["auto_triage"],
        true
    );
    let (status, replaced) = call(
        &api,
        "PUT",
        &legacy_settings,
        r#"{"plan_mode":false}"#,
        &admin,
    );
    assert_eq!(status, 200, "{replaced}");
    assert_eq!(replaced["auto_triage"], false);
    assert_eq!(replaced["plan_mode"], false);
    assert_eq!(
        call(&open(), "GET", &legacy_settings, "", &operator),
        (200, replaced),
    );
    let (status, enabled) = call(
        &api,
        "PATCH",
        &legacy_settings,
        r#"{"auto_triage":true}"#,
        &admin,
    );
    assert_eq!(status, 200, "{enabled}");
    assert_eq!(enabled["auto_triage"], true);
    drop(api);
    assert_eq!(
        call(&open(), "GET", &legacy_settings, "", &operator),
        (200, enabled),
    );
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

    let setup = json!({"name": "ada", "password": "fixture-password"}).to_string();
    api.handle_with_auth("POST", "/api/auth/setup", &setup, None);
    let owner = login(&api, "ada", "fixture-password");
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
fn plan_review_uses_the_signed_in_principal() {
    let api = api("m57-plan-review-signed");
    let (status, body) = api.handle_with_auth(
        "POST",
        "/api/auth/setup",
        r#"{"name":"ada","password":"fixture-pass"}"#,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let token = login(&api, "ada", "fixture-pass");
    let (status, body) = api.handle_with_auth(
        "PUT",
        "/api/auth/settings",
        r#"{"required":true}"#,
        Some(&token),
    );
    assert_eq!(status, 200, "{body}");
    assert_plan_reviewer(&api, Some(&token), "approved", "ada");
}

#[test]
fn plan_review_uses_operator_when_sign_in_is_off() {
    let api = api("m57-plan-review-open");
    assert_plan_reviewer(&api, None, "changes_requested", "operator");
}

fn assert_plan_reviewer(api: &Api, token: Option<&str>, decision: &str, reviewer: &str) {
    let request = |method, path: &str, body: Value, expected| {
        let (status, body) = api.handle_with_auth(method, path, &body.to_string(), token);
        assert_eq!(status, expected, "{body}");
        parsed(&body)
    };
    let plan = request(
        "POST",
        "/api/knowledge/plans",
        json!({"project_id":"demo","title":"Demo plan","markdown":"Plan steps."}),
        201,
    );
    let plan_id = plan["id"].as_str().unwrap();
    let path = format!("/api/knowledge/plans/{plan_id}/review");
    request("POST", &path, json!({"status":"proposed"}), 200);
    let mut review = json!({
        "status": decision,
        "reviewer": "someone-else",
        "revision": plan["revision"],
        "rationale": "Scope reviewed."
    });
    let result = request("POST", &path, review.clone(), 200);
    assert_eq!(result["reviewer"], reviewer);

    // The browser can omit the reviewer; retrying does not create another receipt.
    review.as_object_mut().unwrap().remove("reviewer");
    assert_eq!(request("POST", &path, review, 200)["reviewer"], reviewer);
    let receipts = request(
        "GET",
        &format!("/api/knowledge/artifacts?project=demo&kind=plan&owner={plan_id}"),
        Value::Null,
        200,
    );
    assert_eq!(
        receipts
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["summary"].as_str())
            .filter(|summary| summary.contains("Reviewer:"))
            .collect::<Vec<_>>(),
        [format!(
            "{decision}\nReviewer: {reviewer}\nRationale: Scope reviewed."
        )]
    );
}

#[test]
fn roles_limit_actions_when_sign_in_is_on() {
    let api = api("m57-roles");
    api.handle_with_auth(
        "POST",
        "/api/auth/setup",
        &json!({"name": "ada", "password": "fixture-password"}).to_string(),
        None,
    );
    let owner = login(&api, "ada", "fixture-password");
    for (name, role) in [("vic", "viewer"), ("opal", "operator"), ("adam", "admin")] {
        let (status, body) = api.handle_with_auth(
            "POST",
            "/api/auth/password",
            &json!({"name": name, "password": "fixture-password", "role": role}).to_string(),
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
    let viewer = login(&api, "vic", "fixture-password");
    let operator = login(&api, "opal", "fixture-password");
    let admin = login(&api, "adam", "fixture-password");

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
    let user = json!({"name": "z", "password": "fixture-password", "role": "viewer"}).to_string();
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
fn only_an_owner_can_change_a_role_without_a_password() {
    use harness::auth::Role;

    let controller = Controller::open_fixture(&Controller::scratch("m57-role-update"), 1).unwrap();
    let owner = controller
        .auth
        .setup_owner("ada", "owner-password")
        .unwrap()
        .unwrap();
    let user = controller
        .auth
        .set_password("Bo / Ops", Role::Admin, "bo-password-1")
        .unwrap();
    let api = Api::new(Arc::new(controller));
    let name = "Bo%20%2F%20Ops";
    let path = format!("/api/auth/users/{name}/role");
    let change = |path: &str, payload: &str, token: Option<&str>| {
        api.handle_with_auth("PATCH", path, payload, token)
    };
    let bo1 = login(&api, &user.name, "bo-password-1");
    let bo2 = login(&api, &user.name, "bo-password-1");

    // The new operation requires a signed-in Owner even in local mode.
    assert_eq!(change(&path, r#"{"role":"owner"}"#, None).0, 401);
    assert_eq!(change(&path, r#"{"role":"owner"}"#, Some(&bo1)).0, 403);
    assert_eq!(
        change(
            "/api/auth/users/ada/role",
            r#"{"role":"admin"}"#,
            Some(&owner.token)
        )
        .0,
        409
    );
    assert_eq!(
        api.handle_with_auth(
            "POST",
            "/api/auth/password",
            r#"{"name":"ada","role":"viewer","password":"new-password"}"#,
            Some(&owner.token)
        )
        .0,
        409
    );
    assert_eq!(
        change(&path, r#"{"role":"invalid"}"#, Some(&owner.token)).0,
        400
    );
    assert_eq!(
        change(
            &path,
            r#"{"role":"owner","password":"ignored"}"#,
            Some(&owner.token)
        )
        .0,
        400
    );
    assert_eq!(
        change(
            "/api/auth/users/missing/role",
            r#"{"role":"owner"}"#,
            Some(&owner.token)
        )
        .0,
        404
    );

    assert_eq!(
        api.handle_with_auth(
            "PUT",
            "/api/auth/settings",
            r#"{"required":true}"#,
            Some(&owner.token)
        )
        .0,
        200
    );
    let (status, body) = change(&path, r#"{"role":"owner"}"#, Some(&owner.token));
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        parsed(&body),
        json!({"id":user.id,"name":user.name,"role":"owner"})
    );
    assert_eq!(
        change(&path, r#"{"role":"owner"}"#, Some(&owner.token)).0,
        200
    );
    assert_eq!(
        api.handle_with_auth("GET", "/api/auth/users", "", Some(&bo1))
            .0,
        200
    );
    assert_eq!(
        api.handle_with_auth("GET", "/api/auth/users", "", Some(&bo2))
            .0,
        200
    );
    let bo3 = login(&api, &user.name, "bo-password-1");

    assert_eq!(
        change(&path, r#"{"role":"viewer"}"#, Some(&owner.token)).0,
        200
    );
    for token in [bo1, bo2, bo3] {
        assert_eq!(
            api.handle_with_auth("GET", "/api/projects", "", Some(&token))
                .0,
            401
        );
    }
    let bo = login(&api, &user.name, "bo-password-1");
    assert_eq!(
        api.handle_with_auth("GET", "/api/auth/users", "", Some(&bo))
            .0,
        403
    );
    assert_eq!(
        api.handle_with_auth("GET", "/api/auth/users", "", Some(&owner.token))
            .0,
        200
    );
}

/// The Access panel warns before these effects (plan item 1.08). Keep the
/// warnings true: removing yourself, demoting yourself or replacing your own
/// password ends your session; the last owner can be neither removed nor demoted.
#[test]
fn self_changes_end_the_caller_session_and_last_owner_is_kept() {
    use harness::auth::Role;

    let controller = Controller::open_fixture(&Controller::scratch("m57-self-change"), 1).unwrap();
    controller
        .auth
        .setup_owner("ada", "ada-password")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("bea", Role::Owner, "bea-password")
        .unwrap();
    // With sign-in off an Owner route is open to everyone, so a revoked token would still pass.
    controller.auth.set_required(true).unwrap();
    let api = Api::new(Arc::new(controller));
    let users = |token: &str| {
        api.handle_with_auth("GET", "/api/auth/users", "", Some(token))
            .0
    };

    // A new password for yourself ends your session, also with the same role.
    let ada = login(&api, "ada", "ada-password");
    let body = json!({"name": "ada", "role": "owner", "password": "ada-next-password"}).to_string();
    assert_eq!(
        api.handle_with_auth("POST", "/api/auth/password", &body, Some(&ada))
            .0,
        200
    );
    assert_eq!(users(&ada), 401);

    // Demoting yourself ends your session; promoting does not.
    let ada = login(&api, "ada", "ada-next-password");
    let (status, body) = api.handle_with_auth(
        "PATCH",
        "/api/auth/users/ada/role",
        r#"{"role":"admin"}"#,
        Some(&ada),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(users(&ada), 401);

    // Removing yourself while another owner exists succeeds and ends your session.
    let bea = login(&api, "bea", "bea-password");
    let (status, body) = api.handle_with_auth("DELETE", "/api/auth/users/bea", "", Some(&bea));
    assert_eq!(status, 409, "bea is the last owner: {body}");
    assert_eq!(users(&bea), 200);
    let (status, _) = api.handle_with_auth(
        "PATCH",
        "/api/auth/users/ada/role",
        r#"{"role":"owner"}"#,
        Some(&bea),
    );
    assert_eq!(status, 200);
    let (status, body) = api.handle_with_auth("DELETE", "/api/auth/users/bea", "", Some(&bea));
    assert_eq!(status, 200, "{body}");
    assert_eq!(users(&bea), 401);
}

/// Plan item 1.08: a stale password form must not revert a concurrent role change, recreate a
/// deleted user or overwrite a user created after the list was read. The precondition travels
/// with the request; a legacy call without it keeps the old upsert. Names match exactly:
/// ' bo ' is a different user from 'bo', and a trimmed variant never reaches it.
#[test]
fn a_stale_password_form_cannot_revert_a_concurrent_role_change() {
    use harness::auth::Role;

    let controller =
        Controller::open_fixture(&Controller::scratch("m57-stale-password"), 1).unwrap();
    controller
        .auth
        .setup_owner("ada", "ada-password")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("bo", Role::Viewer, "bo-password-1")
        .unwrap();
    controller
        .auth
        .set_password(" bo ", Role::Viewer, "bo-space-password")
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let api = Api::new(Arc::new(controller));
    let owner = login(&api, "ada", "ada-password");
    let credential_works = |name: &str, password: &str| {
        api.handle_with_auth(
            "POST",
            "/api/auth/login",
            &json!({"name": name, "password": password}).to_string(),
            None,
        )
        .0 == 200
    };
    let listed = |api: &Api| {
        let (status, body) = api.handle_with_auth("GET", "/api/auth/users", "", Some(&owner));
        assert_eq!(status, 200, "{body}");
        parsed(&body)
            .as_array()
            .unwrap()
            .iter()
            .map(|u| {
                (
                    u["name"].as_str().unwrap().to_string(),
                    u["role"].as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>()
    };
    let set = |name: &str, role: &str, password: &str, precondition: Option<&str>| {
        let mut payload = json!({"name": name, "role": role, "password": password});
        if let Some(p) = precondition {
            payload["precondition"] = json!(p);
        }
        api.handle_with_auth(
            "POST",
            "/api/auth/password",
            &payload.to_string(),
            Some(&owner),
        )
    };

    // A concurrent role change wins: the stale form (cached viewer) is refused, and neither the
    // role nor the password moves.
    let (status, body) = api.handle_with_auth(
        "PATCH",
        "/api/auth/users/bo/role",
        r#"{"role":"admin"}"#,
        Some(&owner),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = set("bo", "viewer", "stale-password", Some("role-unchanged"));
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        listed(&api),
        vec![
            (" bo ".to_string(), "viewer".to_string()),
            ("ada".to_string(), "owner".to_string()),
            ("bo".to_string(), "admin".to_string()),
        ]
    );
    assert!(
        !credential_works("bo", "stale-password"),
        "the stale password landed"
    );
    assert!(
        credential_works("bo", "bo-password-1"),
        "the old password stopped working"
    );

    // A deleted user is not recreated by a stale form.
    let (status, body) = api.handle_with_auth("DELETE", "/api/auth/users/bo", "", Some(&owner));
    assert_eq!(status, 200, "{body}");
    let (status, body) = set("bo", "admin", "reborn-password", Some("role-unchanged"));
    assert_eq!(status, 409, "{body}");
    assert!(
        !listed(&api).iter().any(|(name, _)| name == "bo"),
        "the deleted user was recreated"
    );

    // Names match exactly: the guarded write reaches the name it was given and never creates a
    // trimmed lookalike.
    let (status, body) = set(" bo ", "viewer", "bo-space-next-1", Some("role-unchanged"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["name"], " bo ");
    let (status, body) = set("bo", "viewer", "lookalike-password", Some("role-unchanged"));
    assert_eq!(status, 409, "{body}");
    assert!(
        !listed(&api).iter().any(|(name, _)| name == "bo"),
        "a trimmed name created a user"
    );
    assert!(listed(&api).iter().any(|(name, _)| name == " bo "));

    // The new-user form cannot overwrite an existing user.
    let (status, body) = set("newguy", "viewer", "first-password", Some("absent"));
    assert_eq!(status, 200, "{body}");
    let (status, body) = set("newguy", "admin", "overwrite-password", Some("absent"));
    assert_eq!(status, 409, "{body}");
    assert!(
        credential_works("newguy", "first-password"),
        "the overwrite landed"
    );
    assert!(
        !credential_works("newguy", "overwrite-password"),
        "the refused password landed"
    );

    // A legacy call without a precondition keeps the old upsert: it can still write the role.
    let (status, body) = set("legacy", "viewer", "legacy-password", None);
    assert_eq!(status, 200, "{body}");
    let (status, body) = set("legacy", "admin", "legacy-password-2", None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["role"], "admin");

    // An unknown precondition is refused, not silently ignored.
    let (status, body) = set("legacy", "admin", "sideways-password", Some("sideways"));
    assert_eq!(status, 400, "{body}");
}

#[test]
fn logout_revokes_the_session() {
    let api = api("m57-logout");
    api.handle_with_auth(
        "POST",
        "/api/auth/setup",
        &json!({"name": "ada", "password": "fixture-password"}).to_string(),
        None,
    );
    let owner = login(&api, "ada", "fixture-password");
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

#[test]
fn a_malformed_settings_body_does_not_change_sign_in() {
    let api = api("m57-settings-body");
    let (status, body) = api.handle_with_auth(
        "POST",
        "/api/auth/setup",
        &json!({"name": "ada", "password": "example password"}).to_string(),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let owner = parsed(&body)["token"].as_str().unwrap().to_string();
    let put = |body: &str| {
        api.handle_with_auth("PUT", "/api/auth/settings", body, Some(&owner))
            .0
    };
    assert_eq!(put(r#"{"required":true}"#), 200);
    for body in [
        r#"{"required":"true"}"#,
        r#"{"require":true}"#,
        r#"{"required":false,"extra":1}"#,
        "{}",
        "",
        "nope",
    ] {
        assert_eq!(put(body), 400, "{body}");
    }
    let (_, state) = api.handle_with_auth("GET", "/api/auth/state", "", None);
    assert_eq!(parsed(&state)["required"], true);
}
