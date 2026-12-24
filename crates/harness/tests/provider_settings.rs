//! Per-provider request settings: custom headers, request timeout, retry/backoff,
//! per-model reasoning effort and local-endpoint TLS verification.
//!
//! RED: before the backend slice these fields are not part of ProviderConfig, so a
//! PUT carrying them is accepted but the settings never round-trip.

use harness::chat_model;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderConfig, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Response, Server, StatusCode};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// Create a local, no-auth provider through the API and return its id.
fn create_local(api: &Api) -> String {
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": "lan", "kind": "local", "model": "halogen-v2-abliterated",
            "endpoint": "http://127.0.0.1:9", "protocol": "openai",
            "auth": {"type": "none"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    parsed(&body)["id"].as_str().unwrap().to_string()
}

/// A full PUT body for the provider just created, carrying the new settings.
fn settings_put(id: &str, settings: Value) -> Value {
    let mut body = json!({
        "id": id,
        "name": "lan",
        "kind": "local",
        "model": "halogen-v2-abliterated",
        "endpoint": "http://127.0.0.1:9",
        "protocol": "openai",
        "auth": {"type": "none"},
        "enabled": true
    });
    if let Value::Object(map) = settings {
        for (key, value) in map {
            body[key] = value;
        }
    }
    body
}

fn read_provider(api: &Api, id: &str) -> Value {
    let (status, body) = api.handle("GET", "/api/providers", "");
    assert_eq!(status, 200, "{body}");
    parsed(&body)
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn provider_request_settings_round_trip_through_the_settings_api() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-roundtrip"), 1).unwrap(),
    );
    let api = Api::new(controller);
    let id = create_local(&api);

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &settings_put(
            &id,
            json!({
                "headers": {"X-Entropy-Fixture": "yes", "X-Tenant": "lab"},
                "request_timeout_secs": 45,
                "max_retries": 3,
                "retry_base_delay_ms": 250,
                "reasoning_effort": {"halogen-v2-abliterated": "high"},
                "tls_skip_verify": true
            }),
        )
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");

    let stored = read_provider(&api, &id);
    assert_eq!(
        stored["headers"],
        json!({"X-Entropy-Fixture": "yes", "X-Tenant": "lab"}),
        "{stored}"
    );
    assert_eq!(stored["request_timeout_secs"], 45, "{stored}");
    assert_eq!(stored["max_retries"], 3, "{stored}");
    assert_eq!(stored["retry_base_delay_ms"], 250, "{stored}");
    assert_eq!(
        stored["reasoning_effort"],
        json!({"halogen-v2-abliterated": "high"}),
        "{stored}"
    );
    assert_eq!(stored["tls_skip_verify"], true, "{stored}");
}

#[test]
fn provider_settings_absent_stay_absent_and_do_not_invent_values() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-absent"), 1).unwrap(),
    );
    let api = Api::new(controller);
    let id = create_local(&api);
    let stored = read_provider(&api, &id);
    // A provider that never set the new settings must report the honest defaults:
    // no headers, no effort, TLS verification on, and no timeout/retry overrides.
    assert_eq!(stored["headers"], json!({}), "{stored}");
    assert_eq!(stored["reasoning_effort"], json!({}), "{stored}");
    assert_eq!(stored["tls_skip_verify"], false, "{stored}");
    assert!(stored["request_timeout_secs"].is_null(), "{stored}");
    assert!(stored["max_retries"].is_null(), "{stored}");
    assert!(stored["retry_base_delay_ms"].is_null(), "{stored}");
}

#[test]
fn provider_settings_reject_bad_headers_timeouts_and_effort() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-invalid"), 1).unwrap(),
    );
    let api = Api::new(controller);
    let id = create_local(&api);

    // Overriding the auth or content-type header is refused.
    for header in [
        json!({"Authorization": "Bearer x"}),
        json!({"content-type": "text/plain"}),
    ] {
        let (status, body) = api.handle(
            "PUT",
            &format!("/api/providers/{id}"),
            &settings_put(&id, json!({"headers": header})).to_string(),
        );
        assert_eq!(status, 400, "header {header} must be refused: {body}");
    }

    // A header name with a control character is refused.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &settings_put(&id, json!({"headers": {"X-Bad\nName": "v"}})).to_string(),
    );
    assert_eq!(
        status, 400,
        "control-character header must be refused: {body}"
    );

    // A zero or out-of-range timeout is refused.
    for timeout in [json!(0), json!(999999)] {
        let (status, body) = api.handle(
            "PUT",
            &format!("/api/providers/{id}"),
            &settings_put(&id, json!({"request_timeout_secs": timeout})).to_string(),
        );
        assert_eq!(status, 400, "timeout {timeout} must be refused: {body}");
    }

    // An unknown reasoning effort level is refused.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &settings_put(
            &id,
            json!({"reasoning_effort": {"halogen-v2-abliterated": "extreme"}}),
        )
        .to_string(),
    );
    assert_eq!(status, 400, "unknown effort must be refused: {body}");
}

// ---- Honouring: the settings must actually affect requests this provider sends ----

/// A valid OpenAI-style completion body a loopback server can answer with.
const COMPLETION: &str = r#"{"choices":[{"message":{"content":"pong"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;

/// The swarm's coordinating planner must reply with one plan JSON object.
/// A loopback server that is asked to plan answers with a valid contract so
/// a draft can complete against a local provider; data roles still get
/// plain prose (`COMPLETION`).
fn merge_completion() -> String {
    let plan = json!({
        "markdown": "# Drafted plan",
        "research_refs": [],
        "stats": [],
        "acceptance_criteria": [],
        "steps": []
    });
    json!({
        "choices": [{"message": {"content": plan.to_string()}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1}
    })
    .to_string()
}

/// The marker in the coordinating planner's prompt: a request carrying it is
/// the merge, and gets the contract answer.
const MERGE_MARKER: &str = "Produce the final plan JSON";

/// A local, no-auth, OpenAI-protocol provider pointed at `endpoint`, ready for
/// the test to tune one request setting.
fn honour_provider(endpoint: &str) -> ProviderConfig {
    ProviderConfig {
        id: "prv-honour".to_string(),
        name: "mock".to_string(),
        kind: ProviderKind::Local,
        model: "local-model".to_string(),
        endpoint: Some(endpoint.to_string()),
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
    }
}

fn ping() -> chat_model::ChatMessage {
    chat_model::ChatMessage::user("ping")
}

#[test]
fn custom_request_headers_are_sent_to_the_provider() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let headers: Vec<String> = request
                .headers()
                .iter()
                .map(|h| format!("{}:{}", h.field.as_str(), h.value))
                .collect();
            sink.lock().unwrap().push(headers);
            let _ = request
                .respond(Response::from_string(COMPLETION).with_status_code(StatusCode(200)));
        }
    });
    let mut provider = honour_provider(&base);
    provider
        .headers
        .insert("X-Entropy-Fixture".to_string(), "yes".to_string());
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    assert!(completion.is_ok(), "{completion:?}");
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter().any(|headers| headers
            .iter()
            .any(|h| h.eq_ignore_ascii_case("x-entropy-fixture:yes"))),
        "the custom header must reach the provider: {seen:?}"
    );
}

#[test]
fn retry_policy_retries_a_failing_endpoint_then_succeeds() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let attempt = sink.fetch_add(1, Ordering::SeqCst);
            let (status, body) = if attempt < 2 {
                (StatusCode(503), r#"{"error":"busy"}"#.to_string())
            } else {
                (StatusCode(200), COMPLETION.to_string())
            };
            let _ = request.respond(Response::from_string(body).with_status_code(status));
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    assert!(completion.is_ok(), "{completion:?}");
    assert_eq!(
        served.load(Ordering::SeqCst),
        3,
        "two failures plus one success: the policy must retry the 503s"
    );
}

#[test]
fn retry_policy_gives_up_after_the_configured_attempts() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            sink.fetch_add(1, Ordering::SeqCst);
            let _ = request.respond(
                Response::from_string(r#"{"error":"busy}"#).with_status_code(StatusCode(503)),
            );
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    assert!(
        completion.is_err(),
        "a permanently failing endpoint must fail"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        3,
        "exactly one attempt plus max_retries retries"
    );
}

#[test]
fn a_blocking_completion_never_resends_when_x_should_retry_is_false() {
    use tiny_http::Header;

    // The provider explicitly said do not resend. Even with retry budget to
    // spare, the blocking path must send exactly one request and surface the
    // refusal: a second POST would duplicate a request the provider forbade,
    // and may bill for it twice.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            sink.fetch_add(1, Ordering::SeqCst);
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let _ = request.respond(
                Response::from_string(r#"{"error":{"message":"unavailable"}}"#)
                    .with_status_code(StatusCode(503))
                    .with_header(Header::from_bytes("x-should-retry", "false").unwrap()),
            );
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(5);
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    assert!(
        completion.is_err(),
        "a refused retry must not succeed silently: {completion:?}"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "x-should-retry: false must never be re-sent, whatever the budget"
    );
}

#[test]
fn x_should_retry_true_keeps_retrying_within_the_budget() {
    use tiny_http::Header;

    // The control for the test above: an explicit "may retry" leaves the
    // existing policy intact — one attempt plus max_retries, then the error.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            sink.fetch_add(1, Ordering::SeqCst);
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let _ = request.respond(
                Response::from_string(r#"{"error":{"message":"busy"}}"#)
                    .with_status_code(StatusCode(503))
                    .with_header(Header::from_bytes("x-should-retry", "true").unwrap()),
            );
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(5);
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    assert!(
        completion.is_err(),
        "a permanently failing endpoint must fail: {completion:?}"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        2,
        "x-should-retry: true must keep the existing one-attempt-plus-budget behaviour"
    );
}

/// Sign a provider in through a loopback OAuth mock whose model discovery
/// always answers `503` with the given `x-should-retry` stance, grant it one
/// retry, then run Test discovery once. Returns the number of discovery
/// requests that one Test made and the probe result.
fn oauth_discovery_refusal_probe(should_retry: &'static str) -> (usize, Value) {
    use harness::auth::Role;
    use tiny_http::Header;
    use url::Url;

    let discovery = Arc::new(AtomicUsize::new(0));
    let sink = discovery.clone();
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let url = request.url().to_string();
            if url == "/api/v1/auth/keys" {
                // The sign-in token exchange; never re-requested by a probe.
                let _ = request.respond(
                    Response::from_string(r#"{"key":"mock-oauth-access-token"}"#)
                        .with_status_code(StatusCode(200)),
                );
            } else if url == "/api/v1/models/user" {
                // Model discovery: a retriable failure that may carry a stance.
                sink.fetch_add(1, Ordering::SeqCst);
                let _ = request.respond(
                    Response::from_string(r#"{"error":"busy"}"#)
                        .with_status_code(StatusCode(503))
                        .with_header(Header::from_bytes("x-should-retry", should_retry).unwrap()),
                );
            } else {
                let _ = request.respond(
                    Response::from_string(format!("unexpected {url}"))
                        .with_status_code(StatusCode(404)),
                );
            }
        }
    });

    let dir = Controller::scratch("provider-settings-oauth-refusal");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("models-dev.json"),
        json!({"openrouter": {"models": {"vendor/fallback-chat": {}}}}).to_string(),
    )
    .unwrap();
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    controller
        .auth
        .set_password("operator", Role::Operator, "oauth-refusal-test")
        .unwrap();
    let operator = controller
        .auth
        .authenticate("operator", "oauth-refusal-test")
        .unwrap()
        .unwrap();
    let api = Api::new(Arc::new(controller)).with_provider_oauth_mock(&origin);

    let (status, body) = api.handle_with_auth(
        "POST",
        "/api/providers/oauth/start",
        &json!({
            "preset": "openrouter", "name": "openrouter",
            "callback_uri": "https://panel.example/api/providers/oauth/callback",
            "resource": "azure-resource", "project": "cloud-project",
        })
        .to_string(),
        Some(&operator.token),
    );
    assert_eq!(status, 200, "{body}");
    let pending: Value = serde_json::from_str(&body).unwrap();
    let authorize = Url::parse(pending["authorize_url"].as_str().unwrap()).unwrap();
    let redirect = authorize
        .query_pairs()
        .find(|(key, _)| key == "callback_url")
        .unwrap()
        .1;
    let attempt = format!(
        "/api/providers/oauth/attempts/{}",
        pending["id"].as_str().unwrap()
    );
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("{attempt}/paste"),
        &json!({"redirect": format!("{redirect}&code=test")}).to_string(),
        Some(&operator.token),
    );
    assert_eq!(status, 200, "{body}");
    let signed_in: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(signed_in["status"], "complete", "{signed_in}");
    let provider_id = signed_in["provider_id"].as_str().unwrap().to_string();

    // Grant one retry, so a retriable failure would be re-sent unless the
    // provider explicitly refuses the resend.
    let mut settings = read_provider(&api, &provider_id);
    assert!(!settings.is_null(), "the signed-in provider must be listed");
    settings["max_retries"] = json!(1);
    settings["retry_base_delay_ms"] = json!(5);
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{provider_id}"),
        &settings.to_string(),
    );
    assert_eq!(status, 200, "{body}");

    let before = discovery.load(Ordering::SeqCst);
    let (status, body) = api.handle("POST", &format!("/api/providers/{provider_id}/test"), "");
    assert_eq!(status, 200, "{body}");
    let result = parsed(&body);
    let sent = discovery.load(Ordering::SeqCst) - before;
    (sent, result)
}

#[test]
fn oauth_model_discovery_never_resends_when_x_should_retry_is_false() {
    // Test/Refresh on a signed-in provider reaches discovery through the
    // OAuth transport. A 503 that explicitly refuses a resend must end the
    // probe at one authenticated GET and surface the refusal: a second
    // request would duplicate a call the provider forbade, and may bill for
    // it twice.
    let (sent, result) = oauth_discovery_refusal_probe("false");
    assert_eq!(
        result["ok"], false,
        "a refused discovery must surface the failure: {result}"
    );
    assert_eq!(result["status"], 503, "{result}");
    assert!(
        result["error"]
            .as_str()
            .unwrap_or_default()
            .contains("Model service returned HTTP 503."),
        "the refusal must surface the provider's own status: {result}"
    );
    assert_eq!(
        sent, 1,
        "x-should-retry: false must never be re-sent, whatever the budget"
    );
}

#[test]
fn oauth_model_discovery_true_keeps_retrying_within_the_budget() {
    // The control for the test above: an explicit "may retry" leaves the
    // existing policy intact — one attempt plus max_retries, then the error.
    let (sent, result) = oauth_discovery_refusal_probe("true");
    assert_eq!(
        result["ok"], false,
        "a permanently failing endpoint must fail: {result}"
    );
    assert_eq!(
        sent, 2,
        "x-should-retry: true must keep the existing one-attempt-plus-budget behaviour"
    );
}

#[test]
fn request_timeout_is_enforced_against_a_slow_endpoint() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            std::thread::sleep(Duration::from_secs(30));
            let _ = request
                .respond(Response::from_string(COMPLETION).with_status_code(StatusCode(200)));
        }
    });
    let mut provider = honour_provider(&base);
    provider.request_timeout_secs = Some(1);
    let started = std::time::Instant::now();
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    let elapsed = started.elapsed();
    assert!(
        completion.is_err(),
        "a 1s timeout must fire before the 30s reply"
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "the request must not wait for the slow reply: {:?}",
        elapsed
    );
}

#[test]
fn tls_verification_is_skipped_only_for_a_configured_local_endpoint() {
    let (base, accepted) = self_signed_completion_server();
    // A local provider that opts in reaches the self-signed server.
    let mut skip = honour_provider(&base);
    skip.tls_skip_verify = true;
    let ok = chat_model::complete(&skip, None, "system", &[ping()]);
    assert!(
        ok.is_ok(),
        "local provider with TLS skip must connect: {ok:?}"
    );

    // A local provider that does not opt in is refused by the self-signed cert.
    // The server must still be listening (it serves every connection), so the
    // only way this fails is the certificate check, not a dead port: prove the
    // attempt reached the server before asserting the refusal.
    let before = accepted.load(Ordering::SeqCst);
    let verify = honour_provider(&base);
    let refused = chat_model::complete(&verify, None, "system", &[ping()]);
    assert!(
        refused.is_err(),
        "local provider without TLS skip must reject the self-signed cert"
    );
    assert!(
        accepted.load(Ordering::SeqCst) > before,
        "the refusal must reach the server and be a cert rejection, not a connection refusal"
    );

    // A hosted provider always verifies, even with the opt-in set.
    let before = accepted.load(Ordering::SeqCst);
    let mut hosted = honour_provider(&base);
    hosted.kind = ProviderKind::Hosted;
    hosted.tls_skip_verify = true;
    let hosted_refused = chat_model::complete(&hosted, None, "system", &[ping()]);
    assert!(
        hosted_refused.is_err(),
        "a hosted provider must always verify TLS"
    );
    assert!(
        accepted.load(Ordering::SeqCst) > before,
        "the hosted refusal must also reach the server, not fail on connection"
    );
}

#[test]
fn a_local_server_without_a_models_endpoint_can_be_fully_configured() {
    // Halogen shape: a local OpenAI-compatible LAN server with no /models
    // endpoint and no auth. Discovery must not be required to configure it,
    // and the real draft path must never call it.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let models_seen = Arc::new(AtomicUsize::new(0));
    let completions_seen = Arc::new(AtomicUsize::new(0));
    let models = models_seen.clone();
    let completions = completions_seen.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            // Read the body so the request can be routed by what it asks
            // for: the coordinating planner's merge gets the plan JSON
            // contract, a data role still gets plain prose.
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            if request.url() == "/v1/models" {
                models.fetch_add(1, Ordering::SeqCst);
                let _ = request.respond(
                    Response::from_string(r#"{"error":"no models here"}"#)
                        .with_status_code(StatusCode(404)),
                );
            } else {
                completions.fetch_add(1, Ordering::SeqCst);
                let reply = if body.contains(MERGE_MARKER) {
                    merge_completion()
                } else {
                    COMPLETION.to_string()
                };
                let _ =
                    request.respond(Response::from_string(reply).with_status_code(StatusCode(200)));
            }
        }
    });
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-halogen"), 1).unwrap(),
    );
    let api = Api::new(controller.clone());
    // Create against a closed port: the automatic discovery probe fails to
    // connect and invents nothing, and this server never sees a discovery
    // request. The operator already knows the model they run, so the default
    // model is given by hand; discovery is never required.
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": "halogen-lab", "kind": "local", "model": "halogen-v2-abliterated",
            "endpoint": "http://127.0.0.1:9", "protocol": "openai",
            "auth": {"type": "none"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let id = parsed(&body)["id"].as_str().unwrap().to_string();
    let stored = read_provider(&api, &id);
    assert_eq!(
        stored["models"],
        json!([]),
        "a failed probe invents nothing"
    );
    assert_eq!(stored["model"], "halogen-v2-abliterated");

    // The operator configures everything by hand: the default model, a manual
    // model list, per-model context/modality/effort, and request settings.
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/providers/{id}"),
        &json!({
            "id": id,
            "name": "halogen-lab",
            "kind": "local",
            "model": "halogen-v2-abliterated",
            "endpoint": base,
            "protocol": "openai",
            "auth": {"type": "none"},
            "enabled": true,
            "models": ["halogen-v2-abliterated"],
            "context_windows": {"halogen-v2-abliterated": 512000},
            "modalities": {"halogen-v2-abliterated": ["text"]},
            "reasoning_effort": {"halogen-v2-abliterated": "high"},
            "headers": {"X-Lab": "halogen"},
            "request_timeout_secs": 30,
            "max_retries": 1,
            "retry_base_delay_ms": 10,
            "tls_skip_verify": false
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let stored = read_provider(&api, &id);
    assert_eq!(stored["model"], "halogen-v2-abliterated");
    assert_eq!(
        stored["models"],
        json!(["halogen-v2-abliterated"]),
        "{stored}"
    );
    assert_eq!(
        stored["context_windows"],
        json!({"halogen-v2-abliterated": 512000}),
        "{stored}"
    );
    assert_eq!(
        stored["modalities"],
        json!({"halogen-v2-abliterated": ["text"]}),
        "{stored}"
    );
    assert_eq!(
        stored["reasoning_effort"],
        json!({"halogen-v2-abliterated": "high"}),
        "{stored}"
    );

    // The real draft path: create a plan and draft it. This is the path a
    // plan artifact uses (the provider-independent client the review flagged),
    // not a direct complete(). It must complete on the manual configuration.
    let project = controller.board.create_project("halogen lab").unwrap().id;
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{project}/plans"),
        &json!({
            "title": "Rebuild the deck",
            "source_prompt": "Write a plan to rebuild the deck.",
            "cost_ceiling_usd": Value::Null
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let plan = parsed(&body)["id"].as_str().unwrap().to_string();
    let (status, drafted) = api.handle(
        "POST",
        &format!("/api/plans/{plan}/draft"),
        &Value::Null.to_string(),
    );
    assert_eq!(status, 200, "the draft must succeed: {drafted}");

    // The draft reached the model and never touched model discovery.
    assert!(
        completions_seen.load(Ordering::SeqCst) >= 1,
        "the draft must have sent the plan to the model"
    );
    assert_eq!(
        models_seen.load(Ordering::SeqCst),
        0,
        "a configured local server without /models must trigger zero discovery requests"
    );
}

/// Serve self-signed HTTPS on a loopback port and return its base URL plus
/// the number of connections the server has accepted. The certificate is only
/// valid for `localhost`/`127.0.0.1` and is not in any trust store, so a
/// client that verifies certificates fails at the handshake. Every connection
/// is served, so a test can prove a client reached the TLS layer instead of
/// passing on a connection refusal: `/v1/models` answers 404 (the Halogen
/// shape), anything else answers a completion.
fn self_signed_completion_server() -> (String, Arc<AtomicUsize>) {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use rustls::{ServerConfig, ServerConnection, StreamOwned};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::sync::Arc;

    let dir = Controller::scratch("provider-settings-tls");
    std::fs::create_dir_all(&dir).unwrap();
    let status = Command::new("openssl")
        .env("OPENSSL_CONF", "/dev/null")
        .current_dir(&dir)
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-noenc",
            "-days",
            "2",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
            "key.pem",
            "-out",
            "cert.pem",
        ])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "openssl failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let cert = CertificateDer::from_pem_file(dir.join("cert.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(dir.join("key.pem")).unwrap();
    let config = Arc::new(
        ServerConfig::builder_with_provider(
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        )
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap(),
    );

    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            counter.fetch_add(1, Ordering::SeqCst);
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut tls = ServerConnection::new(config.clone()).unwrap();
            tls.complete_io(&mut stream).ok();
            let mut conn = StreamOwned::new(tls, stream);
            // Read the request headers, then the body the client declared, so a
            // large draft request never writes into a socket we closed.
            let mut buf = Vec::new();
            let mut chunk = [0u8; 2048];
            let mut header_end = None;
            loop {
                match conn.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                            }
                        }
                        if let Some(end) = header_end {
                            let head = String::from_utf8_lossy(&buf[..end.saturating_sub(4)]);
                            let mut path = String::new();
                            let mut expected = 0usize;
                            for (i, line) in head.lines().enumerate() {
                                if i == 0 {
                                    path = line.split(' ').nth(1).unwrap_or("").to_string();
                                } else if let Some((name, value)) = line.split_once(':') {
                                    if name.eq_ignore_ascii_case("content-length") {
                                        expected = value.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            let _ = path;
                            if buf.len() - end >= expected {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let path = head.lines().next().and_then(|l| l.split(' ').nth(1));
            let (code, body) = match path {
                Some(path) if path.starts_with("/v1/models") => {
                    (404, r#"{"error":"no models here"}"#.to_string())
                }
                // The coordinating planner's merge gets the plan JSON
                // contract; a data role still gets plain prose.
                _ if head.contains(MERGE_MARKER) => (200, merge_completion()),
                _ => (200, COMPLETION.to_string()),
            };
            let response = format!(
                "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = conn.write_all(response.as_bytes());
            let _ = conn.flush();
        }
    });
    (format!("https://127.0.0.1:{port}"), accepted)
}

// ---- The provider's client settings must be honoured on every path ----

/// Create a local provider through the API against a dead port (the create-time
/// probe fails and invents nothing) and return its id. The caller then PUTs the
/// real endpoint and the settings under test.
fn create_local_offline(api: &Api, name: &str) -> String {
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": name, "kind": "local", "model": "halogen-v2-abliterated",
            "endpoint": "http://127.0.0.1:9", "protocol": "openai",
            "auth": {"type": "none"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    parsed(&body)["id"].as_str().unwrap().to_string()
}

/// Point a created provider at `endpoint` with a partial settings body.
fn put_settings(api: &Api, id: &str, endpoint: &str, settings: Value) {
    let mut body = json!({
        "id": id, "name": "halogen", "kind": "local",
        "model": "halogen-v2-abliterated", "endpoint": endpoint,
        "protocol": "openai", "auth": {"type": "none"}, "enabled": true
    });
    if let Value::Object(map) = settings {
        for (key, value) in map {
            body[key] = value;
        }
    }
    let (status, resp) = api.handle("PUT", &format!("/api/providers/{id}"), &body.to_string());
    assert_eq!(status, 200, "{resp}");
}

/// Create a project with a plan in the drafting state and return the plan id.
fn create_drafting_plan(controller: &Controller, api: &Api) -> String {
    let project = controller
        .board
        .create_project("provider settings")
        .unwrap()
        .id;
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{project}/plans"),
        &json!({
            "title": "Rebuild the deck",
            "source_prompt": "Write a plan to rebuild the deck.",
            "cost_ceiling_usd": Value::Null
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    parsed(&body)["id"].as_str().unwrap().to_string()
}

#[test]
fn a_plan_draft_honours_tls_skip_verify_on_a_self_signed_provider() {
    let (base, accepted) = self_signed_completion_server();
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-draft-tls"), 1).unwrap(),
    );
    let api = Api::new(controller.clone());
    let id = create_local_offline(&api, "halogen-tls");
    put_settings(&api, &id, &base, json!({"tls_skip_verify": true}));
    let plan = create_drafting_plan(&controller, &api);
    let before = accepted.load(Ordering::SeqCst);
    let (status, drafted) = api.handle(
        "POST",
        &format!("/api/plans/{plan}/draft"),
        &Value::Null.to_string(),
    );
    assert!(
        accepted.load(Ordering::SeqCst) > before,
        "the draft must reach the self-signed server, not fail on connection"
    );
    assert_eq!(
        status, 200,
        "the draft must honour tls_skip_verify on a self-signed local provider: {drafted}"
    );
}

#[test]
fn a_plan_draft_honours_request_timeout_secs() {
    // A slow endpoint: a completion waits 30 seconds before replying.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            if request.url() == "/v1/models" {
                let _ =
                    request.respond(Response::from_string("{}").with_status_code(StatusCode(404)));
            } else {
                std::thread::sleep(Duration::from_secs(30));
                let _ = request
                    .respond(Response::from_string(COMPLETION).with_status_code(StatusCode(200)));
            }
        }
    });
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-draft-timeout"), 1)
            .unwrap(),
    );
    let api = Api::new(controller.clone());
    let id = create_local_offline(&api, "halogen-slow");
    put_settings(&api, &id, &base, json!({"request_timeout_secs": 1}));
    let plan = create_drafting_plan(&controller, &api);
    let started = std::time::Instant::now();
    let (status, drafted) = api.handle(
        "POST",
        &format!("/api/plans/{plan}/draft"),
        &Value::Null.to_string(),
    );
    let elapsed = started.elapsed();
    assert_ne!(
        status, 200,
        "a 1s request_timeout_secs must stop the draft: {drafted}"
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "the draft must not wait out the 30s slow reply: {elapsed:?}"
    );
}

#[test]
fn create_path_validates_request_settings_like_put() {
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-create-invalid"), 1)
            .unwrap(),
    );
    let api = Api::new(controller);
    // A reserved header must be refused with 400 before anything is created.
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": "lan", "kind": "local", "model": "m",
            "endpoint": "http://127.0.0.1:9", "protocol": "openai",
            "auth": {"type": "none"},
            "headers": {"Authorization": "Bearer x"}
        })
        .to_string(),
    );
    assert_eq!(
        status, 400,
        "a reserved header must be refused at create: {body}"
    );
    // Bad timeouts and an unknown reasoning-effort level are refused the same way.
    for bad in [
        json!({"request_timeout_secs": 0}),
        json!({"request_timeout_secs": 999999}),
        json!({"reasoning_effort": {"m": "extreme"}}),
    ] {
        let mut payload = json!({
            "name": "lan", "kind": "local", "model": "m",
            "endpoint": "http://127.0.0.1:9", "protocol": "openai",
            "auth": {"type": "none"}
        });
        if let Value::Object(map) = bad {
            for (key, value) in map {
                payload[key] = value;
            }
        }
        let (status, body) = api.handle("POST", "/api/providers", &payload.to_string());
        assert_eq!(
            status, 400,
            "invalid settings must be refused at create: {body}"
        );
    }
}

#[test]
fn create_path_applies_request_settings_to_its_discovery_probe() {
    // The create-time discovery probe must carry the operator's custom header.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let saw_header = Arc::new(Mutex::new(false));
    let flag = saw_header.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            if request.url() == "/v1/models" {
                let seen = request.headers().iter().any(|header| {
                    header
                        .field
                        .to_string()
                        .eq_ignore_ascii_case("x-discovery-probe")
                        && header.value == "yes"
                });
                *flag.lock().unwrap() = seen;
                let _ =
                    request.respond(Response::from_string("{}").with_status_code(StatusCode(200)));
            }
        }
    });
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-create-probe"), 1)
            .unwrap(),
    );
    let api = Api::new(controller);
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": "lan", "kind": "local", "model": "m",
            "endpoint": base, "protocol": "openai",
            "auth": {"type": "none"},
            "headers": {"X-Discovery-Probe": "yes"}
        })
        .to_string(),
    );
    assert_eq!(status, 201, "{body}");
    assert!(
        *saw_header.lock().unwrap(),
        "the create-time probe must carry the operator's header"
    );
}

#[test]
fn a_connection_reset_before_response_headers_is_retried() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    // A raw server that closes the first two connections without a reply and
    // answers the third with a completion.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let attempt = sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            if attempt < 2 {
                drop(stream); // close before any response header
                continue;
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{COMPLETION}",
                COMPLETION.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    assert!(
        completion.is_ok(),
        "a reset before response headers must be retried: {completion:?}"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        3,
        "two resets then one success"
    );
}

#[test]
fn a_reset_before_the_first_event_is_retried_but_a_partial_stream_is_not() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // Part A: the server closes the first two connections before any reply, so
    // nothing has been emitted; converse must retry under max_retries and the
    // third connection completes.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let attempt = sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            if attempt < 2 {
                drop(stream);
                continue;
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{COMPLETION}",
                COMPLETION.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let messages = [ModelMessage::User("ping".into())];
    let turn = converse(&provider, None, &messages, &[], &mut |_| {});
    assert!(
        turn.is_ok(),
        "a reset before the first event must be retried: {turn:?}"
    );
    assert_eq!(served.load(Ordering::SeqCst), 3);

    // Part B: a stream that emits one event then dies has emitted something, so
    // it must not be replayed: exactly one request and a failed turn.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let sse =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                       data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
            drop(stream); // close mid-stream, before a completion marker
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let mut events = Vec::new();
    let turn = converse(&provider, None, &messages, &[], &mut |event| {
        events.push(event)
    });
    assert!(turn.is_err(), "a partial stream must fail, not be replayed");
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "the partial stream must not be replayed"
    );
    assert!(!events.is_empty(), "the emitted event must reach the sink");
}

#[test]
fn a_503_with_x_should_retry_false_is_never_retried() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use tiny_http::Header;

    // The provider explicitly said not to resend: even with a retry policy
    // set and nothing emitted, the request must go out exactly once.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            sink.fetch_add(1, Ordering::SeqCst);
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let _ = request.respond(
                Response::from_string(r#"{"error":{"message":"unavailable"}}"#)
                    .with_status_code(StatusCode(503))
                    .with_header(Header::from_bytes("x-should-retry", "false").unwrap()),
            );
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let messages = [ModelMessage::User("ping".into())];
    let turn = converse(&provider, None, &messages, &[], &mut |_| {});
    assert!(turn.is_err(), "a refused retry must not succeed silently");
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "x-should-retry: false must never be re-sent"
    );
}

#[test]
fn an_sse_stream_that_closes_before_its_first_event_is_retried() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // The first two connections answer 200 + event-stream headers and close
    // before a single event byte arrives. Nothing reached the caller, so the
    // retry must be allowed and the third attempt may complete. A stream that
    // already emitted an event is still never replayed (see the test above).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let attempt = sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            if attempt < 2 {
                let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                                Connection: close\r\n\r\n";
                let _ = stream.write_all(headers.as_bytes());
                let _ = stream.flush();
                drop(stream); // close before the first event
                continue;
            }
            let sse = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n",
                "data: [DONE]\n\n",
            );
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let messages = [ModelMessage::User("ping".into())];
    let turn = converse(&provider, None, &messages, &[], &mut |_| {});
    assert!(
        turn.is_ok(),
        "a stream that closed before its first event must be retried: {turn:?}"
    );
    assert_eq!(served.load(Ordering::SeqCst), 3);
}

#[test]
fn a_streaming_retry_respects_retry_after() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    // The provider answers 429 with Retry-After: 2 and only admits a new
    // request once two seconds have passed since the first. With a 0 ms base
    // delay the retry must wait for the provider instead of exhausting every
    // attempt before it will accept a request.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    let first = Arc::new(Mutex::new(None::<Instant>));
    let seen = first.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let admitted = {
                let mut seen = seen.lock().unwrap();
                match *seen {
                    None => {
                        *seen = Some(Instant::now());
                        false
                    }
                    Some(start) => start.elapsed() >= Duration::from_secs(2),
                }
            };
            let (status, content_type, body) = if admitted {
                (
                    "200 OK",
                    "application/json",
                    format!("Content-Length: {}\r\n\r\n{COMPLETION}", COMPLETION.len()),
                )
            } else {
                (
                    "429 Too Many Requests",
                    "application/json",
                    format!(
                        "Retry-After: 2\r\nContent-Length: {}\r\n\r\n{{\"error\":{{\"message\":\"rate limited\"}}}}",
                        r#"{"error":{"message":"rate limited"}}"#.len()
                    ),
                )
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nConnection: close\r\n{body}"
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(0);
    let messages = [ModelMessage::User("ping".into())];
    let turn = converse(&provider, None, &messages, &[], &mut |_| {});
    assert!(
        turn.is_ok(),
        "the retry must wait out Retry-After instead of exhausting attempts: {turn:?}"
    );
    assert_eq!(served.load(Ordering::SeqCst), 2);
}

#[test]
fn an_oauth_stream_that_emitted_a_delta_is_never_resent() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // A Codex OAuth stream sends one text delta and then dies before the
    // completion marker. The OAuth hold keeps the delta back for redaction,
    // so the caller's sink never sees it — but the provider already produced
    // billable output, so the turn must fail once, not be replayed.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let sse = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
            );
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
            drop(stream); // close mid-stream, before response.completed
        }
    });
    let mut provider = honour_provider(&base);
    provider.auth = AuthSource::OAuth {
        preset: "codex".to_string(),
        context: None,
    };
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(5);
    let messages = [ModelMessage::User("ping".into())];
    let mut events = Vec::new();
    let turn = converse(
        &provider,
        Some("fake-oauth-token"),
        &messages,
        &[],
        &mut |event| events.push(event),
    );
    assert!(
        turn.is_err(),
        "a partial OAuth stream must fail, not be replayed"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "provider output was received before the disconnect, so the turn must not be re-sent"
    );
    assert!(
        events.is_empty(),
        "the held delta was never forwarded, so the caller saw nothing: {events:?}"
    );
}

#[test]
fn an_empty_oauth_stream_is_still_retried() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // The first two connections answer 200 + event-stream headers and close
    // before a single event: the OAuth hold received nothing, so the retry is
    // still allowed and the third attempt may complete.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let attempt = sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            if attempt < 2 {
                let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                                Connection: close\r\n\r\n";
                let _ = stream.write_all(headers.as_bytes());
                let _ = stream.flush();
                drop(stream); // close before the first event
                continue;
            }
            let sse = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"pong\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"pong\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
                "data: [DONE]\n\n",
            );
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut provider = honour_provider(&base);
    provider.auth = AuthSource::OAuth {
        preset: "codex".to_string(),
        context: None,
    };
    provider.max_retries = Some(2);
    provider.retry_base_delay_ms = Some(5);
    let messages = [ModelMessage::User("ping".into())];
    let mut events = Vec::new();
    let turn = converse(
        &provider,
        Some("fake-oauth-token"),
        &messages,
        &[],
        &mut |event| events.push(event),
    );
    assert!(
        turn.is_ok(),
        "an OAuth stream that closed before its first event must be retried: {turn:?}"
    );
    assert_eq!(served.load(Ordering::SeqCst), 3);
    assert!(
        !events.is_empty(),
        "the completed answer must reach the sink"
    );
}

#[test]
fn a_gateway_5xx_retry_after_beyond_the_budget_is_refused() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use tiny_http::Header;

    // A 504 that states Retry-After: 121 must not be re-sent: the requested
    // wait exceeds MAX_RETRY_AFTER (120 s), so the existing budget semantics
    // refuse the retry — and with a 0 ms base delay an immediate resend is
    // exactly what must not happen.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        while let Ok(mut request) = server.recv() {
            sink.fetch_add(1, Ordering::SeqCst);
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let _ = request.respond(
                Response::from_string(r#"{"error":{"message":"gateway timeout"}}"#)
                    .with_status_code(StatusCode(504))
                    .with_header(Header::from_bytes("Retry-After", "121").unwrap()),
            );
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(0);
    let messages = [ModelMessage::User("ping".into())];
    let turn = converse(&provider, None, &messages, &[], &mut |_| {});
    assert!(
        turn.is_err(),
        "a refused wait must surface the failure, not succeed silently"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "a Retry-After beyond MAX_RETRY_AFTER must not be re-sent immediately"
    );
}

#[test]
fn a_streaming_retry_respects_a_gateway_retry_after() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    // A 504 with Retry-After: 2 and a 0 ms base delay: the retry must wait
    // for the provider instead of resending immediately. The server only
    // admits a new request once two seconds have passed since the first.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    let first = Arc::new(Mutex::new(None::<Instant>));
    let seen = first.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let admitted = {
                let mut seen = seen.lock().unwrap();
                match *seen {
                    None => {
                        *seen = Some(Instant::now());
                        false
                    }
                    Some(start) => start.elapsed() >= Duration::from_secs(2),
                }
            };
            let (status, body) = if admitted {
                (
                    "200 OK",
                    format!("Content-Length: {}\r\n\r\n{COMPLETION}", COMPLETION.len()),
                )
            } else {
                (
                    "504 Gateway Timeout",
                    format!(
                        "Retry-After: 2\r\nContent-Length: {}\r\n\r\n{{\"error\":{{\"message\":\"gateway timeout\"}}}}",
                        r#"{"error":{"message":"gateway timeout"}}"#.len()
                    ),
                )
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\n{body}"
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut provider = honour_provider(&base);
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(0);
    let messages = [ModelMessage::User("ping".into())];
    let turn = converse(&provider, None, &messages, &[], &mut |_| {});
    assert!(
        turn.is_ok(),
        "the retry must wait out the gateway Retry-After instead of resending immediately: {turn:?}"
    );
    assert_eq!(served.load(Ordering::SeqCst), 2);
}

#[test]
fn a_tool_only_oauth_stream_is_never_resent() {
    use harness::agent::ModelMessage;
    use harness::chat_tools::converse;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // A Codex OAuth stream delivers a function-call output item and then dies
    // before the completion marker. The tool call never becomes a
    // caller-visible event, but the provider already produced billable
    // output, so the turn must fail once, not be replayed.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let sink = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            sink.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let sse = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"\"}}\n\n",
                "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"{}\"}}\n\n",
            );
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
            drop(stream); // close mid-stream, before response.completed
        }
    });
    let mut provider = honour_provider(&base);
    provider.auth = AuthSource::OAuth {
        preset: "codex".to_string(),
        context: None,
    };
    provider.max_retries = Some(1);
    provider.retry_base_delay_ms = Some(5);
    let messages = [ModelMessage::User("ping".into())];
    let mut events = Vec::new();
    let turn = converse(
        &provider,
        Some("fake-oauth-token"),
        &messages,
        &[],
        &mut |event| events.push(event),
    );
    assert!(
        turn.is_err(),
        "a tool-only OAuth stream must fail, not be replayed"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "the provider produced a tool call before the disconnect, so the turn must not be re-sent"
    );
    assert!(
        events.is_empty(),
        "the held tool call was never forwarded, so the caller saw nothing: {events:?}"
    );
}

/// A loopback provider that answers every request with `status`, optionally
/// carrying a `Retry-After` header, and counts the requests it serves.
fn gateway_server(status: u16, retry_after: Option<&'static str>) -> (String, Arc<AtomicUsize>) {
    use tiny_http::Header;
    let server = Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            seen.fetch_add(1, Ordering::SeqCst);
            let mut response = Response::from_string(r#"{"error":{"message":"gateway timeout"}}"#)
                .with_status_code(StatusCode(status));
            if let Some(value) = retry_after {
                response = response.with_header(Header::from_bytes("Retry-After", value).unwrap());
            }
            let _ = request.respond(response);
        }
    });
    (endpoint, count)
}

#[test]
fn a_gateway_retry_after_never_replays_a_durable_target() {
    use harness::model_routing::{ModelRoute, ModelTarget};

    // A durable chat target answers a 504 with Retry-After: 121 — beyond the
    // 120 s cap — and a fallback model is configured. Carrying the gateway
    // delay must not grant the adapter permission to replay the unknown
    // outcome: no same-target retry, no failover, and the run surfaces the
    // same "may have run" error it surfaced before Retry-After was carried
    // on a gateway 5xx.
    let controller = Arc::new(
        Controller::open_fixture(
            &Controller::scratch("provider-settings-gateway-card-run"),
            1,
        )
        .unwrap(),
    );
    let (primary_endpoint, primary_count) = gateway_server(504, Some("121"));
    let (fallback_endpoint, fallback_count) = gateway_server(200, None);
    let project = controller
        .board
        .create_project("gateway card run")
        .unwrap()
        .id;
    let session = controller
        .sessions
        .create("orchestrator", &project, "gateway card run")
        .unwrap()
        .id;
    let create = |name, model, endpoint| {
        controller
            .providers
            .create_with_protocol(
                name,
                ProviderKind::Local,
                model,
                Some(endpoint),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id
    };
    let primary = create("A", "model-a", &primary_endpoint);
    let fallback = create("B", "model-b", &fallback_endpoint);
    for (id, window) in [(&primary, 64_000), (&fallback, 32_000)] {
        let mut provider = controller.providers.get(id).unwrap().unwrap();
        provider
            .context_windows
            .insert(provider.model.clone(), window);
        controller.providers.upsert(&provider).unwrap();
    }
    controller.gate.set_limit(&primary, Some(1)).unwrap();
    controller.gate.set_limit(&fallback, Some(1)).unwrap();
    controller
        .routes
        .upsert(&ModelRoute {
            key: "gateway-card-run".into(),
            project_id: Some(project.clone()),
            primary: ModelTarget {
                provider_id: primary.clone(),
                model: "model-a".into(),
            },
            fallbacks: vec![ModelTarget {
                provider_id: fallback.clone(),
                model: "model-b".into(),
            }],
        })
        .unwrap();
    let api = Api::new(controller);
    let mut sse = String::new();
    api.stream_chat(
        &json!({
            "project_id": project,
            "session_id": session,
            "route_key": "gateway-card-run",
            "input": "look at the project"
        })
        .to_string(),
        &mut |frame| sse.push_str(frame),
    )
    .unwrap();
    assert_eq!(
        primary_count.load(Ordering::SeqCst),
        1,
        "the primary must not be re-sent after an unknown gateway outcome: {sse}"
    );
    assert_eq!(
        fallback_count.load(Ordering::SeqCst),
        0,
        "the fallback must not replay a possibly-accepted request: {sse}"
    );
    assert!(!sse.contains("model_switched"), "{sse}");
    assert!(
        sse.contains("may have run"),
        "the run must surface the unknown outcome as before: {sse}"
    );
}
