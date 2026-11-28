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
