//! Create-only registration and exact edits through the panel HTTP API.

use harness::auth::Role;
use harness::controller::Controller;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, ToolPermission};
use reqwest::Method;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const GLOBAL_CREATE: &str = "/api/agents/definitions/global/create";

fn payload(name: &str, scope: Value) -> Value {
    json!({
        "name": name, "soul_md": "Careful.", "system_prompt": "Review.",
        "model": "", "tool_allow": ["read"], "scope": scope
    })
}

#[test]
fn patch_updates_the_exact_named_definition_in_place() {
    const GLOBAL_EDIT: &str = "/api/agents/definitions";
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("agent-edit-api"), 1).unwrap());
    let project = controller.board.create_project("Agent editing").unwrap();
    let project_edit = format!("/api/projects/{}/agents", project.id);
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("operator", Role::Operator, "fixture-password")
        .unwrap();
    let operator = controller
        .auth
        .authenticate("operator", "fixture-password")
        .unwrap()
        .unwrap();
    assert!(!controller.auth.required().unwrap());
    let api = Api::new(controller);
    let request = |method, path, input: &Value, token: Option<&str>, expected| {
        let (status, body) = api.handle_with_auth(method, path, &input.to_string(), token);
        assert_eq!(status, expected, "{method} {path}: {body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };

    let mut global = payload("reviewer", json!("global"));
    request("POST", GLOBAL_CREATE, &global, Some(&owner.token), 201);
    global["system_prompt"] = json!("Check the changes.");
    global["tool_allow"] = json!(["search"]);
    request("PATCH", GLOBAL_EDIT, &global, None, 401);
    request("PATCH", GLOBAL_EDIT, &global, Some(&operator.token), 403);
    assert_eq!(
        request("PATCH", GLOBAL_EDIT, &global, Some(&owner.token), 200),
        global
    );
    let mut local = payload("reviewer", json!({"project": project.id}));
    request("PATCH", &project_edit, &global, Some(&operator.token), 400);
    request("PATCH", GLOBAL_EDIT, &local, Some(&owner.token), 400);
    request("PATCH", &project_edit, &local, None, 401);
    request("PATCH", &project_edit, &local, Some(&operator.token), 404);
    request("POST", &project_edit, &local, Some(&operator.token), 201);
    local["system_prompt"] = json!("Review this project.");
    local["tool_allow"] = json!(["read", "search"]);
    assert_eq!(
        request("PATCH", &project_edit, &local, Some(&operator.token), 200),
        local
    );
    let mut invalid = local.clone();
    invalid["planner_model"] = json!({"route": "missing"});
    assert!(
        request("PATCH", &project_edit, &invalid, Some(&operator.token), 400)["error"]
            .as_str()
            .unwrap()
            .contains("selected model route does not exist")
    );
    let renamed = payload("renamed", json!("global"));
    request("PATCH", GLOBAL_EDIT, &renamed, Some(&owner.token), 404);
    // List rows carry a revision in addition to the definition.
    let definitions = |path| {
        let mut rows = request("GET", path, &Value::Null, None, 200);
        for row in rows.as_array_mut().unwrap() {
            assert!(row.as_object_mut().unwrap().remove("revision").is_some());
        }
        rows
    };
    assert_eq!(
        definitions("/api/agents/definitions/global"),
        json!([global])
    );
    assert_eq!(definitions(&project_edit), json!([local]));
}

#[test]
fn operator_creates_named_agents_in_the_url_scope_without_granting_permissions() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("agent-create-api"), 1).unwrap());
    let project = controller.board.create_project("Agent creation").unwrap();
    let project_create = format!("/api/projects/{}/agents/create", project.id);
    controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let token = |name, role| {
        controller
            .auth
            .set_password(name, role, "fixture-password")
            .unwrap();
        controller
            .auth
            .authenticate(name, "fixture-password")
            .unwrap()
            .unwrap()
            .token
    };
    let viewer = token("viewer", Role::Viewer);
    let operator = token("operator", Role::Operator);
    assert!(!controller.auth.required().unwrap());
    let api = Arc::new(Api::new(controller.clone()));
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", socket.server_addr());
    std::thread::spawn(move || api.serve_bound(socket).unwrap());
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let request = |method, path: &str, token: &str, input: Option<&Value>| {
        let request = client.request(method, format!("{base}{path}"));
        let request = if token.is_empty() {
            request
        } else {
            request.bearer_auth(token)
        };
        let request = match input {
            Some(body) => request.json(body),
            None => request,
        };
        let response = request.send().unwrap();
        (response.status().as_u16(), response.text().unwrap())
    };

    let cases = [
        (
            GLOBAL_CREATE,
            payload("reviewer", json!({"project": project.id})),
            json!("global"),
        ),
        (
            project_create.as_str(),
            payload("writer", json!("global")),
            json!({"project": project.id}),
        ),
    ];
    for (path, input, scope) in cases {
        for (token, expected) in [("", 401), ("invalid", 401), (&viewer, 403)] {
            let (status, body) = request(Method::POST, path, token, Some(&input));
            assert_eq!(status, expected, "{body}");
        }
        let mut large = input.clone();
        large["system_prompt"] = json!("x".repeat(128 * 1024));
        let (status, body) = request(Method::POST, path, &operator, Some(&large));
        assert_eq!(status, 413, "{body}");
        let mut long_name = input.clone();
        long_name["name"] = json!("a".repeat(97));
        let (status, body) = request(Method::POST, path, &operator, Some(&long_name));
        assert_eq!(status, 400, "{body}");
        let (status, body) = request(Method::POST, path, &operator, Some(&input));
        assert_eq!(status, 201, "{body}");
        let saved: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(saved["name"], input["name"]);
        assert_eq!(saved["scope"], scope);
        assert!(!controller
            .permissions
            .saved(saved["name"].as_str().unwrap())
            .unwrap());

        let mut duplicate = input;
        duplicate["system_prompt"] = json!("Replacement.");
        let (status, body) = request(Method::POST, path, &operator, Some(&duplicate));
        assert_eq!(status, 400, "{body}");
    }
    let (status, body) = request(
        Method::GET,
        &format!("/api/projects/{}/agents", project.id),
        &viewer,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let listed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(listed[0]["name"], "reviewer");
    assert_eq!(listed[0]["system_prompt"], "Review.");
    assert_eq!(listed[1]["name"], "writer");
    assert_eq!(listed[1]["system_prompt"], "Review.");
    assert_eq!(listed.as_array().unwrap().len(), 2);
    controller.auth.set_required(true).unwrap();
    assert_eq!(
        request(
            Method::POST,
            "/api/agents/definitions/global",
            &operator,
            Some(&payload("legacy", json!("global"))),
        )
        .0,
        403
    );
    let mut edit = payload("writer", json!("global"));
    edit["system_prompt"] = json!("Edit the existing agent.");
    assert_eq!(
        request(
            Method::POST,
            &format!("/api/projects/{}/agents", project.id),
            &operator,
            Some(&edit),
        )
        .0,
        201
    );
}

#[test]
fn create_rejects_existing_identities_and_invalid_targets() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("agent-create-targets"), 1).unwrap(),
    );
    let project = controller.board.create_project("Agent creation").unwrap();
    let project_create = format!("/api/projects/{}/agents/create", project.id);
    let api = Api::new(controller.clone());
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let post = |path, input: &Value| {
        api.handle_with_auth("POST", path, &input.to_string(), Some(&owner.token))
    };

    let singleton = payload("coordinator", json!("global"));
    assert_eq!(
        api.handle("PUT", "/api/agents/global", &singleton.to_string())
            .0,
        200
    );
    let legacy = payload("legacy", json!("global"));
    assert_eq!(post("/api/agents", &legacy).0, 201);
    let inherited = payload("inherited", json!("global"));
    assert_eq!(post("/api/agents/definitions/global", &inherited).0, 201);
    controller
        .permissions
        .set("saved-policy", &PermissionSet::new(ToolPermission::Allow))
        .unwrap();
    controller
        .routes
        .upsert(&ModelRoute {
            key: "saved-route".into(),
            project_id: None,
            primary: ModelTarget {
                provider_id: "fixture".into(),
                model: "fixture".into(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();
    for path in [GLOBAL_CREATE, project_create.as_str()] {
        for name in [
            "orchestrator",
            "coordinator",
            "worker",
            "legacy",
            "inherited",
            "saved-policy",
            "saved-route",
            "slash/name",
            "trailing-space ",
            "control\nname",
            &"a".repeat(129),
        ] {
            let (status, body) = post(path, &payload(name, json!("global")));
            assert_eq!(status, 400, "{name}: {body}");
        }
    }

    let mut bad_phase = payload("invalid-phase", json!("global"));
    bad_phase["planner_model"] = json!({"route": "missing"});
    let (status, body) = post(&project_create, &bad_phase);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("selected model route does not exist"),
        "{body}"
    );
    let (status, body) = post(
        "/api/projects/missing/agents/create",
        &payload("invalid-project", json!({"project": project.id})),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(controller.agents.list().unwrap().len(), 2);
    assert_eq!(controller.agents.global().unwrap().name, "coordinator");
}
