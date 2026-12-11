//! The health response reports the controller version and keeps every old
//! key. The version key is new; the old keys must not change.

use harness::{controller::Controller, server::Api};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

#[test]
fn health_reports_version_and_keeps_its_old_keys() {
    let controller = Controller::open_fixture(&Controller::scratch("health-version"), 1).unwrap();
    let api = Arc::new(Api::new(Arc::new(controller)));
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/health", socket.server_addr());
    std::thread::spawn(move || api.serve_bound(socket).unwrap());
    let body: Value = reqwest::blocking::Client::new()
        .get(&url)
        .timeout(Duration::from_secs(10))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .unwrap();
    // The added key: the controller crate version.
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    // Every old key keeps its old shape.
    assert_eq!(body["status"], "ok");
    let warmup = body["sandbox_warmup"].as_str().unwrap();
    assert!(
        ["preparing", "ready", "failed", "not_required"].contains(&warmup),
        "sandbox_warmup changed: {warmup}"
    );
    let storage = &body["storage"];
    let backend = storage["backend"].as_str().unwrap();
    assert!(
        ["sqlite", "surreal-embedded", "surreal-external"].contains(&backend),
        "storage.backend changed: {backend}"
    );
    assert!(storage["durability"].is_string());
    let state = body["event_log"]["state"].as_str().unwrap();
    assert!(
        ["off", "on", "degraded"].contains(&state),
        "event_log changed: {state}"
    );
    // The phone-only key stays absent on a desktop controller.
    assert!(body.get("platform").is_none());
}
