//! M3.1 and M3.2 acceptance: deterministic tool loop, inference routing
//! separate from tool egress, and the built-in registry.

use harness::agent::{
    AgentError, AgentLoop, HostedAdapter, InferenceRouter, LocalAdapter, ModelResponse,
    ProjectPolicy, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::tools::{
    arg_str, args, NetworkPolicy, ToolContext, ToolEgress, ToolError, ToolRegistry,
};
use harness::workspace::Workspace;
use serde_json::json;
use std::sync::Arc;

fn context(repo: &DisposableRepo) -> ToolContext {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: Default::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

#[test]
fn scripted_loop_executes_a_tool_then_finishes() {
    let repo = DisposableRepo::new("m3-1-loop");
    let ctx = context(&repo);
    let script = vec![
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "c1".to_string(),
            name: "read".to_string(),
            arguments: args(&[("path", arg_str("app.rs"))]),
        }]),
        ModelResponse::Text("done".to_string()),
    ];
    let router = InferenceRouter::new(vec![Box::new(ScriptedModel::new(script))]);
    let loop_ = AgentLoop::new(router, ToolRegistry::builtins());
    let steps = loop_
        .run("read app.rs", ProjectPolicy::scripted(), &ctx)
        .unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].tool.as_deref(), Some("read"));
    assert!(steps[0].result.output.contains("pub fn add"));
}

#[test]
fn inference_routing_refuses_hosted_fallback_and_offline_access() {
    let hosted = || {
        InferenceRouter::new(vec![Box::new(HostedAdapter::new(vec![
            ModelResponse::Text("hosted".to_string()),
        ]))])
    };
    let mut local_policy = ProjectPolicy::hosted();
    local_policy.local_only = true;
    assert!(matches!(
        hosted().select(local_policy),
        Err(AgentError::NoHostedFallback)
    ));

    let mut offline = ProjectPolicy::hosted();
    offline.offline = true;
    assert!(matches!(
        hosted().select(offline),
        Err(AgentError::Offline(_))
    ));

    let local_router = InferenceRouter::new(vec![Box::new(LocalAdapter::new(vec![
        ModelResponse::Text("local".to_string()),
    ]))]);
    let mut local_offline = ProjectPolicy::local();
    local_offline.offline = true;
    assert_eq!(
        local_router.select(local_offline).unwrap().route(),
        harness::agent::InferenceRoute::Local
    );
}

#[test]
fn builtin_registry_exposes_all_tools_and_reports_missing_ones() {
    let repo = DisposableRepo::new("m3-2-tools");
    let ctx = context(&repo);
    let registry = ToolRegistry::builtins();
    for name in [
        "read",
        "glob",
        "grep",
        "symbol_navigation",
        "diagnostics",
        "attributed_edit",
        "managed_shell",
        "tests",
        "git_status",
        "git_diff",
        "web_lookup",
        "ask_operator",
        "board_inspect",
        "session_recover",
    ] {
        assert!(registry.names().contains(&name), "missing built-in {name}");
    }
    let err = registry
        .call(
            "nonexistent",
            &json!({}),
            &ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap_err();
    assert!(matches!(err, ToolError::Missing(_)));
    assert!(err.to_string().contains("available:"));

    let offline = ToolEgress {
        policy: NetworkPolicy::Offline,
    };
    let err = registry
        .call("web_lookup", &json!({}), &ctx, &offline)
        .unwrap_err();
    assert!(matches!(err, ToolError::EgressDenied(_)));
}

#[test]
fn core_tools_work_through_the_registry() {
    let repo = DisposableRepo::new("m3-2-core");
    let ctx = context(&repo);
    let registry = ToolRegistry::builtins();
    let online = ToolEgress {
        policy: NetworkPolicy::Online,
    };

    let read = registry
        .call("read", &args(&[("path", arg_str("app.rs"))]), &ctx, &online)
        .unwrap();
    assert!(read.revision.is_some());
    let glob = registry
        .call(
            "glob",
            &args(&[("pattern", arg_str("*.rs"))]),
            &ctx,
            &online,
        )
        .unwrap();
    assert!(glob.output.contains("app.rs"));
    let grep = registry
        .call(
            "grep",
            &args(&[("pattern", arg_str("pub fn add"))]),
            &ctx,
            &online,
        )
        .unwrap();
    assert!(grep.output.contains("app.rs:1"));
    let symbol = registry
        .call(
            "symbol_navigation",
            &args(&[("pattern", arg_str("fn parse"))]),
            &ctx,
            &online,
        )
        .unwrap();
    assert!(symbol.output.contains("parser.rs"));
    let status = registry
        .call("git_status", &json!({}), &ctx, &online)
        .unwrap();
    assert!(status.output.contains("config.rs"));
    let diff = registry
        .call("git_diff", &json!({}), &ctx, &online)
        .unwrap();
    assert!(diff.output.contains("maintainer"));

    ctx.workspace.claim("app.rs", "A").unwrap();
    let edit = registry
        .call(
            "attributed_edit",
            &args(&[
                ("path", arg_str("app.rs")),
                ("after", arg_str("pub fn add() -> i32 { 3 }\n")),
            ]),
            &ctx,
            &online,
        )
        .unwrap();
    assert!(edit.revision.is_some());
    assert_eq!(ctx.workspace.deltas_for("card-1").len(), 1);

    let question = registry
        .call(
            "ask_operator",
            &args(&[("prompt", arg_str("Which contract?"))]),
            &ctx,
            &online,
        )
        .unwrap();
    assert!(question.log_handle.is_some());
    let recover = registry
        .call("session_recover", &json!({}), &ctx, &online)
        .unwrap();
    assert!(recover.output.contains("AwaitAnswer"));
}
