//! Discovery and inference must derive the same provider URLs the catalog's
//! preset bases imply. Offline fixture: every request is answered locally and
//! the exact outgoing paths are asserted.

use harness::agent::ModelMessage;
use harness::chat_model::probe;
use harness::chat_tools::converse;
use harness::provider_config::{AuthSource, ProviderConfig, ProviderKind, ProviderProtocol};
use harness::provider_presets::{self, WireKind};
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server};

const MODELS: &str = r#"{"data":[{"id":"fixture-model"}]}"#;
const OPENAI_REPLY: &str = r#"{"choices":[{"message":{"content":"pong"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
const ANTHROPIC_REPLY: &str =
    r#"{"content":[{"type":"text","text":"pong"}],"usage":{"input_tokens":1,"output_tokens":1}}"#;

/// The path component of a preset base URL, without origin or trailing slash.
fn base_path(base: &str) -> String {
    url::Url::parse(base)
        .ok()
        .map(|url| url.path().trim_end_matches('/').to_string())
        .unwrap_or_default()
}

#[test]
fn openai_preset_base_yields_versioned_discovery_and_inference_paths() {
    preset_paths("openai", "/v1/models", "/v1/chat/completions");
}

#[test]
fn messages_presets_do_not_duplicate_the_messages_suffix() {
    preset_paths("openrouter-messages", "/api/v1/models", "/api/v1/messages");
    preset_paths(
        "ark-messages",
        "/api/compatible/v1/models",
        "/api/compatible/v1/messages",
    );
}

/// Point one preset at a loopback fixture and assert the discovery and
/// inference requests carry exactly `expected_models` and `expected_inference`.
fn preset_paths(id: &str, expected_models: &str, expected_inference: &str) {
    let preset = provider_presets::get(id).unwrap_or_else(|| panic!("missing preset: {id}"));
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let anthropic = preset.kind == WireKind::Anthropic;
    std::thread::spawn(move || {
        while let Ok(Some(mut request)) = server.recv_timeout(std::time::Duration::from_secs(30)) {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let url = request.url().to_string();
            sink.lock().unwrap().push(url.clone());
            let reply = if url.ends_with("/models") {
                Response::from_string(MODELS)
            } else if anthropic {
                Response::from_string(ANTHROPIC_REPLY)
            } else {
                Response::from_string(OPENAI_REPLY)
            };
            let _ = request.respond(reply);
        }
    });
    let provider = ProviderConfig {
        id: format!("prv-{id}"),
        name: id.to_string(),
        kind: ProviderKind::Hosted,
        model: "fixture-model".to_string(),
        endpoint: Some(format!("{origin}{}", base_path(preset.base_url))),
        auth: AuthSource::None,
        protocol: match preset.kind {
            WireKind::Anthropic => ProviderProtocol::Anthropic,
            _ => ProviderProtocol::OpenAI,
        },
        models: vec!["fixture-model".to_string()],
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
    let result = probe(&provider, None);
    assert!(result.ok, "{id}: discovery failed: {:?}", result.error);
    assert_eq!(
        seen.lock().unwrap().last().map(String::as_str),
        Some(expected_models),
        "{id}: discovery URL"
    );
    seen.lock().unwrap().clear();
    let turn = converse(
        &provider,
        None,
        &[ModelMessage::User("ping".into())],
        &[],
        &mut |_| {},
    );
    assert!(turn.is_ok(), "{id}: inference failed: {:?}", turn.err());
    assert_eq!(
        seen.lock().unwrap().last().map(String::as_str),
        Some(expected_inference),
        "{id}: inference URL"
    );
}
