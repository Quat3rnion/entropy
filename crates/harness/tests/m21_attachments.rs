//! Chat file uploads are bounded and addressed by generated IDs.

use base64::Engine;
use harness::chat_attachments::AttachmentStore;
use harness::controller::Controller;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn attachments_are_stored_with_generated_ids_and_reject_unsafe_names() {
    let dir = scratch_root().join(format!("m21-attachments-{}", Uuid::new_v4()));
    let store = AttachmentStore::open(&dir).unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(b"hello file");
    let record = store
        .attach("ses-1", "notes.txt", "text/plain", &encoded)
        .unwrap();
    assert!(record.id.starts_with("att-"));
    assert_eq!(record.name, "notes.txt");
    assert_eq!(record.size, 10);
    assert!(std::path::Path::new(&record.path).exists());
    assert!(store
        .attach("ses-1", "../../evil.txt", "text/plain", &encoded)
        .is_err());
    assert!(store
        .attach("ses-1", "bad.txt", "text/plain", "not base64")
        .is_err());
    assert_eq!(store.list(Some("ses-1")).unwrap().len(), 1);
    store.remove(&record.id).unwrap();
    assert!(store.list(Some("ses-1")).unwrap().is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn attachment_endpoints_work() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m21-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let encoded = base64::engine::general_purpose::STANDARD.encode(b"report");
    let (status, body) = api.handle(
        "POST",
        "/api/chat/attachments",
        &json!({
            "session_id":"ses-1","name":"report.txt","mime":"text/plain","data":encoded
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    let (status, body) = api.handle("GET", "/api/chat/attachments?session=ses-1", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 1);
    let (status, _) = api.handle("DELETE", &format!("/api/chat/attachments/{id}"), "");
    assert_eq!(status, 200);
}
