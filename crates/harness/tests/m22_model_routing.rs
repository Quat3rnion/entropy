//! Model routes pick the first usable provider and fall back in order.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel,
};
use harness::board::Board;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::model_routing::{ModelRoute, ModelRouteStore, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderStore};
use harness::server::Api;
use harness::tools::{ToolContext, ToolRegistry};
use harness::traces::TraceStore;
use serde_json::Value;
use std::sync::Arc;

fn route() -> ModelRoute {
    ModelRoute {
        key: "coder".to_string(),
        project_id: Some("demo".to_string()),
        primary: ModelTarget {
            provider_id: "bad".to_string(),
            model: "primary-model".to_string(),
        },
        fallbacks: vec![ModelTarget {
            provider_id: "good".to_string(),
            model: "fallback-model".to_string(),
        }],
    }
}

#[test]
fn route_resolution_falls_back_and_reports_exhaustion() {
    let store = ModelRouteStore::open_in_memory().unwrap();
    let r = route();
    store.upsert(&r).unwrap();
    assert_eq!(store.get("coder").unwrap().unwrap(), r);
    let chosen = store
        .resolve("coder", |target| target.provider_id == "good")
        .unwrap();
    assert_eq!(chosen.model, "fallback-model");
    assert!(store.resolve("coder", |_| false).is_err());
    assert_eq!(store.list(Some("demo")).unwrap().len(), 1);
    store.delete("coder").unwrap();
    assert!(store.get("coder").unwrap().is_none());
}

#[test]
fn agent_loop_uses_the_resolved_fallback() {
    let repo = DisposableRepo::new("m22-route-loop");
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: Default::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };
    let providers = ProviderStore::open_in_memory().unwrap();
    providers
        .create("bad", ProviderKind::Local, "m", None, AuthSource::None)
        .unwrap();
    std::env::set_var("ENTROPY_M22_TOKEN", "token");
    let good = providers
        .create(
            "good",
            ProviderKind::Hosted,
            "m",
            Some("https://api.example.test"),
            AuthSource::Env {
                var: "ENTROPY_M22_TOKEN".to_string(),
            },
        )
        .unwrap();
    let routes = ModelRouteStore::open_in_memory().unwrap();
    let mut routed = route();
    routed.primary.provider_id = "bad".to_string();
    routed.fallbacks[0].provider_id = good.id.clone();
    routes.upsert(&routed).unwrap();
    let traces = TraceStore::open_in_memory().unwrap();
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::Text("done".to_string()),
        ]))]),
        ToolRegistry::builtins(),
    );
    loop_
        .run_with(
            "goal",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                providers: Some(&providers),
                routes: Some(&routes),
                route_key: Some("coder"),
                traces: Some(&traces),
                ..RunOptions::default()
            },
        )
        .unwrap();
    std::env::remove_var("ENTROPY_M22_TOKEN");
    let trace = traces.list().unwrap().into_iter().next().unwrap();
    assert!(trace
        .events
        .iter()
        .any(|e| { e.kind == "model.route" && e.detail.contains(&good.id) }));
}

#[test]
fn model_route_endpoints_work() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m22-api"), 1).unwrap());
    let api = Api::new(controller);
    let body = serde_json::to_string(&route()).unwrap();
    let (status, response) = api.handle("POST", "/api/model-routes", &body);
    assert_eq!(status, 201, "{response}");
    let (status, response) = api.handle("GET", "/api/model-routes?project=demo", "");
    assert_eq!(status, 200, "{response}");
    let parsed: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(parsed[0]["fallbacks"][0]["model"], "fallback-model");
    let (status, _) = api.handle("DELETE", "/api/model-routes/coder", "");
    assert_eq!(status, 200);
}
