//! Agent definitions and memory entries refuse a write from an old copy when
//! the client names the copy that it read.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn api(name: &str) -> (Api, String) {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap());
    let token = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap()
        .token;
    (Api::new(controller), token)
}

fn call(api: &Api, token: &str, method: &str, path: &str, body: &Value) -> (u16, Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let (status, body) = api.handle_with_auth(method, path, &body, Some(token));
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

#[test]
fn an_agent_patch_with_an_old_revision_changes_nothing() {
    let (api, token) = api("write-precondition-agent");
    let project = api.controller.board.create_project("demo").unwrap();
    for (create, list, patch, scope) in [
        (
            "/api/agents/definitions/global/create".to_string(),
            "/api/agents/definitions/global".to_string(),
            "/api/agents/definitions".to_string(),
            json!("global"),
        ),
        (
            format!("/api/projects/{}/agents/create", project.id),
            format!("/api/projects/{}/agents", project.id),
            format!("/api/projects/{}/agents", project.id),
            json!({"project": project.id}),
        ),
    ] {
        let name = if scope == "global" { "shared" } else { "local" };
        let mut agent = json!({"name":name,"soul_md":"","system_prompt":"one","model":"",
            "tool_allow":[],"scope":scope});
        assert_eq!(call(&api, &token, "POST", &create, &agent).0, 201);
        let row = |prompt: &str| {
            let (status, rows) = call(&api, &token, "GET", &list, &Value::Null);
            assert_eq!(status, 200, "{rows}");
            let row = rows
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == name)
                .unwrap()
                .clone();
            assert_eq!(row["system_prompt"], prompt, "{row}");
            row
        };
        let first = row("one")["revision"].clone();
        assert!(first.is_string(), "rows must carry a revision");

        agent["system_prompt"] = json!("two");
        agent["before_revision"] = first.clone();
        let (status, saved) = call(&api, &token, "PATCH", &patch, &agent);
        assert_eq!(status, 200, "{saved}");
        assert_ne!(row("two")["revision"], first);

        agent["system_prompt"] = json!("stale");
        let (status, body) = call(&api, &token, "PATCH", &patch, &agent);
        assert_eq!(status, 409, "{body}");
        row("two");

        agent["before_revision"] = json!(7);
        assert_eq!(call(&api, &token, "PATCH", &patch, &agent).0, 400);
        row("two");

        // A client that sends no revision writes as before.
        agent.as_object_mut().unwrap().remove("before_revision");
        agent["system_prompt"] = json!("three");
        assert_eq!(call(&api, &token, "PATCH", &patch, &agent).0, 200);
        row("three");
    }
}

#[test]
fn a_memory_put_from_an_old_copy_changes_nothing() {
    let (api, token) = api("write-precondition-memory");
    let now = "2026-01-01T00:00:00Z";
    let new = json!({"id":"","title":"note","body":"first","kind":"fact","scope":{"type":"global"},
        "tags":[],"source":"test","evidence":[],"salience":0.5,"confidence":0.5,"status":"active",
        "superseded_by":null,"pinned":false,"access_count":0,"created_at":now,"updated_at":now,
        "last_accessed":null});
    let (status, mut old) = call(&api, &token, "POST", "/api/memory/entries", &new);
    assert_eq!(status, 201, "{old}");
    let path = format!("/api/memory/entries/{}", old["id"].as_str().unwrap());
    let get = || call(&api, &token, "GET", &path, &Value::Null);

    old["expected_updated_at"] = old["updated_at"].clone();
    old["body"] = json!("second");
    let (status, saved) = call(&api, &token, "PUT", &path, &old);
    assert_eq!(status, 200, "{saved}");

    let retract = format!("{path}/retract");
    assert_eq!(call(&api, &token, "POST", &retract, &Value::Null).0, 200);
    old["expected_updated_at"] = saved["updated_at"].clone();
    let (status, body) = call(&api, &token, "PUT", &path, &old);
    assert_eq!(status, 409, "{body}");
    assert_eq!(get().1["status"], "retracted");

    old["expected_updated_at"] = json!("yesterday");
    assert_eq!(call(&api, &token, "PUT", &path, &old).0, 400);

    old["expected_updated_at"] = get().1["updated_at"].clone();
    assert_eq!(call(&api, &token, "DELETE", &path, &Value::Null).0, 200);
    let (status, body) = call(&api, &token, "PUT", &path, &old);
    assert_eq!(status, 404, "{body}");
    assert_eq!(get().0, 404);

    // A client that sends no expected time writes as before.
    old.as_object_mut().unwrap().remove("expected_updated_at");
    assert_eq!(call(&api, &token, "PUT", &path, &old).0, 200);
    assert_eq!(get().0, 200);
}
