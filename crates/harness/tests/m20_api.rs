//! New provider, permission, chat and agent-scope API surfaces.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn inline_credentials_presets_permissions_chat_and_agent_scopes() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m20-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let project = controller.board.create_project("chat").unwrap();

    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name":"inline", "kind":"hosted", "model":"model",
            "endpoint":"https://api.example.test",
            "auth":{"type":"inline","value":"sk-secret-1234"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let provider_id = parsed(&body)["id"].as_str().unwrap().to_string();
    let (_, body) = api.handle("GET", "/api/providers", "");
    assert!(
        !body.contains("sk-secret-1234"),
        "secret must not be returned"
    );
    assert_eq!(parsed(&body)[0]["auth"]["type"], "inline");
    let (status, _) = api.handle("GET", &format!("/api/providers/{provider_id}/auth"), "");
    assert_eq!(status, 200);

    let (status, body) = api.handle("GET", "/api/providers/presets", "");
    assert_eq!(status, 200);
    assert!(parsed(&body).as_array().unwrap().len() > 20);
    let (status, body) = api.handle("GET", "/api/providers/presets/oauth", "");
    assert_eq!(status, 200);
    assert!(!parsed(&body).as_array().unwrap().is_empty());

    let (status, body) = api.handle(
        "PUT",
        "/api/permissions/coder",
        &json!({"default":"deny","rules":[{"pattern":"read*","permission":"allow"}]}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle(
        "POST",
        "/api/permissions/coder/request",
        &json!({"tool":"shell","arguments_hash":"abc"}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    let (status, _) = api.handle(
        "POST",
        &format!("/api/permissions/approvals/{id}/approve"),
        "",
    );
    assert_eq!(status, 200);
    let (status, body) = api.handle("GET", "/api/permissions/pending?agent=coder", "");
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body).as_array().unwrap().is_empty());

    let (status, body) = api.handle(
        "POST",
        "/api/chat",
        &json!({"project_id":project.id,"input":"/goal ship it"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    println!("CHAT {body}");
    assert!(body.contains("ship it"));

    let definition = json!({
        "name":"reviewer","soul_md":"Careful.","system_prompt":"Review.",
        "model":"","tool_allow":[],"scope":"global"
    });
    let (status, body) = api.handle(
        "POST",
        "/api/agents/definitions/global",
        &definition.to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let (status, body) = api.handle("GET", &format!("/api/projects/{}/agents", project.id), "");
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body)
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["name"] == "reviewer"));
}
