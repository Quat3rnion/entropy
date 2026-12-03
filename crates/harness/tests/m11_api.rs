//! Project knowledge is reachable through the controller API.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn value(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn knowledge_notes_todos_plans_artifacts_and_review_api() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m11-api"), 1).unwrap());
    let api = Api::new(controller.clone());

    let note = json!({
        "id": "", "project_id": "demo", "title": "Decision", "body": "use CAS writes",
        "source": "human", "chat_ref": null, "revision": "", "created_at": "2026-11-29T00:00:00Z", "updated_at": "2026-11-29T00:00:00Z"
    });
    let (status, body) = api.handle("POST", "/api/knowledge/notes", &note.to_string());
    assert_eq!(status, 200, "{body}");
    let note_id = value(&body)["id"].as_str().unwrap().to_string();

    let (_, body) = api.handle("GET", "/api/knowledge/notes?project=demo", "");
    assert_eq!(value(&body).as_array().unwrap().len(), 1);
    assert_eq!(value(&body)[0]["id"], note_id);

    let todo = json!({
        "id": "", "project_id": "demo", "text": "write tests", "done": false,
        "plan_id": null, "dependencies": [], "created_at": "2026-11-29T00:00:00Z", "updated_at": "2026-11-29T00:00:00Z"
    });
    let (status, body) = api.handle("POST", "/api/knowledge/todos", &todo.to_string());
    assert_eq!(status, 200, "{body}");

    let (status, body) = api.handle(
        "POST",
        "/api/knowledge/plans",
        &json!({"project_id":"demo","title":"Release","markdown":"## Steps\n\n- [ ] verify\n"})
            .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let plan_id = value(&body)["id"].as_str().unwrap().to_string();
    let revision = value(&body)["revision"].as_str().unwrap().to_string();

    let (status, proposed) = api.handle(
        "POST",
        &format!("/api/knowledge/plans/{plan_id}/review"),
        &json!({"status":"proposed","revision":revision}).to_string(),
    );
    assert_eq!(status, 200, "{proposed}");

    let (status, body) = api.handle(
        "POST",
        &format!("/api/knowledge/plans/{plan_id}/review"),
        &json!({"status":"approved","reviewer":"operator","revision":revision,"rationale":"scope is clear"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(value(&body)["status"], "approved");

    let (_, body) = api.handle(
        "GET",
        &format!("/api/knowledge/artifacts?project=demo&kind=plan&owner={plan_id}"),
        "",
    );
    assert!(!value(&body).as_array().unwrap().is_empty());

    let (status, body) = api.handle(
        "POST",
        "/api/knowledge/pin",
        &json!({"session_id":"ses-1","kind":"plan","id":plan_id}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (_, body) = api.handle("GET", "/api/knowledge/pinned?session=ses-1", "");
    assert_eq!(value(&body).as_array().unwrap().len(), 1);

    let (_, body) = api.handle("GET", "/api/knowledge/search?project=demo&q=CAS", "");
    assert!(!value(&body)["notes"].as_array().unwrap().is_empty());
}
