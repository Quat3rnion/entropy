use harness::agents::{AgentDefinition, AgentScope};
use harness::auth::Role;
use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

#[test]
fn project_settings_accept_only_a_live_named_specialist_and_preserve_stale_bindings() {
    let dir = Controller::scratch("auto-review-settings");
    let open = || Api::new(Arc::new(Controller::open_fixture(&dir, 1).unwrap()));
    let api = open();
    let c = &api.controller;
    let project = c.board.create_project("Review").unwrap().id;
    let other = c.board.create_project("Other").unwrap().id;
    c.auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let principal = |name, role| {
        c.auth.set_password(name, role, "fixture-pass").unwrap();
        c.auth
            .authenticate(name, "fixture-pass")
            .unwrap()
            .unwrap()
            .token
    };
    let operator = principal("operator", Role::Operator);
    let admin = principal("admin", Role::Admin);
    c.auth.set_required(true).unwrap();
    let call = |api: &Api, method: &str, path: &str, body: Value, token: &str| {
        let (status, body) = api.handle_with_auth(method, path, &body.to_string(), Some(token));
        (status, serde_json::from_str::<Value>(&body).unwrap())
    };
    let agent = "named-reviewer";
    let definition = AgentDefinition {
        name: agent.into(),
        soul_md: String::new(),
        system_prompt: "Review the candidate.".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: Vec::new(),
        scope: AgentScope::Global,
    };
    c.agents.upsert_global(&definition).unwrap();
    let rebound = AgentDefinition {
        name: "project-reviewer".into(),
        scope: AgentScope::Project(project.clone()),
        ..definition
    };
    c.agents.upsert(&rebound).unwrap();
    let profile = |project: &str, name: &str, agent: Option<&str>| {
        let (status, body) = call(
            &api,
            "POST",
            &format!("/api/projects/{project}/profiles"),
            json!({"name": name, "agent":agent}),
            &admin,
        );
        assert_eq!(status, 201, "{body}");
        body["id"].as_str().unwrap().to_owned()
    };
    let reviewer = profile(&project, "Reviewer", Some(agent));
    let implicit = profile(&project, "Implicit", None);
    let orchestrator = c.agents.global().unwrap().name;
    let fallback = profile(&project, "Fallback", Some(&orchestrator));
    let foreign = profile(&other, "Foreign", Some(agent));
    let settings = format!("/api/projects/{project}/settings");
    let other_settings = format!("/api/projects/{other}/settings");
    let (status, before) = call(&api, "GET", &settings, Value::Null, &operator);
    assert_eq!(status, 200, "{before}");
    assert_eq!(before.get("auto_review_profile"), Some(&Value::Null));

    let patch = |target: Value| json!({"auto_review_profile":target});
    assert_eq!(
        call(&api, "PATCH", &settings, patch(json!(reviewer)), &operator).0,
        403
    );
    for invalid in [
        json!("general"),
        json!(""),
        json!("unknown"),
        json!(foreign),
        json!(implicit),
        json!(fallback),
        json!(false),
        json!(1),
        json!([]),
        json!({}),
    ] {
        let payload = json!({"auto_review_profile":invalid, "plan_mode":true});
        let (status, body) = call(&api, "PATCH", &settings, payload, &admin);
        assert_eq!(status, 400, "{invalid}: {body}");
    }
    assert_eq!(
        call(&api, "GET", &settings, Value::Null, &operator).1,
        before
    );
    for method in ["PATCH", "PUT"] {
        assert_eq!(
            call(
                &api,
                method,
                &settings,
                json!({"auto_review_profile":reviewer, "auto_review_binding":"forged"}),
                &admin,
            )
            .0,
            400
        );
    }

    let (status, saved) = call(&api, "PUT", &settings, patch(json!(reviewer)), &admin);
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["auto_review_profile"], reviewer);
    assert!(saved.get("auto_review_binding").is_none());
    let approved = || {
        c.board
            .project_settings(&project)
            .unwrap()
            .auto_review_binding
            .unwrap()
    };
    let binding = approved();
    let (status, edited) = call(
        &api,
        "PUT",
        &format!("/api/projects/{project}/profiles/{reviewer}"),
        json!({"name": "Reviewer", "agent": rebound.name}),
        &operator,
    );
    assert_eq!(status, 200, "{edited}");
    assert_eq!(approved(), binding, "operator edits cannot reauthorize");
    let (status, saved_again) = call(&api, "PATCH", &settings, patch(json!(reviewer)), &admin);
    assert_eq!(status, 200, "{saved_again}");
    assert_eq!(saved_again, saved, "the fingerprint is not public");
    assert_ne!(
        approved(),
        binding,
        "explicit reselection renews the binding"
    );
    let renewed = approved();

    let (status, archived) = call(
        &api,
        "POST",
        &format!("/api/projects/{project}/profiles/{reviewer}/archive"),
        Value::Null,
        &admin,
    );
    assert_eq!(status, 200, "{archived}");
    assert_eq!(
        call(&api, "PATCH", &settings, patch(json!(reviewer)), &admin).0,
        400
    );
    let (status, kept) = call(&api, "PATCH", &settings, json!({"plan_mode":true}), &admin);
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["auto_review_profile"], reviewer);
    assert_eq!(kept["plan_mode"], true);
    assert_eq!(
        approved(),
        renewed,
        "unrelated settings do not renew the binding"
    );
    drop(api);
    let api = open();
    assert_eq!(
        call(&api, "GET", &settings, Value::Null, &operator),
        (200, kept)
    );
    assert_eq!(
        call(&api, "GET", &other_settings, Value::Null, &operator)
            .1
            .get("auto_review_profile"),
        Some(&Value::Null)
    );
    api.controller
        .agents
        .remove(agent, AgentScope::Global)
        .unwrap();
    assert_eq!(
        call(
            &api,
            "PATCH",
            &other_settings,
            patch(json!(foreign)),
            &admin
        )
        .0,
        400
    );

    let (status, cleared) = call(&api, "PATCH", &settings, patch(Value::Null), &admin);
    assert_eq!(status, 200, "{cleared}");
    assert_eq!(cleared.get("auto_review_profile"), Some(&Value::Null));
    assert_eq!(cleared["plan_mode"], true);
    assert_eq!(
        api.controller
            .board
            .project_settings(&project)
            .unwrap()
            .auto_review_binding,
        None
    );
}
