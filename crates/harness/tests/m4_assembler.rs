use harness::assembler::{assemble, AssemblyIssue};
use harness::board::Board;
use harness::budget::{Budget, BudgetLedger};
use harness::delegation::{ChildSpec, Delegation};
use harness::fixture::DisposableRepo;
use harness::verifier::{verify, CheckOutcome};

#[test]
fn parent_reports_dependencies_and_cross_card_conflicts_without_blocking_unrelated_checks() {
    let repo = DisposableRepo::new("m4-assembly");
    let board = Board::open_in_memory().unwrap();
    let budgets = BudgetLedger::open_in_memory().unwrap();
    let ws = repo.workspace();
    let delegation = Delegation::open(&repo.path("assignment.db"), &board, &budgets, &ws).unwrap();
    let project = board.create_project("Demo").unwrap();
    let parent = board
        .create_card(&project.id, "Feature", "", 0, &[])
        .unwrap();
    budgets
        .set_budget(&parent.id, &Budget::bounded(30, 10, 1))
        .unwrap();
    let dependency = board
        .create_card(&project.id, "Dependency", "", 0, &[])
        .unwrap();
    let unrelated = board
        .create_card(&project.id, "Standalone", "", 0, &[])
        .unwrap();
    delegation
        .name_owner(&parent.id, "owner", &["app.rs"])
        .unwrap();
    delegation
        .accept_contract(&parent.id, "owner", None, "v1")
        .unwrap();
    let create = |worker, dependencies| {
        delegation
            .delegate(
                &parent.id,
                "owner",
                ChildSpec {
                    title: worker,
                    worker,
                    deliverable: "Update app",
                    files: &["app.rs"],
                    dependencies,
                },
            )
            .unwrap()
    };
    let dependencies = [dependency.id.as_str()];
    let api = create("api", &dependencies);
    ws.edit(&api.card_id, "app.rs", "api", "first\n").unwrap();
    ws.release("app.rs", 0).unwrap();
    let cli = create("cli", &[]);
    let claim = ws.handoff("app.rs", "cli", 0).unwrap();
    ws.edit(&cli.card_id, "app.rs", "cli", "second\n").unwrap();
    assert_eq!(claim.generation, 1);
    for id in [&api.card_id, &cli.card_id] {
        board.ready(id).unwrap();
        board.mark_running(id).unwrap();
        board.request_review(id).unwrap();
    }
    let error = assemble(&delegation, &repo, &parent.id, "owner").unwrap_err();
    let issues = error.issues();
    assert!(issues.iter().any(|issue| matches!(issue,
        AssemblyIssue::MissingDependency { card, dependency: dep } if card == &api.card_id && dep == &dependency.id)));
    assert!(issues.iter().any(|issue| matches!(issue,
        AssemblyIssue::Conflict { path, cards } if path == "app.rs" && cards.len() == 2
    )));
    assert!(assemble(&delegation, &repo, &parent.id, "api").is_err());
    ws.claim("parser.rs", "solo").unwrap();
    ws.edit(&unrelated.id, "parser.rs", "solo", "standalone\n")
        .unwrap();
    delegation.authorize_target(&unrelated.id, "solo").unwrap();
    let result = verify(
        &repo,
        &ws,
        &unrelated.id,
        "grep -qx standalone parser.rs && ! grep -qx second app.rs",
    )
    .unwrap();
    assert_eq!(result.candidate, CheckOutcome::Passed);
    assert_eq!(result.base, CheckOutcome::Failed);
    assert_eq!(result.shared_tree, CheckOutcome::Failed);
}

#[test]
fn assemble_children_handles_unchecked_and_failed_verification_consistently() {
    use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
    use harness::agents::{AgentDefinition, AgentScope};
    use harness::card_run::{run_card, CardRunPolicy};
    use harness::controller::Controller;
    use harness::lifecycle::TerminalKind;
    use harness::server::Api;
    use harness::sessions::SessionStatus;
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    use serde_json::json;
    use std::sync::Arc;

    let run_case = |name: &str, cmd: Option<&str>| {
        let repo = DisposableRepo::new(name);
        let controller = Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap());
        let project = controller.board.create_project(name).unwrap().id;
        controller
            .board
            .set_project_location(&project, repo.root.to_str().unwrap(), None, None)
            .unwrap();
        let mut settings = controller.board.project_settings(&project).unwrap();
        settings.verification_command = cmd.map(str::to_owned);
        controller
            .board
            .set_project_settings(&project, &settings)
            .unwrap();
        controller
            .agents
            .upsert(&AgentDefinition {
                name: "builder".into(),
                soul_md: String::new(),
                system_prompt: "Build the assigned deliverable.".into(),
                model: String::new(),
                planner_model: None,
                editor_model: None,
                tool_allow: vec!["attributed_edit".into(), "read".into()],
                scope: AgentScope::Project(project.clone()),
            })
            .unwrap();
        controller
            .permissions
            .set("builder", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let parent = controller
            .board
            .create_card(&project, "Parent", "Combine child", 0, &[])
            .unwrap()
            .id;
        let api = Api::new(controller.clone());
        let (status, text) = api.handle(
            "POST",
            &format!("/api/cards/{parent}/children"),
            &json!({"children":[{
                "title":"Child", "goal":"Edit app.rs", "deliverable":"Updated app",
                "owner":"builder", "files":["app.rs"]
            }]})
            .to_string(),
        );
        assert_eq!(status, 201, "{text}");
        let rows: serde_json::Value = serde_json::from_str(&text).unwrap();
        let child_id = rows[0]["card_id"].as_str().unwrap().to_owned();
        let child_policy = CardRunPolicy {
            router_builder: Some(Box::new(|| {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "c1".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({"path":"app.rs","after":"updated\n"}),
                    }]),
                    ModelResponse::Text("Updated app.rs".into()),
                ]))])
            })),
            ..Default::default()
        };
        let child_out = run_card(&controller, &child_id, &child_policy).unwrap();
        assert_eq!(child_out.status, "review", "{child_out:?}");

        let parent_card = controller.board.card(&parent).unwrap();
        let attempt = controller
            .board
            .attempts(&parent)
            .unwrap()
            .into_iter()
            .last()
            .unwrap();
        let worker = controller
            .lifecycle
            .list()
            .unwrap()
            .into_iter()
            .find(|r| r.attempt_id == attempt.id)
            .unwrap();
        let session_id = controller
            .sessions
            .card_sessions(&parent)
            .unwrap()
            .into_iter()
            .last()
            .unwrap();
        let session = controller.sessions.get(&session_id).unwrap().unwrap();
        (parent_card.status, worker.terminal, session.status)
    };

    let (unchecked_status_card, unchecked_terminal, unchecked_status) =
        run_case("m4-asm-unchecked", None);
    assert_eq!(unchecked_status_card, harness::board::CardStatus::Review);
    assert_eq!(unchecked_terminal, Some(TerminalKind::Review));
    assert_eq!(unchecked_status, SessionStatus::Completed);

    let (failed_status_card, failed_terminal, failed_status) =
        run_case("m4-asm-failed", Some("false"));
    assert_eq!(failed_status_card, harness::board::CardStatus::Blocked);
    assert_eq!(failed_terminal, Some(TerminalKind::Blocked));
    assert_eq!(failed_status, SessionStatus::Failed);
}
