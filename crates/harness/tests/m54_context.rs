//! Context usage: model windows come from discovery, each model request
//! records prompt + completion of that request (never a sum across tool
//! rounds), and chat, sessions and cards expose their latest snapshot.

use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::Value;
use std::io::Read;
use std::sync::Arc;
use tiny_http::{Header, Response, Server};

const MODEL_WINDOW: u64 = 32_768;

/// Serve /v1/models with a context length, and chat replies in order.
fn serve(replies: Vec<&'static str>) -> String {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", server.server_addr());
    std::thread::spawn(move || {
        let mut replies = replies.into_iter();
        for mut request in server.incoming_requests() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let reply = if request.url().ends_with("/models") {
                format!(
                    r#"{{"data":[{{"id":"model-x","context_length":{MODEL_WINDOW}}},{{"id":"other"}}]}}"#
                )
            } else {
                replies
                    .next()
                    .unwrap_or(r#"{"choices":[{"message":{"content":"end"}}]}"#)
                    .to_owned()
            };
            let _ = request.respond(Response::from_string(reply).with_header(
                Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
            ));
        }
    });
    base
}

const CALL: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"board_inspect","arguments":"{}"}}]}}],"usage":{"prompt_tokens":300,"completion_tokens":20}}"#;
const ANSWER: &str = r#"{"choices":[{"message":{"role":"assistant","content":"two cards"}}],"usage":{"prompt_tokens":400,"completion_tokens":30}}"#;
const NO_USAGE: &str = r#"{"choices":[{"message":{"role":"assistant","content":"hello there"}}]}"#;

fn setup(label: &str, replies: Vec<&'static str>) -> (Arc<Controller>, String, String) {
    let base = serve(replies);
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(label), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    (controller, project.id, provider.id)
}

#[test]
fn discovery_stores_context_windows_and_updates_keep_them() {
    let (controller, _project, provider) = setup("m54-discover", vec![]);
    let probe = controller.refresh_provider_models(&provider).unwrap();
    assert!(probe.ok, "{:?}", probe.error);
    let stored = controller.providers.get(&provider).unwrap().unwrap();
    assert_eq!(stored.context_window("model-x"), Some(MODEL_WINDOW));
    assert_eq!(
        stored.context_window("other"),
        None,
        "unknown stays unknown"
    );

    // A client update that omits context_windows does not wipe them.
    let api = Api::new(controller.clone());
    let mut payload = serde_json::to_value(&stored).unwrap();
    payload.as_object_mut().unwrap().remove("context_windows");
    payload["name"] = "renamed".into();
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{provider}"),
        &payload.to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let stored = controller.providers.get(&provider).unwrap().unwrap();
    assert_eq!(stored.name, "renamed");
    assert_eq!(stored.context_window("model-x"), Some(MODEL_WINDOW));
}

#[test]
fn chat_reports_the_latest_request_not_a_sum() {
    let (controller, project, provider) = setup("m54-chat", vec![CALL, ANSWER]);
    controller.refresh_provider_models(&provider).unwrap();
    let mut events = Vec::new();
    let response = controller
        .chat_streaming(&project, None, "how many cards?", None, None, &mut |e| {
            events.push(e)
        })
        .unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let context = response.context.expect("context reported");
    assert_eq!(
        context.tokens, 430,
        "latest request: 400 prompt + 30 completion"
    );
    assert_eq!(context.window, Some(MODEL_WINDOW));
    assert!(!context.estimated);

    let measured: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::Context { tokens, .. } => Some(*tokens),
            _ => None,
        })
        .collect();
    assert_eq!(measured, vec![320, 430], "one event per model request");

    let api = Api::new(controller.clone());
    let (status, body) = api.handle("GET", &format!("/api/context?project={project}"), "");
    assert_eq!(status, 200, "{body}");
    let snapshot: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(snapshot["tokens"], 430);
    assert_eq!(snapshot["window"], MODEL_WINDOW);
    let (_, body) = api.handle("GET", &format!("/api/projects/{project}/context"), "");
    let all: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(all["chat"]["tokens"], 430, "{all}");
}

#[test]
fn a_provider_without_usage_gives_an_estimate_and_unknown_window() {
    let (controller, project, _provider) = setup("m54-estimate", vec![NO_USAGE]);
    // No discovery: the window is unknown, not guessed.
    let response = controller.chat(&project, None, "hi", None, None).unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let context = response.context.expect("context reported");
    assert!(context.estimated);
    assert!(context.tokens > 0);
    assert_eq!(context.window, None);
}

#[test]
fn unknown_window_sends_protected_chat_input_above_soft_target() {
    let (controller, project, provider) = setup("m54-large-unknown", vec![NO_USAGE]);
    let stored = controller.providers.get(&provider).unwrap().unwrap();
    assert_eq!(stored.context_window("model-x"), None);
    let input = "[x,y]".repeat(110_000);
    let response = controller.chat(&project, None, &input, None, None).unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    let context = response.context.expect("provider received protected input");
    assert_eq!(context.window, None);
    assert!(context.tokens > 96_000);
}

#[test]
fn unmeasured_scopes_are_null_not_zero() {
    let (controller, project, _provider) = setup("m54-empty", vec![]);
    let card = controller
        .board
        .create_card(&project, "never run", "body", 3, &[])
        .unwrap();
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("GET", &format!("/api/context?card={}", card.id), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, "null");
    let (_, body) = api.handle("GET", &format!("/api/projects/{project}/context"), "");
    let all: Value = serde_json::from_str(&body).unwrap();
    assert!(all["chat"].is_null(), "{all}");
    assert!(all["cards"].as_object().unwrap().is_empty(), "{all}");
}
