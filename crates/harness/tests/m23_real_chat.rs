//! Chat calls real LLM endpoints, records usage and never echoes as a fallback.

use harness::chat_model::{self, ChatMessage};
use harness::controller::Controller;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{
    AuthSource, ProviderConfig, ProviderKind, ProviderProtocol, ProviderStore,
};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server, StatusCode};

const OPENAI_BODY: &str = r#"{"choices":[{"message":{"content":"Hello from the model"}}],"usage":{"prompt_tokens":12,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":3}}}"#;
const ANTHROPIC_BODY: &str = r#"{"content":[{"type":"text","text":"Anthropic reply"}],"usage":{"input_tokens":7,"output_tokens":4,"cache_read_input_tokens":2}}"#;

/// Serve exactly one completion and record the request path and auth headers.
fn serve_once(body: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        let request = match server.recv() {
            Ok(request) => request,
            Err(_) => return,
        };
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
        let response = Response::from_string(body).with_status_code(StatusCode(200));
        let _ = request.respond(response);
    });
    (base, seen)
}

fn provider(base: String, protocol: ProviderProtocol, auth: AuthSource) -> ProviderConfig {
    ProviderConfig {
        id: "prv-test".to_string(),
        name: "mock".to_string(),
        kind: ProviderKind::Hosted,
        model: "model-x".to_string(),
        endpoint: Some(base),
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
fn openai_and_anthropic_completions_parse_text_and_usage() {
    let (base, seen) = serve_once(OPENAI_BODY);
    let completion = chat_model::complete(
        &provider(base, ProviderProtocol::OpenAI, AuthSource::None),
        Some("secret-a"),
        "system",
        &[ChatMessage::user("hi")],
    )
    .unwrap();
    assert_eq!(completion.text, "Hello from the model");
    assert_eq!(completion.sample.input_tokens, 12);
    assert_eq!(completion.sample.output_tokens, 5);
    assert_eq!(completion.sample.cache_read_tokens, 3);
    let seen = seen.lock().unwrap();
    assert!(seen[0].contains("/chat/completions"), "{}", seen[0]);
    assert!(
        seen[0].contains("authorization=Bearer secret-a"),
        "{}",
        seen[0]
    );
    drop(seen);

    let (base, seen) = serve_once(ANTHROPIC_BODY);
    let completion = chat_model::complete(
        &provider(base, ProviderProtocol::Anthropic, AuthSource::None),
        Some("secret-b"),
        "system",
        &[ChatMessage::user("hi")],
    )
    .unwrap();
    assert_eq!(completion.text, "Anthropic reply");
    assert_eq!(completion.sample.input_tokens, 7);
    assert_eq!(completion.sample.output_tokens, 4);
    assert_eq!(completion.sample.cache_read_tokens, 2);
    let seen = seen.lock().unwrap();
    assert!(seen[0].contains("/v1/messages"), "{}", seen[0]);
    assert!(seen[0].contains("x-api-key=secret-b"), "{}", seen[0]);
    assert!(
        seen[0].contains("anthropic-version=2023-06-01"),
        "{}",
        seen[0]
    );
}

#[test]
fn errors_never_leak_the_credential() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        let request = match server.recv() {
            Ok(request) => request,
            Err(_) => return,
        };
        let response = Response::from_string(r#"{"error":"bad key sk-leak-12345"}"#)
            .with_status_code(StatusCode(401));
        let _ = request.respond(response);
    });
    let error = chat_model::complete(
        &provider(base, ProviderProtocol::OpenAI, AuthSource::None),
        Some("sk-leak-12345"),
        "system",
        &[ChatMessage::user("hi")],
    )
    .unwrap_err()
    .to_string();
    assert!(!error.contains("sk-leak-12345"), "{error}");
    assert!(error.contains("[redacted]"), "{error}");
}

#[test]
fn provider_protocol_persists() {
    let store = ProviderStore::open_in_memory().unwrap();
    let record = store
        .create_with_protocol(
            "claude",
            ProviderKind::Hosted,
            "model-x",
            Some("https://api.anthropic.com"),
            AuthSource::None,
            ProviderProtocol::Anthropic,
        )
        .unwrap();
    assert_eq!(
        store.get(&record.id).unwrap().unwrap().protocol,
        ProviderProtocol::Anthropic
    );
}

#[test]
fn chat_uses_the_model_records_usage_and_is_not_an_echo() {
    let (base, _) = serve_once(OPENAI_BODY);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m23-real-chat"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    std::env::set_var("ENTROPY_M23_TOKEN", "token");
    let record = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Hosted,
            "model-x",
            Some(&base),
            AuthSource::Env {
                var: "ENTROPY_M23_TOKEN".to_string(),
            },
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    controller
        .routes
        .upsert(&ModelRoute {
            key: "orchestrator".to_string(),
            project_id: Some(project.id.clone()),
            primary: ModelTarget {
                provider_id: record.id.clone(),
                model: "model-x".to_string(),
            },
            fallbacks: Vec::new(),
        })
        .unwrap();

    let api = Api::new(controller.clone());
    let (status, body) = api.handle(
        "POST",
        "/api/chat",
        &json!({"project_id": project.id, "input": "hello"}).to_string(),
    );
    std::env::remove_var("ENTROPY_M23_TOKEN");
    assert_eq!(status, 200, "{body}");
    let value = parsed(&body);
    assert_eq!(value["text"], "Hello from the model", "{body}");
    assert_eq!(value["model"], "mock:model-x", "{body}");
    assert!(value["error"].is_null(), "{body}");

    let summary = controller.usage.summary_all().unwrap();
    assert_eq!(summary.records, 1);
    assert_eq!(summary.output_tokens, 5);
    assert!(summary.latency_ms > 0);
    assert!(summary.output_tokens_per_second().unwrap() > 0.0);
}

#[test]
fn chat_without_a_model_reports_an_error_instead_of_echoing() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m23-no-model"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/chat",
        &json!({"project_id": project.id, "input": "hello"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let value = parsed(&body);
    assert!(value["error"].as_str().is_some(), "{body}");
    assert_ne!(value["text"], "hello");
    assert!(value["text"].as_str().unwrap().contains("No usable model"));
    assert!(value["model"].is_null());
}

#[test]
fn slash_commands_stay_deterministic_even_with_a_model_configured() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m23-command"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/chat",
        &json!({"project_id": project.id, "input": "/goal ship it"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let value = parsed(&body);
    assert_eq!(value["text"], "Goal update requested: ship it", "{body}");
    assert_eq!(value["actions"][0]["type"], "set_goal", "{body}");
    assert!(value["model"].is_null());
}

/// With an enabled provider but no model route, chat answers through that
/// provider (the UI promises "the controller picks a provider itself").
#[test]
fn chat_without_a_route_uses_the_only_usable_provider() {
    let (base, seen) = serve_once(OPENAI_BODY);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m23-no-route"), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    controller
        .providers
        .create_with_protocol(
            "halogen",
            ProviderKind::Hosted,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/chat",
        &json!({"project_id": project.id, "input": "hello"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let value = parsed(&body);
    assert!(value["error"].is_null(), "{body}");
    assert_eq!(value["text"], "Hello from the model", "{body}");
    assert!(!seen.lock().unwrap().is_empty(), "the provider was called");
}
