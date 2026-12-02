//! Integration of the milestone seams: M4 messaging is callable as a built-in
//! tool, and M4 target authority gates the M5 publisher.

use harness::board::Board;
use harness::budget::BudgetLedger;
use harness::delegation::Delegation;
use harness::fixture::DisposableRepo;
use harness::forge::Target;
use harness::journal::Journal;
use harness::messaging::Messaging;
use harness::policy::{Policy, ProjectPolicy};
use harness::publish::{PublishError, Publisher};
use harness::tools::{arg_str, args, ToolContext, ToolEgress, ToolRegistry};
use harness::types::scratch_root;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[test]
fn messaging_is_exposed_through_the_tool_registry() {
    let repo = DisposableRepo::new("wiring-msg");
    let state = repo.root.join("state");
    std::fs::create_dir_all(state.join("nested")).unwrap();
    let path = state.join("messaging.db");
    let outside_state = repo.root.join("escape");
    let traversal = state.join("nested/../../escape");
    let messaging = Arc::new(Messaging::open(&path).unwrap());
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(repo.workspace()),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: harness::tools::ToolServices {
            messaging: Some(messaging.clone()),
            ..Default::default()
        },
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };
    let worker_b = messaging.worker("demo", "B").unwrap();
    worker_b
        .call(harness::messaging::MessagingTool::Join {
            channel: harness::messaging::Channel::Project,
        })
        .unwrap();

    let registry = ToolRegistry::builtins();
    assert!(registry.names().contains(&"agent_message"));
    let online = ToolEgress {
        policy: harness::tools::NetworkPolicy::Online,
    };
    let join = registry
        .call(
            "agent_message",
            &args(&[
                ("store", arg_str(traversal.to_str().unwrap())),
                ("project", arg_str("demo")),
                ("worker", arg_str("A")),
                ("tool", json!({"tool": "join", "channel": "project"})),
            ]),
            &ctx,
            &online,
        )
        .unwrap();
    println!("JOIN OUTPUT {}", join.output);
    assert!(!join.output.is_empty(), "join must return a result");
    assert!(
        !outside_state.exists(),
        "the tool opened a model-supplied path"
    );

    let post = registry
        .call(
            "agent_message",
            &args(&[
                ("project", arg_str("demo")),
                ("worker", arg_str("A")),
                (
                    "tool",
                    json!({"tool": "post", "channel": "project", "body": "api contract v2"}),
                ),
            ]),
            &ctx,
            &online,
        )
        .unwrap();
    assert!(!post.output.is_empty());

    println!("POST OUTPUT {}", post.output);
    let unread = worker_b
        .call(harness::messaging::MessagingTool::Unread { limit: 10 })
        .unwrap();
    println!("UNREAD {}", unread);
    assert!(unread.to_string().contains("api contract v2"));
}

#[test]
fn publisher_rejects_actors_without_delegation_authority() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let tag = Uuid::new_v4();
    let board = Board::open_in_memory().unwrap();
    let budgets = BudgetLedger::open_in_memory().unwrap();
    let repo = DisposableRepo::new("wiring-publish");
    let ws = Arc::new(repo.workspace());
    let delegation_path = root.join(format!("wiring-delegation-{tag}.db"));
    let delegation = Delegation::open(&delegation_path, &board, &budgets, &ws).unwrap();

    let project = board.create_project("publish").unwrap();
    let parent = board
        .create_card(&project.id, "feature", "", 1, &[])
        .unwrap();
    delegation
        .name_owner(&parent.id, "integration-owner", &["app.rs"])
        .unwrap();
    delegation
        .accept_contract(&parent.id, "integration-owner", None, "v1 contract")
        .unwrap();

    assert!(delegation
        .authorize_target(&parent.id, "integration-owner")
        .is_ok());
    assert!(delegation.authorize_target(&parent.id, "child").is_err());

    let publish_db = root.join(format!("wiring-publish-{tag}.db"));
    let policy = ProjectPolicy::new(Policy::PatchOnly, ["cargo test"], ["app.rs"]).unwrap();
    let mut publisher =
        Publisher::open(&publish_db, Target::new(&project.id, "main"), policy).unwrap();
    let refusal = publisher.publish_authorized("candidate-1", &delegation, &parent.id, "child");
    assert!(matches!(refusal, Err(PublishError::Unauthorized(_))));

    std::fs::remove_file(&delegation_path).ok();
    std::fs::remove_file(&publish_db).ok();
}
