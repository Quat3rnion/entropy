use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Request, Response, Server, StatusCode};
use url::Url;

const BASE: &str = "/api/providers/oauth";
const CALLBACK: &str = "https://panel.example/api/providers/oauth/callback";
const ACCESS: &str = "mock-oauth-access-never-serialized";
const REFRESH: &str = "mock-oauth-refresh-never-serialized";
const DEVICE: &str = "mock-oauth-device-never-serialized";
const CLIENT_SECRET: &str = "mock-app-secret-never-serialized";

fn fixture() -> (Api, String) {
    let controller = Controller::open_fixture(&Controller::scratch("m97-oauth"), 1).unwrap();
    controller
        .auth
        .set_password("operator", Role::Operator, "m97-operator-test")
        .unwrap();
    let operator = controller
        .auth
        .authenticate("operator", "m97-operator-test")
        .unwrap()
        .unwrap();
    (Api::new(Arc::new(controller)), operator.token)
}

fn call(api: &Api, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let (status, text) = api.handle_with_auth(method, path, &body.to_string(), Some(token));
    for secret in [ACCESS, REFRESH, DEVICE, CLIENT_SECRET] {
        assert!(
            !text.contains(secret),
            "OAuth credential exposed by {method}"
        );
    }
    (status, serde_json::from_str(&text).unwrap())
}

fn ok(api: &Api, token: &str, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = call(api, token, method, path, body);
    assert_eq!(status, 200, "{method} {path}: {value}");
    value
}

fn start(api: &Api, token: &str, preset: &str) -> Value {
    ok(
        api,
        token,
        "POST",
        &format!("{BASE}/start"),
        json!({
            "preset":preset, "name":preset, "model":"model", "callback_uri":CALLBACK,
            "resource":"azure-resource", "project":"cloud-project",
        }),
    )
}

fn id(value: &Value) -> &str {
    value["id"].as_str().unwrap()
}

fn form(body: &str) -> Value {
    Value::Object(
        url::form_urlencoded::parse(body.as_bytes())
            .map(|(key, value)| (key.into_owned(), json!(value)))
            .collect(),
    )
}

fn mock(mut handler: impl FnMut(&str, &str, &Request) -> (u16, Value) + Send + 'static) -> String {
    let server = Server::http("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Some(mut request) = server.recv_timeout(Duration::from_secs(15)).unwrap() {
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let (status, response) = handler(request.url(), &body, &request);
            request
                .respond(
                    Response::from_string(response.to_string())
                        .with_status_code(StatusCode(status)),
                )
                .unwrap();
        }
    });
    origin
}

#[test]
fn only_an_operator_can_start_provider_sign_in() {
    let (api, operator) = fixture();
    api.controller
        .auth
        .set_password("owner", Role::Owner, "m97-owner-test")
        .unwrap();
    api.controller.auth.set_required(true).unwrap();
    api.controller
        .auth
        .set_password("viewer", Role::Viewer, "m97-viewer-test")
        .unwrap();
    let viewer = api
        .controller
        .auth
        .authenticate("viewer", "m97-viewer-test")
        .unwrap()
        .unwrap();
    let path = "/api/providers/oauth/start";
    let input = json!({"preset":"openrouter","name":"OpenRouter","model":"openrouter/auto",
        "callback_uri":"https://panel.example/api/providers/oauth/callback"})
    .to_string();
    assert_eq!(api.handle("POST", path, &input).0, 401);
    assert_eq!(
        api.handle_with_auth("POST", path, &input, Some(&viewer.token))
            .0,
        403
    );
    let (status, response) = api.handle_with_auth("POST", path, &input, Some(&operator));
    assert_eq!(status, 200, "{response}");
    let flow: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(flow["status"], "pending");
    assert_eq!(flow["method"], "pkce");
    assert!(!response.contains("code_verifier"));
}

#[test]
fn pkce_callback_and_paste_check_state_and_consume_the_attempt_once() {
    let challenges = Arc::new(Mutex::new(
        std::collections::HashMap::<String, String>::new(),
    ));
    let check = challenges.clone();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let count = calls.clone();
    let origin = mock(move |path, body, _| {
        assert_eq!(path, "/api/v1/auth/keys");
        let value: Value = serde_json::from_str(body).unwrap();
        let code = value["code"].as_str().unwrap();
        let verifier = value["code_verifier"].as_str().unwrap();
        assert!((43..=128).contains(&verifier.len()));
        assert_eq!(value["code_challenge_method"], "S256");
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)),
            check.lock().unwrap()[code]
        );
        count.lock().unwrap().push(code.to_string());
        (200, json!({"key":ACCESS}))
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    for code in ["direct-callback", "pasted-redirect"] {
        let status = start(&api, &operator, "openrouter");
        let url = Url::parse(status["authorize_url"].as_str().unwrap()).unwrap();
        let query = url
            .query_pairs()
            .into_owned()
            .collect::<std::collections::HashMap<_, _>>();
        assert!(!query.contains_key("code_verifier"));
        assert_eq!(query["code_challenge_method"], "S256");
        challenges
            .lock()
            .unwrap()
            .insert(code.into(), query["code_challenge"].clone());
        let mut redirect = Url::parse(&query["callback_url"]).unwrap();
        redirect.query_pairs_mut().append_pair("code", code);
        let route = format!("{BASE}/callback?{}", redirect.query().unwrap());
        let attempt = format!("{BASE}/attempts/{}", id(&status));
        assert_eq!(
            api.handle(
                "GET",
                &format!("{BASE}/callback?state=mismatch&code={code}"),
                ""
            )
            .0,
            400
        );
        assert_eq!(
            call(
                &api,
                &operator,
                "POST",
                &format!("{attempt}/paste"),
                json!({"redirect": format!("{CALLBACK}?state=wrong&code={code}")})
            )
            .0,
            400
        );
        if code == "direct-callback" {
            // Third-party redirect carries no panel cookie.
            let (status, text) = api.handle("GET", &route, "");
            assert_eq!(status, 200, "{text}");
            assert!(!text.contains(ACCESS));
        } else {
            let outcome = ok(
                &api,
                &operator,
                "POST",
                &format!("{attempt}/paste"),
                json!({"redirect":redirect.as_str()}),
            );
            assert_eq!(outcome["status"], "complete");
        }
        assert_eq!(api.handle("GET", &route, "").0, 400);
        assert_eq!(
            call(
                &api,
                &operator,
                "POST",
                &format!("{attempt}/paste"),
                json!({"redirect":redirect.as_str()})
            )
            .0,
            404
        );
        assert_eq!(
            ok(&api, &operator, "GET", &attempt, Value::Null)["status"],
            "complete"
        );
    }
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        ["direct-callback", "pasted-redirect"]
    );
    let providers = ok(&api, &operator, "GET", "/api/providers", Value::Null);
    assert_eq!(
        providers[0]["auth"],
        json!({"type":"oauth","preset":"openrouter"})
    );
    assert!(!providers.to_string().contains("ciphertext"));
}

#[test]
fn device_poll_honors_pending_slow_down_expiry_and_denial() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let capture = events.clone();
    let mut issued = 0;
    let mut polls = 0;
    let origin = mock(move |path, raw, req| {
        let data = form(raw);
        assert_eq!(data["client_id"], "fixture-hf-client");
        assert!(req
            .headers()
            .iter()
            .any(|h| h.field.equiv("Authorization") && h.value.as_str().starts_with("Basic ")));
        match path {
            "/oauth/device" => {
                issued += 1;
                assert_eq!(data["scope"], "inference-api");
                (
                    200,
                    json!({"device_code":format!("{DEVICE}-{issued}"),"user_code":"ABCD-EFGH",
                    "verification_uri":"https://huggingface.co/oauth/authorize", "interval":1,
                    "expires_in": if issued == 3 { 2 } else { 15 }}),
                )
            }
            "/oauth/token" => {
                assert_eq!(
                    data["grant_type"],
                    "urn:ietf:params:oauth:grant-type:device_code"
                );
                let device = data["device_code"].as_str().unwrap();
                if device.ends_with("-2") {
                    return (
                        400,
                        json!({"error":"access_denied","error_description":REFRESH}),
                    );
                }
                if device.ends_with("-3") {
                    return (400, json!({"error":"authorization_pending"}));
                }
                capture.lock().unwrap().push(Instant::now());
                polls += 1;
                match polls {
                    1 => (400, json!({"error":"authorization_pending"})),
                    2 => (400, json!({"error":"slow_down"})),
                    _ => (
                        200,
                        json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}),
                    ),
                }
            }
            _ => panic!("unexpected fixture request"),
        }
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    assert_eq!(
        call(
            &api,
            &operator,
            "POST",
            &format!("{BASE}/start"),
            json!({
                "preset":"hugging_face","model":"m"
            })
        )
        .1["error"],
        "Register an OAuth app first."
    );
    ok(
        &api,
        &operator,
        "PUT",
        &format!("{BASE}/apps/hugging_face"),
        json!({
            "client_id":"fixture-hf-client","client_secret":CLIENT_SECRET
        }),
    );
    let ready = start(&api, &operator, "hugging_face");
    let denied = start(&api, &operator, "hugging_face");
    let expired = start(&api, &operator, "hugging_face");
    assert_eq!(ready["user_code"], "ABCD-EFGH");
    assert_eq!(
        ready["verification_url"],
        "https://huggingface.co/oauth/authorize"
    );
    let progress = |value: &Value| {
        ok(
            &api,
            &operator,
            "GET",
            &format!("{BASE}/attempts/{}", id(value)),
            Value::Null,
        )
    };
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut slowed = false;
    loop {
        let value = progress(&ready);
        if value["status"] == "complete" {
            break;
        }
        assert_eq!(value["status"], "pending", "{value}");
        slowed |= value["interval"] == 6;
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(slowed);
    let times = events.lock().unwrap();
    assert_eq!(times.len(), 3);
    assert!(times[1].duration_since(times[0]) >= Duration::from_secs(1));
    assert!(times[2].duration_since(times[1]) >= Duration::from_secs(6));
    assert_eq!(progress(&denied)["status"], "denied");
    assert_eq!(progress(&expired)["status"], "expired");
}

#[test]
fn refresh_is_single_flight_and_failure_expires_the_sign_in_without_fallback() {
    let refreshed = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded = refreshed.clone();
    let origin = mock(move |path, raw, _| {
        let value = form(raw);
        if path == "/revoke" {
            assert_eq!(value, json!({"token":format!("{REFRESH}-good")}));
            return (200, Value::Null);
        }
        assert_eq!(value["client_id"], "fixture-vertex-client");
        assert_eq!(value["client_secret"], CLIENT_SECRET);
        match (path, value["grant_type"].as_str()) {
            ("/token", Some("authorization_code")) => {
                assert_eq!(value["redirect_uri"], CALLBACK);
                let code = value["code"].as_str().unwrap();
                (
                    200,
                    json!({"access_token":ACCESS,"refresh_token":format!("{REFRESH}-{code}"),"expires_in":30}),
                )
            }
            ("/token", Some("refresh_token")) => {
                let grant = value["refresh_token"].as_str().unwrap();
                recorded.lock().unwrap().push(grant.into());
                if grant.ends_with("-bad") {
                    (
                        400,
                        json!({"error":"invalid_grant","error_description":format!("{ACCESS} {REFRESH}")}),
                    )
                } else {
                    (
                        200,
                        json!({"access_token":format!("{ACCESS}-renewed"),"expires_in":3600}),
                    )
                }
            }
            _ => panic!("unexpected fixture request"),
        }
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    ok(
        &api,
        &operator,
        "PUT",
        &format!("{BASE}/apps/google_vertex"),
        json!({"client_id":"fixture-vertex-client","client_secret":CLIENT_SECRET,"redirect_uri":CALLBACK}),
    );
    let connect = |code: &str| -> String {
        let started = start(&api, &operator, "google_vertex");
        let authorize = Url::parse(started["authorize_url"].as_str().unwrap()).unwrap();
        let state = authorize
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1;
        let result = ok(
            &api,
            &operator,
            "POST",
            &format!("{BASE}/attempts/{}/paste", id(&started)),
            json!({"redirect":format!("{CALLBACK}?state={state}&code={code}")}),
        );
        result["provider_id"].as_str().unwrap().into()
    };
    let good = connect("good");
    let bad = connect("bad");
    let store = &api.controller.providers;
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                assert_eq!(
                    store.resolve_secret(&good).unwrap().unwrap(),
                    format!("{ACCESS}-renewed")
                )
            });
        }
    });
    assert_eq!(refreshed.lock().unwrap().len(), 1);
    let failure = store.resolve_secret(&bad).unwrap_err().to_string();
    assert!(
        failure.contains("Sign-in expired")
            && !failure.contains(ACCESS)
            && !failure.contains(REFRESH)
    );
    assert!(store.resolve_secret(&bad).is_err());
    assert_eq!(refreshed.lock().unwrap().len(), 2);
    let state = ok(
        &api,
        &operator,
        "GET",
        &format!("/api/providers/{bad}/auth"),
        Value::Null,
    );
    assert_eq!(state["status"], "sign_in_expired");
    assert_eq!(
        ok(
            &api,
            &operator,
            "DELETE",
            &format!("/api/providers/{good}/oauth"),
            Value::Null
        ),
        json!({"signed_out":true,"vendor_revocation":"revoked"})
    );
    assert_eq!(
        ok(
            &api,
            &operator,
            "GET",
            &format!("/api/providers/{good}/auth"),
            Value::Null
        )["status"],
        "signed_out"
    );
    assert!(store.resolve_secret(&good).is_err());
}

#[test]
fn cli_device_specs_use_the_vendors_current_grants() {
    let mut token_exchanges = 0;
    let origin = mock(move |path, raw, req| {
        let device_response = |url| {
            json!({
                "device_code":DEVICE,"user_code":"TEST-CODE","verification_uri":url,"interval":1,"expires_in":30
            })
        };
        let body: Value = if raw.starts_with('{') {
            serde_json::from_str(raw).unwrap()
        } else {
            form(raw)
        };
        match path {
            "/api/accounts/deviceauth/usercode" => {
                assert_eq!(body, json!({"client_id":"app_EMoamEEZ73f0CkXaXp7hrann"}));
                (
                    200,
                    json!({"device_auth_id":DEVICE,"user_code":"CODE-X","interval":"1"}),
                )
            }
            "/api/accounts/deviceauth/token" => {
                assert_eq!(body, json!({"device_auth_id":DEVICE,"user_code":"CODE-X"}));
                (
                    200,
                    json!({"authorization_code":"codex-fixture","code_verifier":"codex-fixture-verifier"}),
                )
            }
            "/oauth/token" => {
                assert_eq!(
                    body["redirect_uri"],
                    "https://auth.openai.com/deviceauth/callback"
                );
                assert_eq!(body["code_verifier"], "codex-fixture-verifier");
                (
                    200,
                    json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}),
                )
            }
            "/login/device/code" => {
                assert_eq!(
                    body,
                    json!({"client_id":"Iv1.b507a08c87ecfe98","scope":"read:user"})
                );
                (200, device_response("https://github.com/login/device"))
            }
            "/login/oauth/access_token" => {
                assert_eq!(body["device_code"], DEVICE);
                (200, json!({"access_token":REFRESH}))
            }
            "/copilot_internal/v2/token" => {
                assert!(req
                    .headers()
                    .iter()
                    .any(|header| header.field.equiv("Authorization")
                        && header.value.as_str() == format!("Bearer {REFRESH}")));
                token_exchanges += 1;
                let expires = if token_exchanges == 1 { 30 } else { 3600 };
                (
                    200,
                    json!({"token":ACCESS,"expires_at":chrono::Utc::now().timestamp()+expires}),
                )
            }
            "/api/oauth/device/code" => {
                assert_eq!(
                    body,
                    json!({"client_id":"qwen-code-cli","scope":"model:invoke profile:read"})
                );
                (200, device_response("https://chat.qwen.ai/authorize"))
            }
            "/api/oauth/device_authorization" => {
                assert_eq!(
                    body,
                    json!({"client_id":"17e5f671-d194-4dfb-9706-5516cb48c098"})
                );
                assert!(req
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("X-Msh-Device-Id")));
                (200, device_response("https://www.kimi.com"))
            }
            "/api/oauth/token" => {
                assert_eq!(
                    body["grant_type"],
                    "urn:ietf:params:oauth:grant-type:device_code"
                );
                assert_eq!(body["device_code"], DEVICE);
                (
                    200,
                    json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}),
                )
            }
            "/api/oauth/revoke" => {
                assert_eq!(
                    body,
                    json!({"client_id":"qwen-code-cli","token":REFRESH,"token_type_hint":"refresh_token"})
                );
                (200, Value::Null)
            }
            "/11111111-2222-3333-4444-555555555555/oauth2/v2.0/devicecode" => {
                assert_eq!(
                    body,
                    json!({"client_id":"entra-app","scope":"https://cognitiveservices.azure.com/.default offline_access"})
                );
                (
                    200,
                    device_response("https://www.microsoft.com/devicelogin"),
                )
            }
            "/11111111-2222-3333-4444-555555555555/oauth2/v2.0/token" => {
                assert_eq!(body["device_code"], DEVICE);
                (
                    200,
                    json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}),
                )
            }
            _ => panic!("Unexpected OAuth spec request"),
        }
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    ok(
        &api,
        &operator,
        "PUT",
        &format!("{BASE}/apps/entra"),
        json!({
            "client_id":"entra-app","tenant":"11111111-2222-3333-4444-555555555555"
        }),
    );
    let attempts: Vec<_> = ["codex", "github_copilot", "qwen_code", "kimi_code", "entra"]
        .into_iter()
        .map(|preset| (preset, start(&api, &operator, preset)))
        .collect();
    for (preset, attempt) in attempts {
        let path = format!("{BASE}/attempts/{}", id(&attempt));
        let deadline = Instant::now() + Duration::from_secs(8);
        let result = loop {
            let result = ok(&api, &operator, "GET", &path, Value::Null);
            if result["status"] == "complete" {
                break result;
            }
            assert_eq!(result["status"], "pending", "{preset}: {result}");
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(50));
        };
        let provider = result["provider_id"].as_str().unwrap();
        assert_eq!(
            api.controller
                .providers
                .resolve_secret(provider)
                .unwrap()
                .as_deref(),
            Some(ACCESS)
        );
        if preset == "qwen_code" {
            assert_eq!(
                ok(
                    &api,
                    &operator,
                    "DELETE",
                    &format!("/api/providers/{provider}/oauth"),
                    Value::Null
                )["vendor_revocation"],
                "revoked"
            );
        }
    }
}

#[test]
fn vendor_paste_flows_use_fixed_redirects_and_gemini_onboards() {
    let origin = mock(move |path, raw, _| {
        match path {
            "/token" => {
                let body = form(raw);
                assert_eq!(
                    body["client_id"],
                    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com"
                );
                assert_eq!(
                    body["redirect_uri"],
                    "https://codeassist.google.com/authcode"
                );
                assert_eq!(body["code"], "gemini-code");
                assert!(body["code_verifier"].as_str().unwrap().len() >= 43);
            }
            "/v1/oauth/token" => {
                let body: Value = serde_json::from_str(raw).unwrap();
                assert_eq!(body["client_id"], "9d1c250a-e61b-44d9-88ed-5944d1962f5e");
                assert_eq!(
                    body["redirect_uri"],
                    "https://platform.claude.com/oauth/code/callback"
                );
                assert_eq!(body["code"], "claude-code");
                assert!(body["state"].as_str().unwrap().len() >= 43);
            }
            "/v1internal:loadCodeAssist" => {
                return (
                    200,
                    json!({"allowedTiers":[{"isDefault":true,"id":"free-tier"}]}),
                )
            }
            "/v1internal:onboardUser" => {
                let body: Value = serde_json::from_str(raw).unwrap();
                assert_eq!(body["tierId"], "free-tier");
                assert!(body.get("cloudaicompanionProject").is_none());
                return (
                    200,
                    json!({"done":true,"response":{"cloudaicompanionProject":{"id":"fixture-project"}}}),
                );
            }
            _ => panic!("Unexpected vendor paste request"),
        }
        (
            200,
            json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}),
        )
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    assert_eq!(
        call(
            &api,
            &operator,
            "POST",
            &format!("{BASE}/start"),
            json!({
                "preset":"claude","model":"mock-model"
            })
        )
        .0,
        400
    );
    ok(
        &api,
        &operator,
        "PUT",
        &format!("{BASE}/settings/claude"),
        json!({"enabled":true}),
    );
    for preset in ["gemini-cli", "claude"] {
        let attempt = start(&api, &operator, preset);
        assert_eq!(attempt["paste_code"], true);
        let authorize = Url::parse(attempt["authorize_url"].as_str().unwrap()).unwrap();
        let code = if preset == "claude" {
            let state = authorize
                .query_pairs()
                .find(|(key, _)| key == "state")
                .unwrap()
                .1;
            format!("claude-code#{state}")
        } else {
            "gemini-code".into()
        };
        let result = ok(
            &api,
            &operator,
            "POST",
            &format!("{BASE}/attempts/{}/paste", id(&attempt)),
            json!({"redirect":code}),
        );
        assert_eq!(result["status"], "complete", "{result}");
    }
    let list = ok(&api, &operator, "GET", "/api/providers", Value::Null);
    assert_eq!(list[1]["auth"]["context"], "fixture-project");
}

#[test]
fn model_echoes_cannot_put_oauth_credentials_in_chat_or_the_transcript() {
    let origin =
        mock(|path, raw, req| {
            if path == "/api/v1/auth/keys" {
                return (200, json!({"key":ACCESS}));
            }
            assert_eq!(path, "/chat/completions");
            assert!(!raw.contains(ACCESS));
            assert!(req.headers().iter().any(|h| h.field.equiv("Authorization")
                && h.value.as_str() == format!("Bearer {ACCESS}")));
            (
                200,
                json!({"choices":[{"message":{"content":format!("mock model echoed {ACCESS}")}}]}),
            )
        });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    let p = api
        .controller
        .board
        .create_project("mock OAuth chat")
        .unwrap();
    let session = api
        .controller
        .sessions
        .create("orchestrator", &p.id, "mock OAuth chat")
        .unwrap();
    let oauth = start(&api, &operator, "openrouter");
    let auth = Url::parse(oauth["authorize_url"].as_str().unwrap()).unwrap();
    let mut callback = Url::parse(
        &auth
            .query_pairs()
            .find(|(key, _)| key == "callback_url")
            .unwrap()
            .1,
    )
    .unwrap();
    callback.query_pairs_mut().append_pair("code", "mock-auth");
    let result = ok(
        &api,
        &operator,
        "POST",
        &format!("{BASE}/attempts/{}/paste", id(&oauth)),
        json!({"redirect":callback.as_str()}),
    );
    let id = result["provider_id"].as_str().unwrap();
    // Test-only local model destination. The public API must reject it.
    let mut provider = api.controller.providers.get(id).unwrap().unwrap();
    provider.endpoint = Some(origin);
    let admin = api
        .controller
        .auth
        .set_password("admin", Role::Admin, "m97-admin")
        .unwrap();
    let session_admin = api
        .controller
        .auth
        .authenticate(&admin.name, "m97-admin")
        .unwrap()
        .unwrap();
    let mut spoofed = json!(api.controller.providers.get(id).unwrap().unwrap());
    spoofed["kind"] = json!("local");
    assert_eq!(
        call(
            &api,
            &session_admin.token,
            "PUT",
            &format!("/api/providers/{id}"),
            spoofed,
        )
        .0,
        400
    );
    assert_eq!(
        call(
            &api,
            &session_admin.token,
            "PUT",
            &format!("/api/providers/{id}"),
            json!(provider)
        )
        .0,
        400
    );
    api.controller.providers.upsert(&provider).unwrap();
    let result = ok(
        &api,
        &operator,
        "POST",
        "/api/chat",
        json!({"provider_id":id,"project_id":p.id,"session_id":session.id,"input":"hello"}),
    );
    assert_eq!(result["text"], "mock model echoed [redacted]");
    let transcript = ok(
        &api,
        &operator,
        "GET",
        &format!("/api/sessions/{}/transcript", session.id),
        Value::Null,
    );
    assert!(transcript
        .to_string()
        .contains("mock model echoed [redacted]"));
    for file in ["providers.db", "providers.db-wal"] {
        let contents = std::fs::read(api.controller.dir.join(file)).unwrap_or_default();
        assert!(!contents
            .windows(ACCESS.len())
            .any(|chunk| chunk == ACCESS.as_bytes()));
    }
}
