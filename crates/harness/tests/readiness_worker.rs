//! Readiness keeps the configured checklist separate from the worker sandbox
//! state. The checklist answers "can this controller chat"; the worker state
//! answers "can cards run here", and neither invents a check the controller
//! does not perform.

use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderConfig, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::Value;
use std::{sync::Arc, time::Duration, time::Instant};
use tiny_http::{Response, Server, StatusCode};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn readiness_reports_the_worker_sandbox_state_the_health_endpoint_reports() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("readiness-worker"), 1).unwrap());
    let api = Api::new(controller);
    let (status, body) = api.handle("GET", "/api/readiness", "");
    assert_eq!(status, 200, "{body}");
    let readiness = parsed(&body);
    let (status, body) = api.handle("GET", "/api/health", "");
    assert_eq!(status, 200, "{body}");
    let health = parsed(&body);
    // A fixture that never started a run has not probed the sandbox. That is
    // an honest "preparing", not a failure and not a missing check.
    assert_eq!(health["sandbox_warmup"], "preparing");
    let sandbox = readiness["sandbox"]
        .as_object()
        .expect("readiness must report the worker sandbox state");
    assert_eq!(
        sandbox["status"], health["sandbox_warmup"],
        "readiness and health must report one worker state: {readiness}"
    );
    // Worker state is not a setup step and does not touch the checklist.
    let steps = readiness["steps"].as_array().expect("steps");
    assert_eq!(
        steps.len(),
        5,
        "the checklist keeps its five steps: {readiness}"
    );
    assert!(steps
        .iter()
        .all(|step| !step["id"].as_str().unwrap().contains("sandbox")));
    assert_eq!(readiness["ready"], false);
}

/// A ready-to-chat configuration whose worker sandbox cannot start must still
/// report ready for chat, and must say separately that cards cannot run.
#[cfg(target_os = "linux")]
#[test]
fn readiness_reports_ready_chat_with_an_unavailable_worker_and_a_reason() {
    // Point the probe at a path that cannot exist so the warmup settles to
    // "failed" without touching the real sandbox of this host.
    std::env::set_var("ENTROPY_BWRAP", "/nonexistent/readiness-worker-bwrap");
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("readiness-worker-failed"), 1).unwrap(),
    );
    controller.board.create_project("demo").unwrap();
    // A local mock models endpoint makes the configuration chat-ready without
    // any external network.
    let models = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", models.server_addr());
    std::thread::spawn(move || {
        while let Ok(request) = models.recv() {
            let response = Response::from_string(r#"{"data":[{"id":"model-a"}]}"#)
                .with_status_code(StatusCode(200));
            if request.respond(response).is_err() {
                break;
            }
        }
    });
    let provider = ProviderConfig {
        id: "prv-readiness".to_string(),
        name: "mock".to_string(),
        kind: ProviderKind::Hosted,
        model: "model-a".to_string(),
        endpoint: Some(endpoint),
        auth: AuthSource::None,
        protocol: ProviderProtocol::OpenAI,
        models: Vec::new(),
        model_source: None,
        context_windows: Default::default(),
        modalities: Default::default(),
        models_dev_provider: None,
        enabled: true,
        headers: Default::default(),
        request_timeout_secs: None,
        max_retries: None,
        retry_base_delay_ms: None,
        reasoning_effort: Default::default(),
        tls_skip_verify: false,
    };
    controller.providers.upsert(&provider).unwrap();
    let api = Arc::new(Api::new(controller.clone()));
    let (status, body) = api.handle("POST", "/api/providers/prv-readiness/test", "");
    assert_eq!(status, 200, "model discovery failed: {body}");
    let socket = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", socket.server_addr());
    std::thread::spawn(move || api.serve_bound(socket).unwrap());
    let client = reqwest::blocking::Client::builder()
        .timeout(TEST_WAIT)
        .build()
        .unwrap();
    // The server starts the warmup thread; wait for it to settle.
    let deadline = Instant::now() + TEST_WAIT;
    let warmup = loop {
        let health: Value = client
            .get(format!("{base}/api/health"))
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .unwrap();
        match health["sandbox_warmup"].as_str() {
            Some("ready" | "failed") => {
                break health["sandbox_warmup"].as_str().unwrap().to_string()
            }
            Some("preparing") => (),
            other => panic!("missing sandbox warmup status: {other:?}"),
        }
        assert!(Instant::now() < deadline, "sandbox warmup did not settle");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(warmup, "failed", "the probe must fail on a missing bwrap");
    let readiness: Value = client
        .get(format!("{base}/api/readiness"))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(
        readiness["ready"], true,
        "a working chat configuration stays ready: {readiness}"
    );
    assert_eq!(
        readiness["sandbox"]["status"], "failed",
        "worker state stays separate from the checklist: {readiness}"
    );
    let reason = readiness["sandbox"]["reason"]
        .as_str()
        .expect("an unavailable worker sandbox must say why");
    assert!(!reason.trim().is_empty(), "the reason must not be empty");
}
