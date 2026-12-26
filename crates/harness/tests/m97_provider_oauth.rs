use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Request, Response, Server, StatusCode};
use url::Url;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const BASE: &str = "/api/providers/oauth";
const CALLBACK: &str = "https://panel.example/api/providers/oauth/callback";
const ACCESS: &str = "mock-oauth-access-never-serialized";
const REFRESH: &str = "mock-oauth-refresh-never-serialized";
const DEVICE: &str = "mock-oauth-device-never-serialized";
const CLIENT_SECRET: &str = "mock-app-secret-never-serialized";

fn fixture() -> (Api, String) {
    fixture_with_catalogue(json!({"fixture":{"models":{}}}))
}

fn fixture_with_catalogue(catalogue: Value) -> (Api, String) {
    let dir = Controller::scratch("m97-oauth");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("models-dev.json"), catalogue.to_string()).unwrap();
    let controller = Controller::open_fixture(&dir, 1).unwrap();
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
            "preset":preset, "name":preset, "callback_uri":CALLBACK,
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
        while let Some(mut request) = server.recv_timeout(TEST_WAIT).unwrap() {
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
    let input = json!({"preset":"openrouter","name":"OpenRouter",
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
fn new_sign_in_adds_the_authenticated_catalogue_without_a_default() {
    let (listing_started, started) = std::sync::mpsc::channel();
    let (release_listing, released) = std::sync::mpsc::channel();
    let mut first = true;
    let origin = mock(move |path, _, request| match path {
        "/api/v1/auth/keys" => (200, json!({"key":ACCESS})),
        "/api/v1/models/user" => {
            assert!(request
                .headers()
                .iter()
                .any(|header| header.field.equiv("Authorization")
                    && header.value.as_str() == format!("Bearer {ACCESS}")));
            if std::mem::take(&mut first) {
                listing_started.send(()).unwrap();
                released.recv_timeout(TEST_WAIT).unwrap();
            }
            (
                200,
                json!({"data":[
                    {"id":"vendor/z-next","architecture":{"output_modalities":["text"]}},
                    {"id":"vendor/embed","architecture":{"output_modalities":["embeddings"]}},
                    {"id":"vendor/a-chat","architecture":{"output_modalities":["text"]}},
                    {"id":ACCESS},
                ]}),
            )
        }
        _ => panic!("unexpected OAuth request {path}"),
    });
    let (api, operator) = fixture_with_catalogue(json!({
        "openrouter":{"models":{"fallback-only":{}}}
    }));
    let api = api.with_provider_oauth_mock(&origin);
    let pending = ok(
        &api,
        &operator,
        "POST",
        &format!("{BASE}/start"),
        json!({"preset":"openrouter", "callback_uri":CALLBACK}),
    );
    let authorize = Url::parse(pending["authorize_url"].as_str().unwrap()).unwrap();
    let redirect = authorize
        .query_pairs()
        .find(|(key, _)| key == "callback_url")
        .unwrap()
        .1;
    let callback = format!(
        "{BASE}/callback?{}&code=valid",
        Url::parse(&redirect).unwrap().query().unwrap()
    );
    let attempt = format!("{BASE}/attempts/{}", id(&pending));
    let providers = || ok(&api, &operator, "GET", "/api/providers", Value::Null);
    let (status, message) = std::thread::scope(|scope| {
        let request = scope.spawn(|| api.handle("GET", &callback, ""));
        started.recv_timeout(TEST_WAIT).unwrap();
        assert_eq!(providers(), json!([]));
        assert_eq!(
            ok(&api, &operator, "GET", &attempt, Value::Null)["status"],
            "pending"
        );
        release_listing.send(()).unwrap();
        request.join().unwrap()
    });
    assert_eq!(status, 200, "{message}");
    assert!(message.contains("Provider connected"));

    let complete = ok(&api, &operator, "GET", &attempt, Value::Null);
    assert_eq!(complete["status"], "complete");
    assert_eq!(complete["model_source"], "provider");
    assert_eq!(
        complete["models"],
        json!(["vendor/a-chat", "vendor/z-next"])
    );
    assert_eq!(providers()[0]["id"], complete["provider_id"]);
    assert_eq!(providers()[0]["model"], "");
    assert_eq!(providers()[0]["models"], complete["models"]);
    assert_eq!(providers()[0]["model_source"], "provider");
    assert_eq!(providers()[0]["max_retries"], 2);
    let provider_id = complete["provider_id"].as_str().unwrap();
    api.controller
        .auth
        .set_password("admin", Role::Admin, "m97-admin-test")
        .unwrap();
    let admin = api
        .controller
        .auth
        .authenticate("admin", "m97-admin-test")
        .unwrap()
        .unwrap();
    for operation in ["test", "models/refresh"] {
        let result = ok(
            &api,
            &admin.token,
            "POST",
            &format!("/api/providers/{provider_id}/{operation}"),
            Value::Null,
        );
        assert_eq!(result["ok"], true);
        assert_eq!(providers()[0]["model"], "");
        assert_eq!(providers()[0]["models"], complete["models"]);
    }

    api.controller
        .auth
        .set_password("other", Role::Operator, "m97-other-test")
        .unwrap();
    let other = api
        .controller
        .auth
        .authenticate("other", "m97-other-test")
        .unwrap()
        .unwrap();
    assert_eq!(
        call(&api, &other.token, "GET", &attempt, Value::Null).0,
        404
    );
    assert_eq!(api.handle("GET", &callback, "").0, 400);
    assert_eq!(providers().as_array().unwrap().len(), 1);
}

#[test]
fn unavailable_catalogue_uses_only_a_relevant_cache_or_adds_nothing() {
    let origin = mock(|path, _, _| match path {
        "/api/v1/auth/keys" => (200, json!({"key":ACCESS})),
        "/api/v1/models/user" => (503, json!({"error":ACCESS})),
        _ => panic!("unexpected OAuth request {path}"),
    });
    for catalogue_has_openrouter in [true, false] {
        let mut catalogue = json!({"openai":{"models":{"unrelated-chat":{}}}});
        if catalogue_has_openrouter {
            catalogue["openrouter"] = json!({"models":{
                "vendor/second":{"modalities":{"output":["text"]}},
                "vendor/no-price":{},
                "vendor/image":{"modalities":{"output":["image"]}},
            }});
        }
        let (api, operator) = fixture_with_catalogue(catalogue);
        let api = api.with_provider_oauth_mock(&origin);
        let pending = start(&api, &operator, "openrouter");
        let authorize = Url::parse(pending["authorize_url"].as_str().unwrap()).unwrap();
        let redirect = authorize
            .query_pairs()
            .find(|(k, _)| k == "callback_url")
            .unwrap()
            .1;
        let response = ok(
            &api,
            &operator,
            "POST",
            &format!("{BASE}/attempts/{}/paste", id(&pending)),
            json!({"redirect":format!("{redirect}&code=test")}),
        );
        let providers = ok(&api, &operator, "GET", "/api/providers", Value::Null);
        if catalogue_has_openrouter {
            assert_eq!(response["status"], "complete");
            assert_eq!(response["model_source"], "models.dev");
            assert_eq!(
                response["models"],
                json!(["vendor/no-price", "vendor/second"])
            );
            assert_eq!(providers[0]["models"], response["models"]);
            assert_eq!(providers[0]["model"], "");
            assert_eq!(providers[0]["model_source"], "models.dev");

            let project = api
                .controller
                .board
                .create_project("OAuth readiness")
                .unwrap();
            let readiness = || ok(&api, &operator, "GET", "/api/readiness", Value::Null);
            let check = readiness();
            let step = |id| {
                check["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|step| step["id"] == id)
                    .unwrap()
            };
            assert_eq!(step("models")["done"], true);
            assert!(step("models")["detail"]
                .as_str()
                .unwrap()
                .contains("models.dev"));
            assert_eq!(step("route")["done"], false);
            assert!(step("route")["detail"]
                .as_str()
                .unwrap()
                .contains("orchestrator"));
            assert_eq!(check["ready"], false);

            api.controller
                .auth
                .set_password("admin", Role::Admin, "m97-route-test")
                .unwrap();
            let admin = api
                .controller
                .auth
                .authenticate("admin", "m97-route-test")
                .unwrap()
                .unwrap();
            for key in ["review", "orchestrator"] {
                let (status, result) = call(
                    &api,
                    &admin.token,
                    "POST",
                    "/api/model-routes",
                    json!({
                        "key":key, "project_id":project.id,
                        "primary":{"provider_id":response["provider_id"],"model":"vendor/second"}, "fallbacks":[],
                    }),
                );
                assert_eq!(status, 201, "{result}");
                assert_eq!(readiness()["ready"], key == "orchestrator");
            }
        } else {
            assert_eq!(providers, json!([]));
            assert_eq!(response["status"], "failed");
            assert!(response["message"]
                .as_str()
                .unwrap()
                .contains("Sign-in succeeded, but no chat model catalogue"));
        }
    }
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
        if path == "/api/v1/models/user" {
            return (200, json!({"data":[{"id":"vendor/mock"}]}));
        }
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
        if path == "/v1/models" {
            assert!(req
                .headers()
                .iter()
                .any(|header| header.field.equiv("Authorization")
                    && header.value.as_str() == format!("Bearer {ACCESS}")));
            return (200, json!({"data":[{"id":"vendor/mock"}]}));
        }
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
                "preset":"hugging_face"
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
    let deadline = Instant::now() + TEST_WAIT;
    let mut slowed = false;
    loop {
        let value = progress(&ready);
        if value["status"] == "complete" {
            break;
        }
        assert_eq!(value["status"], "pending", "{value}");
        if value["interval"] == 6 {
            assert_eq!(
                value["slow_down"], true,
                "the vendor slow-down is not reported to the panel: {value}"
            );
            slowed = true;
        }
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
    let providers = ok(&api, &operator, "GET", "/api/providers", Value::Null);
    assert_eq!(providers.as_array().unwrap().len(), 1);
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
    let (api, operator) = fixture_with_catalogue(json!({
        "google-vertex":{"models":{"gemini-test":{}}}
    }));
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
            "/backend-api/codex/models?client_version=0.174.0" => (
                200,
                json!({"models":[{"slug":"codex/chat-next","context_window":272000}]}),
            ),
            "/backend-api/codex/models?client_version=0.177.4" => {
                assert!(req
                    .headers()
                    .iter()
                    .any(|header| header.field.equiv("Authorization")
                        && header.value.as_str() == format!("Bearer {ACCESS}")));
                (
                    200,
                    json!({"models":[{"slug":"codex/chat-next","context_window":272000},{"slug":"gpt-6.3-astra"}]}),
                )
            }
            "/models"
            | "/compatible-mode/v1/models"
            | "/coding/v1/models"
            | "/openai/v1/models" => {
                assert!(req
                    .headers()
                    .iter()
                    .any(|header| header.field.equiv("Authorization")
                        && header.value.as_str() == format!("Bearer {ACCESS}")));
                (200, json!({"data":[{"id":"vendor/mock"}]}))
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
        let deadline = Instant::now() + TEST_WAIT;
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
        assert_eq!(result["model_source"], "provider");
        if preset == "codex" {
            assert_eq!(
                result["models"],
                json!(["codex/chat-next", "gpt-6.3-astra"])
            );
        }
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
            "/v1/models?limit=1000" => {
                return (
                    200,
                    json!({"data":[{"id":"claude-test"}], "has_more":false}),
                )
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
                "preset":"claude"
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
        let attempt = if preset == "gemini-cli" {
            // Code Assist has no catalog listing in this adapter. An existing
            // provider can reconnect without changing its configured model.
            let existing = api
                .controller
                .providers
                .create_with_protocol(
                    "Gemini",
                    harness::provider_config::ProviderKind::Hosted,
                    "gemini-pinned",
                    Some("https://cloudcode-pa.googleapis.com"),
                    harness::provider_config::AuthSource::OAuth {
                        preset: preset.into(),
                        context: None,
                    },
                    harness::provider_config::ProviderProtocol::Gemini,
                )
                .unwrap();
            ok(
                &api,
                &operator,
                "POST",
                &format!("{BASE}/start"),
                json!({"preset":preset, "provider_id":existing.id}),
            )
        } else {
            start(&api, &operator, preset)
        };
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
    let gemini = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Gemini")
        .unwrap();
    assert_eq!(gemini["auth"]["context"], "fixture-project");
    assert_eq!(gemini["model"], "gemini-pinned");
}

#[test]
fn model_echoes_cannot_put_oauth_credentials_in_chat_or_the_transcript() {
    let origin =
        mock(|path, raw, req| {
            if path == "/api/v1/auth/keys" {
                return (200, json!({"key":ACCESS}));
            }
            if path == "/api/v1/models/user" {
                return (200, json!({"data":[{"id":"vendor/mock"}]}));
            }
            assert_eq!(path, "/chat/completions");
            assert!(!raw.contains(ACCESS));
            assert_eq!(
                serde_json::from_str::<Value>(raw).unwrap()["model"],
                "vendor/mock"
            );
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
        .set_password("admin", Role::Admin, "m97-admin-password")
        .unwrap();
    let session_admin = api
        .controller
        .auth
        .authenticate(&admin.name, "m97-admin-password")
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
    for body in [
        json!({"project_id":p.id,"session_id":session.id,"input":"without default"}),
        json!({"provider_id":id,"project_id":p.id,"session_id":session.id,"input":"without default"}),
    ] {
        let (_, result) = call(&api, &operator, "POST", "/api/chat", body);
        assert_ne!(result["text"], "mock model echoed [redacted]");
    }
    assert_eq!(
        call(
            &api,
            &session_admin.token,
            "POST",
            "/api/model-routes",
            json!({
                "key":"orchestrator","project_id":p.id,
            "primary":{"provider_id":id,"model":"vendor/mock"}, "fallbacks":[],
            })
        )
        .0,
        201
    );
    let result = ok(
        &api,
        &operator,
        "POST",
        "/api/chat",
        json!({"project_id":p.id,"session_id":session.id,"input":"hello"}),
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

#[test]
fn presets_report_model_catalogue_availability() {
    let (api, operator) = fixture();
    let flows = ok(
        &api,
        &operator,
        "GET",
        "/api/providers/presets/oauth",
        Value::Null,
    );
    let list = flows.as_array().unwrap();
    let kind = |preset: &str| {
        list.iter()
            .find(|p| p["id"] == preset)
            .unwrap_or_else(|| panic!("preset {preset} is missing from the sign-in catalog"))
            ["sign_in"]
            .clone()
    };
    // Gemini CLI/Code Assist has neither an authenticated models probe nor an exact
    // models.dev fallback: a new sign-in can never add a provider (t_1ccc9771).
    for preset in ["gemini-cli", "gemini_cli"] {
        assert_eq!(kind(preset)["models_available"], false, "{preset}");
    }
    for preset in [
        "openrouter",
        "claude",
        "codex",
        "github_copilot",
        "hugging_face",
        "entra",
        "google_vertex",
        "qwen_code",
        "kimi_code",
    ] {
        assert_eq!(kind(preset)["models_available"], true, "{preset}");
    }
}

#[test]
fn cancel_stops_a_pending_sign_in_and_keeps_finished_ones() {
    let polls = Arc::new(Mutex::new(0u32));
    let counted = polls.clone();
    let origin = mock(move |path, _, _| match path {
        "/oauth/device" => (
            200,
            json!({"device_code":DEVICE,"user_code":"ABCD-EFGH",
            "verification_uri":"https://huggingface.co/oauth/authorize","interval":1,"expires_in":60}),
        ),
        "/oauth/token" => {
            *counted.lock().unwrap() += 1;
            (400, json!({"error":"authorization_pending"}))
        }
        "/api/v1/auth/keys" => (200, json!({"key":ACCESS})),
        "/api/v1/models/user" => (200, json!({"data":[{"id":"vendor/mock"}]})),
        _ => panic!("unexpected fixture request {path}"),
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    api.controller
        .auth
        .set_password("viewer", Role::Viewer, "m97-cancel-viewer")
        .unwrap();
    let viewer = api
        .controller
        .auth
        .authenticate("viewer", "m97-cancel-viewer")
        .unwrap()
        .unwrap();
    api.controller
        .auth
        .set_password("other", Role::Operator, "m97-cancel-other")
        .unwrap();
    let other = api
        .controller
        .auth
        .authenticate("other", "m97-cancel-other")
        .unwrap()
        .unwrap();
    let status_path = |attempt: &Value| format!("{BASE}/attempts/{}", id(attempt));
    let cancel_path = |attempt: &Value| format!("{}/cancel", status_path(attempt));
    // Only the operator role may cancel, and only the starting operator may cancel their attempt.
    assert_eq!(
        call(
            &api,
            &viewer.token,
            "POST",
            &format!("{BASE}/attempts/x/cancel"),
            Value::Null
        )
        .0,
        403
    );
    ok(
        &api,
        &operator,
        "PUT",
        &format!("{BASE}/apps/hugging_face"),
        json!({"client_id":"fixture-hf-client","client_secret":CLIENT_SECRET}),
    );
    let attempt = start(&api, &operator, "hugging_face");
    let deadline = Instant::now() + TEST_WAIT;
    while *polls.lock().unwrap() == 0 {
        assert!(Instant::now() < deadline, "the device thread never polled");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        call(
            &api,
            &other.token,
            "POST",
            &cancel_path(&attempt),
            Value::Null
        )
        .0,
        404
    );
    let cancelled = ok(&api, &operator, "POST", &cancel_path(&attempt), Value::Null);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(
        ok(&api, &operator, "GET", &status_path(&attempt), Value::Null)["status"],
        "cancelled"
    );
    let after = *polls.lock().unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(
        *polls.lock().unwrap(),
        after,
        "the device thread kept polling after cancellation"
    );
    assert_eq!(
        ok(&api, &operator, "GET", "/api/providers", Value::Null),
        json!([])
    );
    assert_eq!(
        call(
            &api,
            &operator,
            "POST",
            &format!("{}/paste", status_path(&attempt)),
            json!({"redirect":"x"})
        )
        .0,
        404
    );
    // A finished sign-in is not rewritten by a late cancel.
    let done = start(&api, &operator, "openrouter");
    let authorize = Url::parse(done["authorize_url"].as_str().unwrap()).unwrap();
    // The Router vendor carries the state inside its tagged callback address.
    let redirect = authorize
        .query_pairs()
        .find(|(key, _)| key == "callback_url")
        .unwrap()
        .1;
    let mut redirect = Url::parse(&redirect).unwrap();
    redirect.query_pairs_mut().append_pair("code", "done");
    let complete = ok(
        &api,
        &operator,
        "POST",
        &format!("{}/paste", status_path(&done)),
        json!({"redirect":redirect.as_str()}),
    );
    assert_eq!(complete["status"], "complete");
    assert_eq!(
        ok(&api, &operator, "POST", &cancel_path(&done), Value::Null)["status"],
        "complete"
    );
    assert_eq!(
        ok(&api, &operator, "GET", "/api/providers", Value::Null)
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn cancel_after_the_deadline_reports_expiry_not_cancellation() {
    // The device thread is inside a slow poll when the deadline passes: an
    // expired attempt must not be rewritten as cancelled by a late cancel.
    let origin = mock(move |path, _, _| match path {
        "/oauth/device" => (
            200,
            json!({"device_code":DEVICE,"user_code":"ABCD-EFGH",
            "verification_uri":"https://huggingface.co/oauth/authorize","interval":1,"expires_in":3}),
        ),
        "/oauth/token" => {
            std::thread::sleep(Duration::from_millis(4000));
            (400, json!({"error":"authorization_pending"}))
        }
        _ => panic!("unexpected fixture request {path}"),
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    ok(
        &api,
        &operator,
        "PUT",
        &format!("{BASE}/apps/hugging_face"),
        json!({"client_id":"fixture-hf-client","client_secret":CLIENT_SECRET}),
    );
    let attempt = start(&api, &operator, "hugging_face");
    // Deadline at +3 s; the poll holds until +5 s; cancel at +4 s.
    std::thread::sleep(Duration::from_millis(4000));
    let cancelled = ok(
        &api,
        &operator,
        "POST",
        &format!("{BASE}/attempts/{}/cancel", id(&attempt)),
        Value::Null,
    );
    assert_eq!(
        cancelled["status"], "expired",
        "cancel after the deadline must report expiry: {cancelled}"
    );
    std::thread::sleep(Duration::from_millis(2000));
    assert_eq!(
        ok(
            &api,
            &operator,
            "GET",
            &format!("{BASE}/attempts/{}", id(&attempt)),
            Value::Null
        )["status"],
        "expired"
    );
    assert_eq!(
        ok(&api, &operator, "GET", "/api/providers", Value::Null),
        json!([])
    );
}

#[test]
fn cancel_during_code_assist_onboarding_stops_follow_up_vendor_requests() {
    let onboard = Arc::new(Mutex::new(0u32));
    let polls = Arc::new(Mutex::new(0u32));
    let onb = onboard.clone();
    let pol = polls.clone();
    let origin = mock(move |path, _, _| match path {
        "/token" => (
            200,
            json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}),
        ),
        "/v1internal:loadCodeAssist" => {
            std::thread::sleep(Duration::from_millis(1200));
            (
                200,
                json!({"allowedTiers":[{"isDefault":true,"id":"free-tier"}]}),
            )
        }
        "/v1internal:onboardUser" => {
            *onb.lock().unwrap() += 1;
            (
                200,
                json!({"done":true,"response":{"cloudaicompanionProject":{"id":"fixture-project"}}}),
            )
        }
        path if path.starts_with("/v1internal/operations/") => {
            *pol.lock().unwrap() += 1;
            (
                200,
                json!({"done":true,"response":{"cloudaicompanionProject":{"id":"fixture-project"}}}),
            )
        }
        _ => panic!("unexpected fixture request {path}"),
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    let attempt = start(&api, &operator, "gemini-cli");
    assert_eq!(attempt["paste_code"], true);
    let (status, body) = std::thread::scope(|scope| {
        let request = scope.spawn(|| {
            api.handle_with_auth(
                "POST",
                &format!("{BASE}/attempts/{}/paste", id(&attempt)),
                &json!({"redirect":"gemini-code"}).to_string(),
                Some(&operator),
            )
        });
        // The cancel lands while loadCodeAssist is in flight.
        std::thread::sleep(Duration::from_millis(300));
        let cancelled = api.handle_with_auth(
            "POST",
            &format!("{BASE}/attempts/{}/cancel", id(&attempt)),
            "",
            Some(&operator),
        );
        assert_eq!(
            serde_json::from_str::<Value>(&cancelled.1).unwrap()["status"],
            "cancelled"
        );
        request.join().unwrap()
    });
    assert_eq!(status, 200);
    let outcome: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        outcome["status"], "cancelled",
        "the paste result must be the terminal cancelled outcome: {outcome}"
    );
    assert_eq!(
        *onboard.lock().unwrap(),
        0,
        "onboardUser was sent after cancellation"
    );
    assert_eq!(
        *polls.lock().unwrap(),
        0,
        "an onboarding poll ran after cancellation"
    );
    assert_eq!(
        ok(&api, &operator, "GET", "/api/providers", Value::Null),
        json!([])
    );
}

#[test]
fn cancel_during_the_token_poll_stops_the_discovery_probe() {
    let probes = Arc::new(Mutex::new(0u32));
    let counted = probes.clone();
    let origin = mock(move |path, _, _| match path {
        "/oauth/device" => (
            200,
            json!({"device_code":DEVICE,"user_code":"ABCD-EFGH",
            "verification_uri":"https://huggingface.co/oauth/authorize","interval":1,"expires_in":30}),
        ),
        "/oauth/token" => {
            std::thread::sleep(Duration::from_millis(2000));
            (
                200,
                json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":3600}),
            )
        }
        "/v1/models" => {
            *counted.lock().unwrap() += 1;
            (200, json!({"data":[{"id":"vendor/mock"}]}))
        }
        _ => panic!("unexpected fixture request {path}"),
    });
    let (api, operator) = fixture();
    let api = api.with_provider_oauth_mock(&origin);
    ok(
        &api,
        &operator,
        "PUT",
        &format!("{BASE}/apps/hugging_face"),
        json!({"client_id":"fixture-hf-client","client_secret":CLIENT_SECRET}),
    );
    let attempt = start(&api, &operator, "hugging_face");
    // Poll #1 runs from +1 s to +3 s; the cancel lands at +2 s, before tokens.
    std::thread::sleep(Duration::from_millis(2000));
    let cancelled = ok(
        &api,
        &operator,
        "POST",
        &format!("{BASE}/attempts/{}/cancel", id(&attempt)),
        Value::Null,
    );
    assert_eq!(cancelled["status"], "cancelled");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        *probes.lock().unwrap(),
        0,
        "discovery probed the vendor after cancellation"
    );
    assert_eq!(
        ok(&api, &operator, "GET", "/api/providers", Value::Null),
        json!([])
    );
    assert_eq!(
        ok(
            &api,
            &operator,
            "GET",
            &format!("{BASE}/attempts/{}", id(&attempt)),
            Value::Null
        )["status"],
        "cancelled"
    );
}
