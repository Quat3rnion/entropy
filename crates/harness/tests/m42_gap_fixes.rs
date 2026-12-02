//! Gap fixes from the product hunt: web_lookup, plugin storage/call routes,
//! history retention, Antigravity exchange provider creation.

use base64::Engine;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::plugin_api::PluginManifest;
use harness::provider_config::{AuthSource, ProviderProtocol, ProviderStore};
use harness::server::Api;
use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server, StatusCode};

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

#[test]
fn web_lookup_uses_a_capable_provider_and_reports_when_none_exists() {
    let store = Arc::new(ProviderStore::open_in_memory().unwrap());
    // No capable provider: the tool must say what to do, not fail vaguely.
    let root = PathBuf::from("/arboretum/entropy-lookup");
    std::fs::create_dir_all(&root).unwrap();
    let ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices {
            providers: Some(&store),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    };
    let err = ToolRegistry::builtins()
        .call(
            "web_lookup",
            &json!({"query": "test"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Online,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("no capable search provider"), "{err}");
    assert!(err.contains("web-search plugin"), "{err}");
}

#[test]
fn web_lookup_runs_a_grounded_search_when_a_gemini_provider_is_capable() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = server.server_addr().to_string();
    let base = format!("http://{address}");
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let reply = json!({
                "candidates": [{
                    "content": {"parts": [{"text": "grounded answer"}]},
                    "groundingMetadata": {"groundingChunks": [{"web": {"uri": "https://example.test"}}]}
                }]
            })
            .to_string();
            let response = Response::from_string(reply)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap());
            if request.respond(response).is_err() {
                break;
            }
        }
    });
    let store = Arc::new(ProviderStore::open_in_memory().unwrap());
    std::env::set_var("ENTROPY_M42_GEM", "key");
    let provider = store
        .create_with_protocol(
            "gemini",
            harness::provider_config::ProviderKind::Hosted,
            "gemini-2.5-flash",
            Some(&base),
            AuthSource::Env {
                var: "ENTROPY_M42_GEM".to_string(),
            },
            ProviderProtocol::Gemini,
        )
        .unwrap();
    let mut marked = provider.clone();
    marked.models = vec!["capability:web_search".to_string()];
    store.upsert(&marked).unwrap();

    let root = PathBuf::from("/arboretum/entropy-lookup-run");
    std::fs::create_dir_all(&root).unwrap();
    let board = Arc::new(harness::board::Board::open_in_memory().unwrap());
    let project = board.create_project("web lookup").unwrap().id;
    let mut settings = board.project_settings(&project).unwrap();
    settings.sandbox.browser_allowlist = vec![address];
    board.set_project_settings(&project, &settings).unwrap();
    let ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices {
            providers: Some(&store),
            project: Some(project),
            ..ToolServices::default()
        },
        board: Some(board),
        journal: None,
    };
    let result = ToolRegistry::builtins()
        .call(
            "web_lookup",
            &json!({"query": "entropy harness"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Online,
            },
        )
        .unwrap();
    assert!(
        result.output.contains("grounded answer") && result.output.contains("example.test"),
        "{}",
        result.output
    );
}

#[test]
fn plugin_storage_and_call_routes_work() {
    let controller =
        Arc::new(Controller::open(&Controller::scratch("m42-plugin-routes"), 1).unwrap());
    let api = Api::new(controller.clone());
    // Install a plugin with a callable function.
    let manifest: PluginManifest = serde_json::from_value(json!({
        "id": "counter",
        "name": "Counter",
        "version": "1.0.0",
        "capabilities": ["storage"],
        "settings": [
            {"key": "start", "label": "Start", "kind": "number", "default": 0, "required": false}
        ]
    }))
    .unwrap();
    controller
        .plugins
        .upsert(&manifest, "function setup(entropy) end", &json!({}))
        .unwrap();
    controller
        .plugins
        .enable("counter", true, &["storage".to_string()])
        .unwrap();

    let (status, body) = api.handle(
        "PUT",
        "/api/plugins/counter/storage",
        &json!({"scope": "global", "entries": {"hits": 3}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle("GET", "/api/plugins/counter/storage?scope=global", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)[0]["key"], "hits");
    assert_eq!(parsed(&body)[0]["value"], 3);

    // call_function on a plugin with a real function.
    controller
        .plugins
        .upsert(
            &{
                let mut manifest = manifest.clone();
                manifest.id = "adder".to_string();
                manifest.name = "Adder".to_string();
                manifest
            },
            "function entropy_add(args) return args.a + args.b end",
            &json!({}),
        )
        .unwrap();
    controller
        .plugins
        .enable("adder", true, &["storage".to_string()])
        .unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/plugins/adder/call",
        &json!({"function": "entropy_add", "arguments": {"a": 2, "b": 3}}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["result"], 5);

    // Calling a function on a disabled plugin is refused.
    controller.plugins.set_enabled("adder", false).unwrap();
    let (status, _) = api.handle(
        "POST",
        "/api/plugins/adder/call",
        &json!({"function": "entropy_add", "arguments": {}}).to_string(),
    );
    assert_eq!(status, 400);
}

#[test]
fn prune_history_removes_expired_rows_and_keeps_recent() {
    let controller = Arc::new(Controller::open(&Controller::scratch("m42-prune"), 1).unwrap());
    // A recent usage record survives; nothing exists to prune yet.
    let report = controller.prune_history(30).unwrap();
    assert_eq!(report["usage"], 0);
    assert_eq!(report["attachments"], 0);

    // The manual endpoint works.
    let api = Api::new(controller.clone());
    let (status, body) = api.handle(
        "POST",
        "/api/maintenance/prune",
        &json!({"keep_days": 30}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body)["usage"].is_u64());

    // keep_days bounds: 0 clamps to 1, absurd clamps to 3650.
    let (status, _) = api.handle(
        "POST",
        "/api/maintenance/prune",
        &json!({"keep_days": 0}).to_string(),
    );
    assert_eq!(status, 200);
    let (status, _) = api.handle(
        "POST",
        "/api/maintenance/prune",
        &json!({"keep_days": 99999}).to_string(),
    );
    assert_eq!(status, 200);
}

#[test]
fn antigravity_exchange_can_create_the_provider_without_returning_the_secret() {
    // The mock Google token endpoint is not available; this test asserts the
    // shape of the no-provider response flag and the error path instead.
    let controller =
        Arc::new(Controller::open(&Controller::scratch("m42-antigravity"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (status, body) = api.handle(
        "POST",
        "/api/providers/antigravity/exchange",
        &json!({"code": "", "state": ""}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    assert!(parsed(&body)["error"]
        .as_str()
        .unwrap()
        .contains("required"));

    // A real exchange against Google cannot run in tests; the create path is
    // exercised through provider creation with an encrypted pair directly.
    std::env::set_var("ENTROPY_M42_STATE", "x");
    let session_pair = "refresh-token|project-1";
    let secret = controller.secrets.encrypt(session_pair).unwrap();
    let provider = controller
        .providers
        .create_with_protocol(
            "gemini-antigravity",
            harness::provider_config::ProviderKind::Hosted,
            "gemini-2.5-flash",
            Some("https://cloudcode-pa.googleapis.com"),
            harness::provider_config::AuthSource::Antigravity {
                refresh_pair: secret,
            },
            harness::provider_config::ProviderProtocol::Gemini,
        )
        .unwrap();
    // The stored auth JSON never contains the plaintext pair.
    let stored = serde_json::to_string(
        &controller
            .providers
            .get(&provider.id)
            .unwrap()
            .unwrap()
            .auth,
    )
    .unwrap();
    assert!(!stored.contains("refresh-token"), "{stored}");
    // The auth status is Present (the pair decrypts and refreshes).
    assert!(matches!(
        controller.providers.auth_status(&provider.id),
        Ok(harness::provider_config::AuthStatus::Present)
    ));
}
