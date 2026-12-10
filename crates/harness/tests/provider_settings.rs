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
fn request_timeout_is_enforced_against_a_slow_endpoint() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            std::thread::sleep(Duration::from_secs(3));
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
        "a 1s timeout must fire before the 3s reply"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "the request must not wait for the slow reply: {:?}",
        elapsed
    );
}

#[test]
fn tls_verification_is_skipped_only_for_a_configured_local_endpoint() {
    let base = self_signed_completion_server();
    // A local provider that opts in reaches the self-signed server.
    let mut skip = honour_provider(&base);
    skip.tls_skip_verify = true;
    let ok = chat_model::complete(&skip, None, "system", &[ping()]);
    assert!(
        ok.is_ok(),
        "local provider with TLS skip must connect: {ok:?}"
    );

    // A local provider that does not opt in is refused by the self-signed cert.
    let verify = honour_provider(&base);
    let refused = chat_model::complete(&verify, None, "system", &[ping()]);
    assert!(
        refused.is_err(),
        "local provider without TLS skip must reject the self-signed cert"
    );

    // A hosted provider always verifies, even with the opt-in set.
    let mut hosted = honour_provider(&base);
    hosted.kind = ProviderKind::Hosted;
    hosted.tls_skip_verify = true;
    let hosted_refused = chat_model::complete(&hosted, None, "system", &[ping()]);
    assert!(
        hosted_refused.is_err(),
        "a hosted provider must always verify TLS"
    );
}

#[test]
fn a_local_server_without_a_models_endpoint_can_be_fully_configured() {
    // Halogen shape: a local OpenAI-compatible LAN server with no /models
    // endpoint and no auth. Discovery must not be required to configure it.
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            if request.url() == "/v1/models" {
                let _ = request.respond(
                    Response::from_string(r#"{"error":"no models here"}"#)
                        .with_status_code(StatusCode(404)),
                );
            } else {
                let _ = request
                    .respond(Response::from_string(COMPLETION).with_status_code(StatusCode(200)));
            }
        }
    });
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("provider-settings-halogen"), 1).unwrap(),
    );
    let api = Api::new(controller.clone());
    // Create against the server itself: the automatic discovery probe hits the
    // missing /models endpoint, fails, and must leave the record alone. The
    // operator already knows the model they run, so the default model is given
    // by hand; discovery is never required.
    let (status, body) = api.handle(
        "POST",
        "/api/providers",
        &json!({
            "name": "halogen-lab", "kind": "local", "model": "halogen-v2-abliterated",
            "endpoint": base, "protocol": "openai",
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

    // Inference works with the manual configuration and without any discovery.
    let provider = controller.providers.get(&id).unwrap().unwrap();
    let completion = chat_model::complete(&provider, None, "system", &[ping()]);
    assert!(completion.is_ok(), "{completion:?}");
}

/// Serve one self-signed HTTPS completion on a loopback port and return its
/// base URL. The certificate is only valid for `localhost`/`127.0.0.1` and is
/// not in any trust store, so a client that verifies certificates fails.
fn self_signed_completion_server() -> String {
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

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut tls = ServerConnection::new(config).unwrap();
        tls.complete_io(&mut stream).ok();
        let mut conn = StreamOwned::new(tls, stream);
        // Read until the request headers end; the body is not needed to answer.
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            match conn.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            COMPLETION.len(),
            COMPLETION
        );
        let _ = conn.write_all(response.as_bytes());
        let _ = conn.flush();
    });
    format!("https://127.0.0.1:{port}")
}
