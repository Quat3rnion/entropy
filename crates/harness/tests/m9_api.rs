//! New backend capabilities are reachable through the same controller API
//! used by the CLI and the web board.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn json_value(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn agent_usage_trace_session_and_broadcast_api() {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch("m9-api"), 1).unwrap());
    let api = Api::new(controller.clone());

    let definition = json!({
        "name":"reviewer",
        "soul_md":"Careful reviewer.",
        "system_prompt":"Review evidence.",
        "model":"",
        "tool_allow":["read","grep"],
        "scope":"global"
    });
    let (status, body) = api.handle("POST", "/api/agents", &definition.to_string());
    println!("AGENT CREATE {status} {body}");
    assert_eq!(status, 201);
    assert_eq!(json_value(&body)["name"], "reviewer");

    let (_, body) = api.handle("GET", "/api/agents", "");
    assert!(json_value(&body)["agents"].as_array().unwrap().len() >= 1);
    let (_, body) = api.handle("GET", "/api/agents/global", "");
    assert_eq!(json_value(&body)["name"], "orchestrator");

    let (status, body) = api.handle(
        "POST",
        "/api/sessions",
        r#"{"agent":"reviewer","project":"demo","goal":"review"}"#,
    );
    assert_eq!(status, 201);
    let session_id = json_value(&body)["id"].as_str().unwrap().to_string();

    let (status, body) = api.handle(
        "POST",
        &format!("/api/sessions/{session_id}/inject"),
        r#"{"kind":"steer","text":"check the contract"}"#,
    );
    assert_eq!(status, 201);
    assert_eq!(json_value(&body)["state"], "pending");
    let (_, body) = api.handle("GET", &format!("/api/sessions/{session_id}/transcript"), "");
    assert_eq!(
        json_value(&body).as_array().unwrap().len(),
        0,
        "injection is not transcript until delivered"
    );

    let (_, body) = api.handle("GET", "/api/traces", "");
    assert!(json_value(&body).as_array().unwrap().is_empty());
    let (_, body) = api.handle("GET", "/api/usage", "");
    assert_eq!(json_value(&body)["records"], 0);

    let (status, body) = api.handle(
        "POST",
        "/api/messages/broadcast",
        r#"{"sender":"operator","project":"demo","channel":"release","body":"freeze","recipients":["reviewer"]}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(json_value(&body)[0]["state"], "delivered");

    let (status, body) = api.handle("POST", &format!("/api/sessions/{session_id}/stop"), "");
    assert_eq!(status, 200);
    assert_eq!(json_value(&body)["status"], "stopped");
    assert_eq!(
        controller
            .sessions
            .get(&session_id)
            .unwrap()
            .unwrap()
            .status,
        harness::sessions::SessionStatus::Stopped
    );
}
