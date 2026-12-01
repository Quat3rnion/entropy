//! Provider configuration gates hosted inference in the agent loop.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel,
};
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::provider_config::{AuthSource, ProviderKind, ProviderStore};
use harness::tools::ToolContext;
use harness::traces::TraceStore;
use std::sync::Arc;

fn context<'a>(repo: &'a DisposableRepo) -> ToolContext<'a> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: Default::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn loop_() -> AgentLoop {
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            ModelResponse::Text("done".to_string()),
        ]))]),
        harness::tools::ToolRegistry::builtins(),
    )
}

#[test]
fn hosted_provider_requires_a_usable_credential() {
    let repo = DisposableRepo::new("m19-provider-loop");
    let ctx = context(&repo);
    let providers = ProviderStore::open_in_memory().unwrap();
    let provider = providers
        .create(
            "hosted",
            ProviderKind::Hosted,
            "model-1",
            Some("https://api.example.test"),
            AuthSource::Env {
                var: "ENTROPY_M19_TOKEN".to_string(),
            },
        )
        .unwrap();

    let result = loop_().run_with(
        "goal",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions {
            providers: Some(&providers),
            provider_id: Some(&provider.id),
            ..RunOptions::default()
        },
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("credential"));

    std::env::set_var("ENTROPY_M19_TOKEN", "not-a-real-token");
    let traces = TraceStore::open_in_memory().unwrap();
    let outcome = loop_()
        .run_with(
            "goal",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions {
                providers: Some(&providers),
                provider_id: Some(&provider.id),
                traces: Some(&traces),
                ..RunOptions::default()
            },
        )
        .unwrap();
    assert!(outcome.is_empty());
    std::env::remove_var("ENTROPY_M19_TOKEN");
    let trace = traces.list().unwrap().into_iter().next().unwrap();
    assert!(trace
        .events
        .iter()
        .any(|event| event.kind == "provider.selected"));
}
