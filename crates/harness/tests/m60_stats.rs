//! Historical usage, model prices, and statistics API.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

// The test, not elapsed time before a request, owns the listener. On any
// exit wake the blocking receive and join before still-live work can escape.
struct MockServer {
    server: Arc<tiny_http::Server>,
    worker: Option<std::thread::JoinHandle<usize>>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl MockServer {
    fn new(
        expected: usize,
        mut respond: impl FnMut(usize, tiny_http::Request) + Send + 'static,
    ) -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let receiver = server.clone();
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quit = stopped.clone();
        let worker = std::thread::spawn(move || {
            let mut count = 0;
            while count < expected && !quit.load(std::sync::atomic::Ordering::Acquire) {
                match receiver
                    .recv_timeout(std::time::Duration::from_millis(100))
                    .unwrap()
                {
                    Some(request) => {
                        respond(count, request);
                        count += 1;
                    }
                    None => continue,
                }
            }
            count
        });
        Self {
            server,
            worker: Some(worker),
            stopped,
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}", self.server.server_addr())
    }

    fn finish(mut self, expected: usize) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Release);
        self.server.unblock();
        assert_eq!(self.worker.take().unwrap().join().unwrap(), expected);
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.stopped
                .store(true, std::sync::atomic::Ordering::Release);
            self.server.unblock();
            let _ = worker.join();
        }
    }
}

#[cfg(not(target_os = "android"))]
#[path = "support/surreal.rs"]
mod surreal;

struct State(
    PathBuf,
    #[cfg(not(target_os = "android"))] Option<surreal::Fixture>,
);

impl State {
    fn new() -> Self {
        Self::with_external(true)
    }

    fn with_external(external: bool) -> Self {
        let path = std::env::temp_dir().join(format!("m60-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("models-dev.json"),
            json!({"openai":{"name":"OpenAI","models":{"priced":{"cost":{
                "input":2,"output":10,"cache_read":0.5,"cache_write":3,
                "context_over_200k":{"input":4,"output":20},
                "tiers":[{"input":3,"output":15,"tier":{"type":"context","size":100000}}]
            },"limit":{"context":400000,"output":9000}},
            "capability:image_generate":{"cost":{"input":0,"output":0,"per_call":0.25}},
            "capability:image_edit":{"cost":{"input":0,"output":0}}
            }},"vendor":{
                "api":"https://api.vendor.example/v1","models":{"x":{"cost":{"input":7,"output":8}}}
            }})
            .to_string(),
        )
        .unwrap();
        #[cfg(not(target_os = "android"))]
        let fixture = external
            .then(|| surreal::Fixture::for_stats(&path))
            .flatten();
        #[cfg(target_os = "android")]
        let _ = external;
        Self(
            path,
            #[cfg(not(target_os = "android"))]
            fixture,
        )
    }

    fn api(&self) -> Api {
        Api::new(Arc::new(Controller::open_fixture(&self.0, 2).unwrap()))
    }
}

impl Drop for State {
    fn drop(&mut self) {
        #[cfg(not(target_os = "android"))]
        drop(self.1.take());
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn call(api: &Api, method: &str, path: &str, body: Value, status: u16) -> Value {
    let (code, text) = api.handle(method, path, &body.to_string());
    assert_eq!(code, status, "{method} {path}: {text}");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn historical_codex_api_equivalent_is_not_reported_spend() {
    assert_historical_codex_comparison(State::with_external(false));
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn historical_codex_api_equivalent_with_embedded_storage() {
    let state = State::with_external(false);
    std::fs::write(
        state.0.join("storage.toml"),
        "backend = 'surreal-embedded'\n",
    )
    .unwrap();
    assert_historical_codex_comparison(state);
}

fn assert_historical_codex_comparison(state: State) {
    use harness::usage::{UsageDetails, UsageRecord, UsageSample};

    let catalog_path = state.0.join("models-dev.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["openai"]["models"]["gpt-6.2-sol"] = json!({"cost": {
        "input":2,"output":10,"cache_read":0.1,"cache_write":2.5,
        "context_over_200k":{"input":4,"output":15,"cache_read":0.2,"cache_write":5},
        "tiers":[{"input":4,"output":15,"cache_read":0.2,"cache_write":5,
                  "tier":{"type":"context","size":272000}}]
    }});
    catalog["openai"]["models"]["gpt-5.3-codex"] =
        json!({"cost":{"input":1.75,"cache_read":0.175,"output":14}});
    catalog["openai"]["models"]["tiered"] = json!({"cost":{
        "input":1,"output":10,
        "tiers":[{"input":2,"output":20,"tier":{"type":"context","size":100000}}]
    }});
    catalog["openai"]["models"]["ambiguous"] = json!({"cost":{
        "input":1,"output":10,"context_over_200k":{"input":2,"output":20}
    }});
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    let api = state.api();
    let project = api
        .controller
        .board
        .create_project("Subscription")
        .unwrap()
        .id;
    let model = "gpt-6.2-sol";
    for (id, endpoint, auth) in [
        (
            "subscription",
            "https://chatgpt.com/backend-api/codex",
            json!({"type":"oauth","preset":"codex"}),
        ),
        (
            "compatible",
            "https://example.com/backend-api/codex",
            json!({"type":"oauth","preset":"codex"}),
        ),
        (
            "same-endpoint",
            "https://chatgpt.com/backend-api/codex",
            json!({"type":"none"}),
        ),
        (
            "openai-api",
            "https://api.openai.com/v1",
            json!({"type":"none"}),
        ),
    ] {
        api.controller
            .providers
            .upsert(
                &serde_json::from_value(json!({
                    "id":id,"name":id,"kind":"hosted","model":model,"protocol":"openai",
                    "endpoint":endpoint,"auth":auth,"enabled":true,
                }))
                .unwrap(),
            )
            .unwrap();
    }
    let codex = "subscription";
    for (id, provider, key, input, cache) in [
        ("short", codex, model, 262_000, 10_000),
        ("long", codex, model, 262_001, 10_000),
        ("legacy", codex, model, 272_000, 10_000),
        ("reported", codex, model, 1000, 0),
        ("gateway", "compatible", model, 1000, 0),
        ("not-oauth", "same-endpoint", model, 1000, 0),
        ("api", "openai-api", model, 1000, 0),
        ("alias", codex, "GPT-6.2-SOL", 1000, 0),
        ("estimate", codex, model, 1000, 0),
        ("aggregate", codex, model, 300_000, 0),
        ("failed", codex, model, 1000, 0),
        ("flat", codex, "gpt-5.3-codex", 1000, 0),
        ("tiered", codex, "tiered", 100_001, 0),
        ("ambiguous", codex, "ambiguous", 250_000, 0),
        ("unmeasured", codex, model, 0, 0),
    ] {
        let agent = match id {
            "short" | "long" => "worker",
            "flat" | "tiered" | "legacy" => id,
            _ => "other",
        };
        api.controller
            .usage
            .record_with_details(
                &UsageRecord {
                    id: if id == "legacy" {
                        "usage-legacy".into()
                    } else {
                        format!("request-{id}")
                    },
                    session_id: if id == "long" { "child" } else { id }.into(),
                    attempt_id: format!("chat-{id}"),
                    agent: agent.into(),
                    model: format!("{provider}:{key}"),
                    recorded_at: "2026-01-01T00:00:00Z".parse().unwrap(),
                    sample: UsageSample {
                        input_tokens: input,
                        output_tokens: 100,
                        cache_read_tokens: cache,
                        cache_write_tokens: if id == "legacy" { 5_000 } else { 0 },
                        cost: (id == "reported").then_some(0.25),
                        ..Default::default()
                    },
                },
                &UsageDetails {
                    project_id: (agent == "worker").then(|| project.clone()),
                    provider_id: Some(provider.into()),
                    model_id: Some(key.into()),
                    parent_session_id: (id == "long").then(|| "short".into()),
                    reasoning_tokens: 40,
                    estimated: id == "estimate",
                    requests: if id == "aggregate" { 2 } else { 1 },
                    errors: u64::from(id == "failed"),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    let assert_cost = |value: &Value, expected: f64| {
        assert!(
            (value.as_f64().expect("API-equivalent estimate") - expected).abs() < 1e-9,
            "{value}"
        );
    };
    // The first row is exactly 272K including cached tokens; the second is
    // one token over. Reasoning is already included in completion tokens.
    let expected = 1.577504;
    let flat = call(&api, "GET", "/api/usage?agent=flat", Value::Null, 200);
    assert_cost(&flat["api_equivalent_cost"], 0.00315);
    let tiered = call(&api, "GET", "/api/usage?agent=tiered", Value::Null, 200);
    assert_cost(&tiered["api_equivalent_cost"], 0.202002);
    let legacy = call(&api, "GET", "/api/usage?agent=legacy", Value::Null, 200);
    assert_cost(&legacy["api_equivalent_cost"], 0.5285);
    let all = expected + 0.5285 + 0.00315 + 0.202002;
    let stats = call(&api, "GET", "/api/stats?to=2026-01-02", Value::Null, 200);
    assert_cost(&stats["totals"]["api_equivalent_cost"], all);
    assert_cost(&stats["totals"]["cost"]["total"], 0.253);
    let model_stats = stats["by_model"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["provider_id"] == "subscription" && row["model_id"] == model)
        .unwrap();
    assert_cost(&model_stats["api_equivalent_cost"], expected + 0.5285);
    assert_eq!(model_stats["price_source"], "reported");
    assert_eq!(model_stats["cost"]["total"], 0.25);
    let provider_stats = stats["by_provider"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["provider_id"] == "subscription")
        .unwrap();
    assert_cost(&provider_stats["api_equivalent_cost"], all);
    for (key, id, value) in [
        ("by_project", "project_id", project.as_str()),
        ("by_agent", "agent", "worker"),
    ] {
        let rows = stats[key].as_array().unwrap();
        let row = rows.iter().find(|r| r[id] == value).unwrap();
        assert_cost(&row["api_equivalent_cost"], expected);
        assert!(row["cost"].is_null());
    }
    let no_estimate = stats["by_agent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agent"] == "other")
        .unwrap();
    assert_eq!(no_estimate.get("api_equivalent_cost"), Some(&Value::Null));
    for key in ["by_kind", "series", "heatmap"] {
        let row = stats[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["requests"].as_u64().unwrap() > 0)
            .unwrap();
        assert_cost(&row["api_equivalent_cost"], all);
    }
    let model_series = stats["series_by_model"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["model"] == format!("subscription:{model}"))
        .unwrap();
    let point = model_series["points"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["t"] == "2026-01-01T00:00:00Z")
        .unwrap();
    assert_cost(&point["api_equivalent_cost"], expected + 0.5285);
    assert_eq!(point["cost"], 0.25);

    for (path, amount) in [
        ("/api/usage", all),
        ("/api/usage?agent=worker", expected),
        ("/api/usage?session=short", expected),
    ] {
        let usage = call(&api, "GET", path, Value::Null, 200);
        assert_cost(&usage["api_equivalent_cost"], amount);
        assert!(usage["cost"].is_null());
    }
    let spending = call(
        &api,
        "GET",
        &format!("/api/projects/{project}/spending"),
        Value::Null,
        200,
    );
    assert_eq!(
        spending["spend"],
        json!({"known_usd":0.0,"priced_calls":0,"unpriced_calls":2})
    );
    assert_eq!(
        call(&api, "GET", "/api/usage?agent=other", Value::Null, 200)["api_equivalent_cost"],
        Value::Null
    );
    let export = call(&api, "GET", "/api/usage/export", Value::Null, 200);
    let short = export["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "request-short")
        .unwrap();
    assert!(short["sample"]["cost"].is_null());
}

#[test]
fn pricing_maps_host_and_operator_override_but_not_local() {
    let state = State::new();
    let api = state.api();
    let put = |id: &str, endpoint: &str, mapping: Value| {
        call(
            &api,
            "PUT",
            &format!("/api/providers/{id}"),
            json!({
                "id": id, "name": id, "endpoint": endpoint, "kind": "hosted",
                "model": "priced", "auth": {"type": "none"}, "enabled": true,
                "models_dev_provider": mapping
            }),
            200,
        );
    };
    let lookup = |id, model| {
        call(
            &api,
            "GET",
            &format!("/api/pricing/lookup?provider={id}&model={model}"),
            Value::Null,
            200,
        )
    };
    put("p", "https://api.openai.com/v1", Value::Null);
    put("local", "http://192.168.1.1", Value::Null);
    put("mapped", "https://gateway.example", json!("vendor"));
    put("vendor", "https://api.vendor.example", Value::Null);
    let price = lookup("p", "PRICED");
    assert_eq!(price["source"], "models.dev:openai/priced");
    assert_eq!(price["price"]["limit"]["context"], 400000);
    assert_eq!(
        price["price"]["context_over_200k"]["input"].as_f64(),
        Some(4.0)
    );
    assert_eq!(price["price"]["tiers"][0]["tier"]["size"], 100000);
    assert_eq!(lookup("mapped", "x")["source"], "models.dev:vendor/x");
    assert_eq!(lookup("vendor", "x")["source"], "models.dev:vendor/x");
    let image = lookup("p", "capability:image_generate");
    assert_eq!(
        image["source"],
        "models.dev:openai/capability:image_generate"
    );
    assert_eq!(image["price"]["per_call"], 0.25);
    assert_eq!(lookup("p", "capability:image_edit")["priced"], false);
    assert_eq!(lookup("local", "priced")["source"], "unknown");
    assert!(lookup("local", "priced")["price"].is_null());
    put("local", "http://192.168.1.1", json!("openai"));
    assert!(!lookup("local", "priced")["priced"].as_bool().unwrap());
    call(
        &api,
        "PUT",
        "/api/pricing/overrides",
        json!({
            "provider_id":"local","model_id":"priced","input":0,"output":0,"free":true
        }),
        200,
    );
    assert_eq!(lookup("local", "priced")["source"], "override");
    assert_eq!(lookup("local", "priced")["price"]["free"], true);
}

#[test]
fn stats_migrates_legacy_rows_and_filters_zero_filled_buckets() {
    let state = State::with_external(false);
    let project;
    let session;
    {
        let api = state.api();
        project = api.controller.board.create_project("Examples").unwrap().id;
        session = api
            .controller
            .sessions
            .create("global", &project, "chat")
            .unwrap()
            .id;
        call(
            &api,
            "PUT",
            "/api/providers/p",
            json!({
                "name":"OpenAI","kind":"hosted","model":"priced","protocol":"openai",
                "endpoint":"https://api.openai.com/v1","auth":{"type":"none"},"enabled":true
            }),
            200,
        );
    }
    let db = rusqlite::Connection::open(state.0.join("usage.db")).unwrap();
    db.execute_batch(
        "DROP TABLE usage_records;
         CREATE TABLE usage_records (
            id TEXT PRIMARY KEY, session_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
            agent TEXT NOT NULL, model TEXT NOT NULL, input_tokens INTEGER NOT NULL,
            output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL,
            cache_write_tokens INTEGER NOT NULL, cost REAL, latency_ms INTEGER NOT NULL,
            recorded_at TEXT NOT NULL);",
    )
    .unwrap();
    for (id, model, input, at) in [
        ("1", "OpenAI:priced", 90_000, "2026-01-01T01:01:00Z"),
        ("2", "OpenAI:priced", 201_000, "2026-01-01T02:01:00Z"),
        ("3", "OpenAI:missing", 10_000, "2026-01-01T03:01:00Z"),
    ] {
        db.execute("INSERT INTO usage_records VALUES (?1, ?2, ?1, 'orchestrator', ?3, ?4, 100, 20000, 100, NULL, 100, ?5)",
            rusqlite::params![id,session,model,input,at]).unwrap();
    }
    drop(db);
    let api = state.api();
    let route = "/api/stats?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z&bucket=day";
    let stats = call(&api, "GET", route, Value::Null, 200);
    assert_eq!(stats["totals"]["requests"], 3);
    assert_eq!(stats["totals"]["sessions"], 1);
    assert_eq!(stats["totals"]["active_days"], 1);
    assert_eq!(stats["totals"]["unpriced_requests"], 1);
    assert_eq!(stats["totals"]["priced_requests"], 2);
    assert_eq!(stats["by_model"][0]["model_id"], "priced");
    assert!((stats["totals"]["cost"]["total"].as_f64().unwrap() - 1.2182).abs() < 1e-9);
    assert!(stats["by_model"][1]["cost"]["total"].is_null());
    assert_eq!(stats["by_project"][0]["name"], "Examples");
    assert_eq!(stats["by_project"][0]["tokens"], 361600);
    assert_eq!(stats["series"][0]["requests"], 3);
    assert_eq!(stats["series"][1]["requests"], 0);
    assert_eq!(stats["heatmap"][1]["date"], "2026-01-02");
    assert_eq!(stats["heatmap"][1]["requests"], 0);
    for filters in [
        format!("&project={project}&kind=chat&provider=p&model=priced"),
        "&project=all&kind=chat&model=priced".into(),
    ] {
        let only = call(&api, "GET", &format!("{route}{filters}"), Value::Null, 200);
        assert_eq!(only["totals"]["requests"], 2);
    }
    assert_eq!(
        call(&api, "GET", &format!("{route}&kind=card"), Value::Null, 200)["totals"]["requests"],
        0
    );
    let narrow = call(
        &api,
        "GET",
        "/api/stats?from=2026-01-01T02:00:00Z&to=2026-01-01T02:59:00Z",
        Value::Null,
        200,
    );
    assert_eq!(narrow["totals"]["requests"], 1);
    assert_eq!(narrow["range"]["bucket"], "hour");
    for bad in [
        "from=yesterday",
        "from=2026-01-01&to=2025-01-01",
        "from=1990-01-01",
        "bucket=year",
        "kind=typo",
    ] {
        call(&api, "GET", &format!("/api/stats?{bad}"), Value::Null, 400);
    }
    let usage = call(&api, "GET", "/api/usage", Value::Null, 200);
    assert_eq!(usage["records"], 3);
    assert!(usage["cost"].is_null());
    let all = call(
        &api,
        "GET",
        "/api/stats?range=all&to=2026-03-01",
        Value::Null,
        200,
    );
    assert_eq!(all["totals"]["requests"], 3);
    assert_eq!(all["heatmap"].as_array().unwrap().len(), 365);
}

#[test]
fn pricing_mutations_require_admin_and_failed_refresh_preserves_cache() {
    use harness::auth::Role;
    let state = State::new();
    let mut controller = Controller::open_fixture(&state.0, 2).unwrap();
    let unavailable = MockServer::new(1, |_, request| {
        request.respond(tiny_http::Response::empty(503)).unwrap();
    });
    controller.pricing =
        harness::pricing::Pricing::open_with_url(&state.0, unavailable.endpoint()).unwrap();
    let api = Api::new(Arc::new(controller));
    api.controller
        .auth
        .set_password("owner", Role::Owner, "test-password")
        .unwrap();
    let roles = [("operator", Role::Operator), ("admin", Role::Admin)].map(|(name, role)| {
        api.controller
            .auth
            .set_password(name, role, "test-password")
            .unwrap();
        api.controller
            .auth
            .authenticate(name, "test-password")
            .unwrap()
            .unwrap()
            .token
    });
    api.controller.auth.set_required(true).unwrap();
    let [operator, admin] = roles;
    let original = std::fs::read(state.0.join("models-dev.json")).unwrap();
    let req =
        |token: &str, method, route, body| api.handle_with_auth(method, route, body, Some(token));
    assert_eq!(req(&operator, "GET", "/api/pricing", "").0, 200);
    for (method, route) in [
        ("POST", "/api/pricing/refresh"),
        ("PUT", "/api/pricing/overrides"),
        ("DELETE", "/api/pricing/overrides?provider=x&model=x"),
    ] {
        assert_eq!(req(&operator, method, route, "").0, 403);
    }
    assert_eq!(req(&admin, "POST", "/api/pricing/refresh", "").0, 202);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while api.controller.pricing.status().last_error.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "refresh never settled"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    unavailable.finish(1);
    let status = api.controller.pricing.status();
    assert_eq!(status.models_known, 2);
    assert!(status.fetched_at.is_some());
    assert_eq!(
        std::fs::read(state.0.join("models-dev.json")).unwrap(),
        original
    );
}

#[test]
fn chat_counts_streamed_reasoning_requests_errors_and_tools() {
    use harness::provider_config::{AuthSource, ProviderKind};
    use tiny_http::{Header, Response, StatusCode};
    let state = State::new();
    let api = state.api();
    let responder = MockServer::new(7, |n, mut req| {
        std::io::copy(req.as_reader(), &mut std::io::sink()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(25));
        if n >= 2 {
            req.respond(Response::from_string("temporary error").with_status_code(StatusCode(503)))
                .unwrap();
            return;
        }
        let delta = if n == 0 {
            json!({"tool_calls":[{"index":0,"id":"x","function":{"name":"does_not_exist","arguments":"{}"}}]})
        } else {
            json!({"reasoning_content":"reasoning","content":"finished"})
        };
        let first = json!({"choices":[{"delta":delta}]});
        let usage = json!({"choices":[],"usage":{"prompt_tokens":12,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens":5,"completion_tokens_details":{"reasoning_tokens":2}}});
        let sse = format!("data: {first}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
        req.respond(
            Response::from_string(sse)
                .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
        )
        .unwrap();
    });
    let project = api.controller.board.create_project("Chat test").unwrap();
    let session = api
        .controller
        .sessions
        .create("orchestrator", &project.id, "Chat")
        .unwrap();
    let mut provider = api
        .controller
        .providers
        .create(
            "Mock",
            ProviderKind::Local,
            "priced",
            Some(&responder.endpoint()),
            AuthSource::None,
        )
        .unwrap();
    // This test counts the retries of one failing turn, so the fixture
    // states the retry budget explicitly; an unset policy means one attempt.
    provider.max_retries = Some(4);
    api.controller.providers.upsert(&provider).unwrap();
    let turn = |text| {
        api.controller
            .chat(
                &project.id,
                Some(&session.id),
                text,
                Some(&provider.id),
                None,
            )
            .unwrap()
    };
    assert_eq!(turn("Please answer").text, "finished");
    assert!(turn("Please try again").error.is_some());
    responder.finish(7);
    let stats = call(
        &api,
        "GET",
        &format!(
            "/api/stats?project={}&kind=chat&provider={}&model=priced",
            project.id, provider.id
        ),
        Value::Null,
        200,
    );
    let totals = &stats["totals"];
    assert_eq!(totals["sessions"], 1);
    // The unsuccessful turn sends an initial request followed by four retries.
    assert_eq!(totals["requests"], 7);
    assert_eq!(totals["errors"], 5);
    assert_eq!(totals["reasoning"], 4);
    assert_eq!(totals["input"], 18);
    assert_eq!(totals["cache_read"], 6);
    assert_eq!(totals["output"], 10);
    assert!(totals["avg_ttft_ms"].as_f64().unwrap() >= 20.0);
    assert_eq!(totals["tool_calls"], 1);
    assert_eq!(totals["tool_errors"], 1);
    assert_eq!(
        stats["tools"],
        json!([{"tool":"does_not_exist","calls":1,"errors":1}])
    );
    assert_eq!(stats["by_model"][0]["label"], "Mock:priced");
}

#[test]
fn card_run_records_card_project_and_session() {
    let state = State::new();
    let api = state.api();
    let repo = harness::fixture::DisposableRepo::new("m60-card");
    let project = api.controller.board.create_project("Card test").unwrap();
    harness::git_projects::locate(
        &api.controller.board,
        &project.id,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let card = api
        .controller
        .board
        .create_card(&project.id, "Inspect project", "Inspect.", 3, &[])
        .unwrap();
    let policy = harness::card_run::CardRunPolicy {
        router_builder: Some(Box::new(|| {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(vec![harness::agent::ModelResponse::Text(
                    "done".into(),
                )]),
            )])
        })),
        ..Default::default()
    };
    harness::card_run::run_card(&api.controller, &card.id, &policy).unwrap();
    let stats = call(
        &api,
        "GET",
        &format!("/api/stats?project={}&kind=card", project.id),
        Value::Null,
        200,
    );
    assert_eq!(stats["totals"]["requests"], 1);
    assert_eq!(stats["totals"]["sessions"], 1);
    assert_eq!(stats["totals"]["cards"], 1);
    if state.0.join("usage.db").exists() {
        let db = rusqlite::Connection::open(state.0.join("usage.db")).unwrap();
        let card_id: String = db
            .query_row(
                "SELECT card_id FROM usage_records WHERE kind='card'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(card_id, card.id);
    } else {
        let sessions = api.controller.sessions.card_sessions(&card.id).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            api.controller
                .usage
                .summary_for_session(&sessions[0])
                .unwrap()
                .records,
            1
        );
    }
}

#[test]
fn scheduled_prompt_prefers_reported_cost_over_override() {
    use harness::provider_config::{AuthSource, ProviderKind};
    let state = State::new();
    let api = state.api();
    let responder = MockServer::new(1, |_, mut req| {
        std::io::copy(req.as_reader(), &mut std::io::sink()).unwrap();
        req.respond(tiny_http::Response::from_string(
            r#"{"choices":[{"message":{"content":"scheduled reply"}}],"usage":{"prompt_tokens":20,"completion_tokens":5,"cost":0.002}}"#,
        )).unwrap();
    });
    let project = api
        .controller
        .board
        .create_project("Scheduled test")
        .unwrap();
    let provider = api
        .controller
        .providers
        .create(
            "Mock",
            ProviderKind::Local,
            "priced",
            Some(&responder.endpoint()),
            AuthSource::None,
        )
        .unwrap();
    call(
        &api,
        "PUT",
        "/api/pricing/overrides",
        json!({
            "provider_id":provider.id,"model_id":"priced","input":0,"output":0,"free":true
        }),
        200,
    );
    let schedule = api
        .controller
        .schedules
        .create_prompt(
            &project.id,
            "Please answer on schedule",
            harness::scheduler::ScheduleKind::Interval { seconds: 60 },
            chrono::Utc::now(),
        )
        .unwrap();
    let run = api.controller.run_schedule(&schedule.id).unwrap();
    assert!(run.ok, "{run:?}");
    responder.finish(1);
    let stats = call(&api, "GET", "/api/stats?kind=schedule", Value::Null, 200);
    assert_eq!(stats["totals"]["requests"], 1);
    assert_eq!(stats["totals"]["cost"]["total"].as_f64(), Some(0.002));
    assert!(stats["totals"]["cost"]["input"].is_null());
    assert!(stats["totals"]["avg_ttft_ms"].is_null());
    assert_eq!(stats["by_model"][0]["price_source"], "reported");
    assert_eq!(stats["by_project"][0]["project_id"], project.id);
}
