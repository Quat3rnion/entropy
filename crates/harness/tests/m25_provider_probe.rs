//! Provider test sends a real request; models load from the models endpoint.

use harness::chat_model::{self, ProviderProbe};
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderConfig, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server, StatusCode};

const MODELS: &str = r#"{"data":[{"id":"model-a"},{"id":"model-b"}]}"#;

fn serve_models(body: &'static str, status: u16) -> (String, Arc<Mutex<Vec<String>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let mut entry = vec![request.url().to_string()];
            for header in request.headers() {
                let name = header.field.as_str().to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    "authorization" | "x-api-key" | "anthropic-version"
                ) {
                    entry.push(format!("{}={}", name, header.value));
                }
            }
            sink.lock().unwrap().push(entry.join(" | "));
            let response = Response::from_string(body).with_status_code(StatusCode(status));
            if request.respond(response).is_err() {
                break;
            }
        }
    });
    (base, seen)
}

fn config(base: &str, protocol: ProviderProtocol, auth: AuthSource) -> ProviderConfig {
    ProviderConfig {
        id: "prv-probe".to_string(),
        name: "mock".to_string(),
        kind: ProviderKind::Hosted,
        model: "model-a".to_string(),
        endpoint: Some(base.to_string()),
        auth,
        protocol,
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
    }
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn provider_test_completes_model_discovery_for_chat_readiness() {
    let (base, seen) = serve_models(
        r#"{"data":[{"id":"q38fn","context_length":4096,"input_modalities":["text"]},{"id":"embedder","context_length":2048}]}"#,
        200,
    );
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m25-test-readiness"), 1).unwrap());
    controller.board.create_project("demo").unwrap();
    // Seed a provider without the API's automatic discovery on create.
    let mut provider = config(&base, ProviderProtocol::OpenAI, AuthSource::None);
    provider.model = "operator-default".to_string();
    provider.context_windows.insert("q38fn".into(), 8192);
    provider
        .modalities
        .insert("q38fn".into(), vec!["image".into()]);
    controller.providers.upsert(&provider).unwrap();
    let api = Api::new(controller.clone());
    let readiness = || {
        let (status, body) = api.handle("GET", "/api/readiness", "");
        assert_eq!(status, 200, "{body}");
        parsed(&body)
    };
    let discovery_done = |check: &Value| {
        check["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["id"] == "models")
            .unwrap()["done"]
            .as_bool()
            .unwrap()
    };
    assert!(!discovery_done(&readiness()));

    let (status, body) = api.handle("POST", &format!("/api/providers/{}/test", provider.id), "");
    assert_eq!(status, 200, "{body}");
    let probe = parsed(&body);
    assert_eq!(probe["ok"], true, "{body}");
    assert_eq!(probe["status"], 200, "{body}");
    assert_eq!(probe["models"], json!(["q38fn", "embedder"]), "{body}");
    assert_eq!(
        *seen.lock().unwrap(),
        ["/v1/models"],
        "no inference request"
    );

    let check = readiness();
    assert!(
        discovery_done(&check),
        "Test listed models but readiness still asks for discovery: {check}"
    );
    assert_eq!(check["ready"], true, "{check}");
    let (status, body) = api.handle("GET", &format!("/api/providers/{}/models", provider.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body), json!(["q38fn", "embedder"]));
    let stored = controller.providers.get(&provider.id).unwrap().unwrap();
    assert_eq!(stored.model, "operator-default");
    assert_eq!(stored.context_window("q38fn"), Some(8192));
    assert_eq!(stored.context_window("embedder"), Some(2048));
    assert!(stored.accepts_images("q38fn"));
}

#[test]
fn provider_test_keeps_cached_models_when_the_listing_yields_no_model_ids() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m25-test-no-models"), 1).unwrap());
    let api = Api::new(controller.clone());
    for (reply, upstream_status) in [
        (r#"{"data":[]}"#, 200),
        (r#"{"data":[{"id":"capability:vision:q38fn"}]}"#, 200),
        (MODELS, 503),
    ] {
        let (base, _) = serve_models(reply, upstream_status);
        let mut provider = config(&base, ProviderProtocol::OpenAI, AuthSource::None);
        provider.models = vec!["q38fn".into(), "capability:web_search".into()];
        controller.providers.upsert(&provider).unwrap();

        let (status, body) =
            api.handle("POST", &format!("/api/providers/{}/test", provider.id), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(parsed(&body)["status"], upstream_status);
        let (status, body) =
            api.handle("GET", &format!("/api/providers/{}/models", provider.id), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(parsed(&body), json!(["q38fn", "capability:web_search"]));
    }
}

#[test]
fn provider_test_and_refresh_report_discovery_write_failures() {
    let (base, seen) = serve_models(MODELS, 200);
    let dir = Controller::scratch("m25-discovery-write-failure");
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let provider = config(&base, ProviderProtocol::OpenAI, AuthSource::None);
    controller.providers.upsert(&provider).unwrap();
    // Reject cache writes while leaving reads and the remote probe working.
    rusqlite::Connection::open(dir.join("providers.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_discovery BEFORE UPDATE OF models ON providers
             BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;",
        )
        .unwrap();
    let api = Api::new(controller);
    for route in ["test", "models/refresh"] {
        let (status, body) = api.handle(
            "POST",
            &format!("/api/providers/{}/{route}", provider.id),
            "",
        );
        assert_eq!(status, 400, "{body}");
        let error = parsed(&body)["error"].as_str().unwrap().to_string();
        assert!(
            error.contains("Could not save discovered models"),
            "{error}"
        );
        assert!(error.contains("fixture storage failure"), "{error}");
    }
    assert_eq!(*seen.lock().unwrap(), ["/v1/models", "/v1/models"]);
    let (status, body) = api.handle("GET", &format!("/api/providers/{}/models", provider.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body), json!([]));
}

#[test]
fn probe_uses_a_real_models_request_and_discovers_ids() {
    let (base, seen) = serve_models(MODELS, 200);
    let probe: ProviderProbe = chat_model::probe(
        &config(&base, ProviderProtocol::OpenAI, AuthSource::None),
        Some("key-a"),
    );
    assert!(probe.ok);
    assert_eq!(probe.status, 200);
    assert_eq!(probe.models, vec!["model-a", "model-b"]);
    assert!(probe.error.is_none());
    let seen = seen.lock().unwrap();
    assert!(seen[0].contains("/v1/models"), "{}", seen[0]);
    assert!(
        seen[0].contains("authorization=Bearer key-a"),
        "{}",
        seen[0]
    );
}

#[test]
fn refresh_adopts_a_discovered_model_when_the_configured_one_is_stale() {
    let (base, _) = serve_models(MODELS, 200);
    let controller = Controller::open_fixture(&Controller::scratch("m25-stale-model"), 1).unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "local",
            ProviderKind::Local,
            "old/model",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let probe = controller.refresh_provider_models(&provider.id).unwrap();
    assert!(probe.ok);
    let saved = controller.providers.get(&provider.id).unwrap().unwrap();
    assert_eq!(saved.model, "model-a");
    assert_eq!(saved.models, vec!["model-a", "model-b"]);
}

#[test]
fn model_refresh_preserves_capability_markers() {
    let (base, _) = serve_models(MODELS, 200);
    let controller = Controller::open_fixture(&Controller::scratch("m25-markers"), 1).unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "gemini",
            ProviderKind::Local,
            "model-a",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::Gemini,
        )
        .unwrap();
    let mut marked = controller.providers.get(&provider.id).unwrap().unwrap();
    marked.models = vec![
        "capability:web_search".to_string(),
        "capability:image_generate".to_string(),
    ];
    controller.providers.upsert(&marked).unwrap();

    controller.refresh_provider_models(&provider.id).unwrap();
    let saved = controller.providers.get(&provider.id).unwrap().unwrap();
    assert_eq!(saved.model, "model-a");
    assert!(
        saved.models.contains(&"capability:web_search".to_string())
            && saved
                .models
                .contains(&"capability:image_generate".to_string()),
        "markers survive refresh: {:?}",
        saved.models
    );
    assert!(
        saved.models.contains(&"model-b".to_string()),
        "discovered ids merge"
    );
}

#[test]
fn local_providers_probe_and_complete_without_a_credential() {
    let (base, seen) = serve_models(MODELS, 200);
    let local = config(&base, ProviderProtocol::OpenAI, AuthSource::None);
    let probe = chat_model::probe(&local, None);
    assert!(probe.ok, "{:?}", probe.error);
    assert_eq!(probe.models, vec!["model-a", "model-b"]);
    assert!(
        seen.lock().unwrap()[0].contains("/v1/models"),
        "no auth header should be needed"
    );

    let (base, _) = serve_models(MODELS, 200);
    let local = config(&base, ProviderProtocol::OpenAI, AuthSource::None);
    let completion = chat_model::complete(
        &local,
        None,
        "system",
        &[chat_model::ChatMessage::user("hello")],
    );
    assert!(completion.is_ok(), "{completion:?}");
}

#[test]
fn probe_reports_http_failures_without_leaking_credentials() {
    let (base, _) = serve_models(r#"{"error":"bad key sk-probe-leak"}"#, 401);
    let probe = chat_model::probe(
        &config(&base, ProviderProtocol::Anthropic, AuthSource::None),
        Some("sk-probe-leak"),
    );
    assert!(!probe.ok);
    assert_eq!(probe.status, 401);
    assert!(probe.models.is_empty());
    let error = probe.error.unwrap();
    assert!(!error.contains("sk-probe-leak"), "{error}");
    assert!(error.contains("[redacted]"), "{error}");
}

#[test]
fn provider_test_and_models_discovery_work_through_the_api() {
    let (base, seen) = serve_models(MODELS, 200);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m25-probe"), 1).unwrap());
    let api = Api::new(controller.clone());
    std::env::set_var("ENTROPY_M25_TOKEN", "token");

    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": "mock", "kind": "hosted", "model": "model-a",
            "endpoint": base,
            "protocol": "openai",
            "auth": {"type": "env", "var": "ENTROPY_M25_TOKEN"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    assert_eq!(parsed(&body)["models"][0], "model-a", "{body}");
    assert!(seen.lock().unwrap()[0].contains("/v1/models"));

    let (status, body) = api.handle("GET", &format!("/api/providers/{id}/models"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 2);

    let (status, body) = api.handle("POST", &format!("/api/providers/{id}/test"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["ok"], true, "{body}");
    assert_eq!(parsed(&body)["models"][1], "model-b", "{body}");

    let (status, body) = api.handle("POST", &format!("/api/providers/{id}/models/refresh"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["ok"], true, "{body}");
    assert_eq!(parsed(&body)["models"].as_array().unwrap().len(), 2);
    std::env::remove_var("ENTROPY_M25_TOKEN");
}
