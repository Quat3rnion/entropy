//! Built-in web-search plugin: settings schema, provider adapters against a
//! mock SearXNG, secret masking, plugin gating and agent use.

use harness::controller::Controller;
use harness::plugin_api::{PluginManifest, PluginSetting};
use harness::server::Api;
use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server, StatusCode};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn searxng_body() -> Value {
    json!({
        "query": "entropy harness",
        "results": [
            {"title": "Entropy on GitLab", "url": "https://git.lumina.software/quaternion/Entropy", "content": "A self-hosted software-development harness.", "score": 12.5},
            {"title": "SearXNG docs", "url": "https://docs.searxng.org", "content": "The JSON API needs search.formats to include json.", "score": 3.0},
            {"title": "Third", "url": "https://example.test/third", "content": "filler"}
        ],
        "answers": ["Entropy is a harness for development agents."]
    })
}

fn serve_searxng() -> (String, Arc<Mutex<Vec<String>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let url = request.url().to_string();
            sink.lock().unwrap().push(url.clone());
            let reply = if url.contains("refused=1") {
                Response::from_string("forbidden").with_status_code(StatusCode(403))
            } else if url.contains("format=json") {
                Response::from_string(searxng_body().to_string())
                    .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
            } else {
                Response::from_string("not found").with_status_code(StatusCode(404))
            };
            if request.respond(reply).is_err() {
                break;
            }
        }
    });
    (base, seen)
}

fn context_with_plugins(controller: &Arc<Controller>) -> ToolContext {
    ToolContext {
        root: PathBuf::from("/arboretum/entropy-search"),
        workspace: Arc::new(harness::workspace::Workspace::new(PathBuf::from(
            "/arboretum/entropy-search",
        ))),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            plugins: Some(controller.plugins.clone()),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    }
}

#[test]
fn bundled_plugin_is_registered_as_an_untrusted_proposal_with_settings() {
    let store = harness::plugin_api::PluginStore::open_in_memory().unwrap();
    assert!(
        harness::web_search::bundled::ensure_registered(&store).unwrap(),
        "first registration installs it"
    );
    assert!(
        !harness::web_search::bundled::ensure_registered(&store).unwrap(),
        "second call is a no-op"
    );
    let record = store
        .get(harness::web_search::bundled::ID)
        .unwrap()
        .unwrap();
    assert!(
        !record.trusted && !record.enabled,
        "bundled plugins start untrusted"
    );
    assert_eq!(record.manifest.id, "web-search");
    let keys: Vec<String> = record
        .manifest
        .settings
        .iter()
        .map(|setting| setting.key.clone())
        .collect();
    assert_eq!(
        keys,
        vec!["provider", "base_url", "api_key_env", "default_count"]
    );
    let provider = record
        .manifest
        .settings
        .iter()
        .find(|setting| setting.key == "provider")
        .unwrap();
    assert!(provider.choices.contains(&"searxng".to_string()));
    assert!(provider.choices.contains(&"brave".to_string()));
}

#[test]
fn settings_are_validated_and_secrets_are_masked() {
    let store = harness::plugin_api::PluginStore::open_in_memory().unwrap();
    harness::web_search::bundled::ensure_registered(&store).unwrap();
    let id = harness::web_search::bundled::ID;
    let manifest: PluginManifest =
        serde_json::from_value(harness::web_search::bundled::manifest()).unwrap();

    // Validation on a bare manifest: unknown enum values are refused.
    let provider = manifest.settings.first().unwrap();
    assert!(provider.validate_value(&json!("searxng")).is_ok());
    assert!(provider.validate_value(&json!("bogus")).is_err());

    // The store masks secrets on the returned record and in view_config.
    let mut with_secret = harness::web_search::bundled::manifest();
    with_secret["settings"].as_array_mut().unwrap().push(json!({
        "key": "client_secret", "label": "Client secret", "kind": "secret", "required": false
    }));
    let manifest: PluginManifest = serde_json::from_value(with_secret).unwrap();
    store
        .upsert(&manifest, "function setup() end", &json!({}))
        .unwrap();
    let saved = store
        .set_config(
            id,
            &json!({"client_secret": "dont-leak-me", "provider": "brave"}),
        )
        .unwrap();
    assert_eq!(saved.config["client_secret"], "[configured]");
    assert_eq!(saved.config["provider"], "brave");
    let view = store.view_config(id).unwrap();
    assert_eq!(view["client_secret"], "[configured]");

    // Null clears a field. Clearing a REQUIRED field is refused by the save
    // itself, so the plugin can never end up without its main setting.
    let refused_clear = store
        .set_config(id, &json!({"provider": null}))
        .unwrap_err();
    assert!(
        refused_clear
            .to_string()
            .contains("'Search provider' is required"),
        "{refused_clear}"
    );
    // Clearing an optional field works.
    let cleared = store.set_config(id, &json!({"base_url": null})).unwrap();
    assert!(cleared.config["base_url"].is_null());
    let refused_value = store
        .set_config(id, &json!({"provider": "bogus"}))
        .unwrap_err();
    assert!(
        refused_value.to_string().contains("must be one of"),
        "{refused_value}"
    );
    // A valid enum value saves and sticks.
    let restored = store
        .set_config(id, &json!({"provider": "searxng"}))
        .unwrap();
    assert_eq!(restored.config["provider"], "searxng");
}

#[test]
fn searxng_adapter_parses_results_and_reports_configuration_faults() {
    let (base, seen) = serve_searxng();
    let config = json!({"provider": "searxng", "base_url": base, "default_count": 5});

    let outcome = harness::web_search::search(&config, "entropy harness", 5, &json!({}));
    assert!(outcome.error.is_none(), "{:?}", outcome.error);
    assert_eq!(outcome.provider, "searxng");
    assert_eq!(outcome.results.len(), 3);
    assert_eq!(
        outcome.results[0].url,
        "https://git.lumina.software/quaternion/Entropy"
    );
    assert_eq!(
        outcome.answer.as_deref(),
        Some("Entropy is a harness for development agents.")
    );

    let rendered = outcome.render();
    assert!(rendered.contains("1. Entropy on GitLab"), "{rendered}");
    assert!(rendered.contains("untrusted data"), "{rendered}");
    assert!(rendered.contains("via searxng"));

    // Result count is bounded.
    let outcome = harness::web_search::search(&config, "entropy harness", 2, &json!({}));
    assert_eq!(outcome.results.len(), 2);

    // A 403 becomes a configuration hint. The mock refuses URLs whose query
    // carries the refused marker; the adapter must surface it as config help.
    let bad = json!({"provider": "searxng", "base_url": format!("{base}?refused=1")});
    let outcome = harness::web_search::search(&bad, "q", 5, &json!({}));
    let hint = outcome.error.clone().unwrap_or_default();
    assert!(
        hint.contains("search.formats") && hint.contains("403"),
        "{hint}"
    );

    // The JSON format parameter was actually sent.
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|url| url.contains("format=json")),
        "{:?}",
        *seen.lock().unwrap()
    );

    // A missing base_url is an honest error.
    let empty = json!({"provider": "searxng", "base_url": ""});
    let outcome = harness::web_search::search(&empty, "q", 5, &json!({}));
    assert!(outcome.error.as_deref().unwrap().contains("base_url"));
}

#[test]
fn hosted_providers_demand_a_key_from_the_environment() {
    let config = json!({"provider": "brave", "api_key_env": "ENTROPY_M36_BRAVE"});

    std::env::remove_var("ENTROPY_M36_BRAVE");
    let outcome = harness::web_search::search(&config, "q", 5, &json!({}));
    assert!(outcome.error.as_deref().unwrap().contains("not set"));

    std::env::set_var("ENTROPY_M36_BRAVE", "   ");
    let outcome = harness::web_search::search(&config, "q", 5, &json!({}));
    assert!(outcome.error.as_deref().unwrap().contains("empty"));

    std::env::remove_var("ENTROPY_M36_BRAVE");
    let unknown = json!({"provider": "bogus"});
    let outcome = harness::web_search::search(&unknown, "q", 5, &json!({}));
    assert!(outcome
        .error
        .as_deref()
        .unwrap()
        .contains("unknown provider"));
}

#[test]
fn the_plugin_gates_the_tool_and_the_controller_executes_the_search() {
    let (base, _seen) = serve_searxng();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m36-plugin"), 1).unwrap());
    std::env::set_var("ENTROPY_M36_TOKEN", "correct-token");
    // Point the plugin at the mock SearXNG.
    controller
        .plugins
        .set_config(
            harness::web_search::bundled::ID,
            &json!({"provider": "searxng", "base_url": base}),
        )
        .unwrap();
    let ctx = context_with_plugins(&controller);
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: harness::tools::NetworkPolicy::Online,
    };
    let call = json!({"query": "entropy harness", "count": 3});

    // Untrusted: the tool refuses before any network call.
    let err = registry
        .call("web_search", &call, &ctx, &egress)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not enabled"), "{err}");

    // Offline projects refuse the tool outright.
    let offline = ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    };
    controller
        .plugins
        .enable(
            harness::web_search::bundled::ID,
            true,
            &[
                "hooks:observe".to_string(),
                "tools".to_string(),
                "http:fetch".to_string(),
            ],
        )
        .unwrap();
    assert!(registry.call("web_search", &call, &ctx, &offline).is_err());

    // Trusted and enabled: the controller runs the search.
    let result = registry.call("web_search", &call, &ctx, &egress).unwrap();
    assert!(
        result.output.contains("Entropy on GitLab"),
        "{}",
        result.output
    );
    assert!(result.output.contains("untrusted data"));

    // count is clamped to the tool's bounds.
    let result = registry
        .call(
            "web_search",
            &json!({"query": "entropy harness", "count": 99}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(result.output.contains("3 result(s)"), "{}", result.output);
}

#[test]
fn readiness_api_and_schemas_include_the_new_surface() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m36-api"), 1).unwrap());
    let api = Api::new(controller);
    let (status, body) = api.handle("GET", "/api/tools", "");
    assert_eq!(status, 200, "{body}");
    let tools = parsed(&body).as_array().unwrap().clone();
    let web = tools
        .iter()
        .find(|tool| tool["name"] == "web_search")
        .expect("web_search has a schema");
    assert!(web["description"].as_str().unwrap().contains("untrusted"));
    assert!(tools.iter().any(|tool| tool["name"] == "ast"));
}

#[test]
fn setting_kind_covers_every_declared_field() {
    // Every bundled setting's kind is one the UI can render.
    let manifest: PluginManifest =
        serde_json::from_value(harness::web_search::bundled::manifest()).unwrap();
    for setting in &manifest.settings {
        assert!(
            matches!(
                setting.kind.as_str(),
                "text" | "number" | "boolean" | "secret" | "select"
            ),
            "{} has unknown kind {}",
            setting.key,
            setting.kind
        );
        let valid = match setting.kind.as_str() {
            "select" => !setting.choices.is_empty(),
            _ => true,
        };
        assert!(valid, "{} is a select with no choices", setting.key);
        let _ = PluginSetting::validate_value(setting, &setting.default);
    }
}

#[test]
fn web_lookup_surfaces_upstream_provider_error_instead_of_egress_denied() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_string();
    let base = format!("http://{address}");
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let reply = json!({
                "error": {"code": 429, "message": "upstream quota exceeded"}
            })
            .to_string();
            let response = Response::from_string(reply)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap());
            if request.respond(response).is_err() {
                break;
            }
        }
    });
    let store = Arc::new(harness::provider_config::ProviderStore::open_in_memory().unwrap());
    std::env::set_var("ENTROPY_M36_GEM_ERR", "key");
    let provider = store
        .create_with_protocol(
            "gemini-err",
            harness::provider_config::ProviderKind::Hosted,
            "gemini-2.5-flash",
            Some(&base),
            harness::provider_config::AuthSource::Env {
                var: "ENTROPY_M36_GEM_ERR".to_string(),
            },
            harness::provider_config::ProviderProtocol::Gemini,
        )
        .unwrap();
    let mut marked = provider.clone();
    marked.models = vec!["capability:web_search".to_string()];
    store.upsert(&marked).unwrap();

    let root = PathBuf::from("/arboretum/entropy-web-lookup-err");
    std::fs::create_dir_all(&root).unwrap();
    let board = Arc::new(harness::board::Board::open_in_memory().unwrap());
    let project = board.create_project("web lookup err").unwrap().id;
    let mut settings = board.project_settings(&project).unwrap();
    settings.sandbox.browser_allowlist = vec![address];
    board.set_project_settings(&project, &settings).unwrap();
    let ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(root)),
        card_id: "card-err".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            providers: Some(&store),
            project: Some(project),
            ..ToolServices::default()
        },
        board: Some(board),
        journal: None,
    };
    let err = ToolRegistry::builtins()
        .call(
            "web_lookup",
            &json!({"query": "entropy harness"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Online,
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, harness::tools::ToolError::Workspace(_)),
        "expected ToolError::Workspace, got: {err:?}"
    );
    assert!(
        err.to_string().contains("web_lookup provider error")
            && err.to_string().contains("upstream quota exceeded"),
        "unexpected error: {err}"
    );
}
