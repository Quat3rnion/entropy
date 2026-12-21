//! Evidence and disk use of the verification stage.

use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn fixture(label: &str) -> (DisposableRepo, Arc<Controller>, String) {
    let repo = DisposableRepo::new(label);
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch(label), 1).unwrap());
    let project = controller.board.create_project("demo").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    (repo, controller, project)
}

fn set_check(controller: &Controller, project: &str, command: &str) {
    let mut settings = controller.board.project_settings(project).unwrap();
    settings.sandbox.mode = harness::sandbox::Mode::Off;
    settings.verification_command = Some(command.into());
    controller
        .board
        .set_project_settings(project, &settings)
        .unwrap();
}

fn scripted(responses: Vec<harness::agent::ModelResponse>) -> CardRunPolicy {
    CardRunPolicy {
        router_builder: Some(Box::new(move || {
            harness::agent::InferenceRouter::new(vec![Box::new(
                harness::agent::ScriptedModel::new(responses.clone()),
            )])
        })),
        ..Default::default()
    }
}

fn call(name: &str, arguments: serde_json::Value) -> harness::agent::ModelResponse {
    harness::agent::ModelResponse::ToolCalls(vec![harness::agent::ToolCall {
        id: name.into(),
        name: name.into(),
        arguments,
    }])
}

fn edit() -> CardRunPolicy {
    scripted(vec![
        call(
            "attributed_edit",
            json!({"path":"app.rs", "old_string":"a + b", "new_string":"b + a"}),
        ),
        harness::agent::ModelResponse::Text("finished".into()),
    ])
}

fn card(controller: &Controller, project: &str) -> String {
    controller
        .board
        .create_card(project, "change the sum", "swap the operands", 3, &[])
        .unwrap()
        .id
}

/// A check that records its `TMPDIR`, leaves files there and then runs `tail`.
fn recording_check(marker: &Path, tail: &str) -> String {
    format!(
        "printf '%s\\n' \"${{TMPDIR-unset}}\" >> '{}'\n\
         if [ -n \"$TMPDIR\" ]; then mkdir -p \"$TMPDIR/leak/sub\"; fi\n{tail}",
        marker.display()
    )
}

fn assert_removed(marker: &Path, checks: usize) {
    let seen: Vec<PathBuf> = std::fs::read_to_string(marker)
        .unwrap()
        .lines()
        .map(PathBuf::from)
        .collect();
    assert_eq!(seen.len(), checks, "{seen:?}");
    let unique: std::collections::BTreeSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), checks, "{seen:?}");
    for tmp in &seen {
        let name = tmp.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("vt-"), "{seen:?}");
        assert!(!tmp.exists(), "{tmp:?} was not removed");
    }
}

#[test]
fn a_failed_shared_tree_is_recorded_beside_a_passed_candidate() {
    let (repo, controller, project) = fixture("evid-shared");
    let marker = controller.dir.join("check-tmp");
    // Only the verifier checkouts pass. The project checkout fails.
    set_check(
        &controller,
        &project,
        &recording_check(&marker, "case \"$PWD\" in */verify-*) ;; *) exit 1;; esac"),
    );
    let card = card(&controller, &project);
    let outcome = run_card(&controller, &card, &edit()).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(outcome.checks["base"], "passed", "{outcome:?}");
    assert_eq!(outcome.checks["regression"], "passed", "{outcome:?}");
    assert_eq!(outcome.checks["shared_tree"], "failed", "{outcome:?}");
    assert_removed(&marker, 3);
    assert!(repo.root.is_dir());
}

#[test]
fn a_failed_check_leaves_no_temporary_directory() {
    let (_repo, controller, project) = fixture("evid-failed");
    let marker = controller.dir.join("check-tmp");
    set_check(&controller, &project, &recording_check(&marker, "exit 1"));
    let card = card(&controller, &project);
    let outcome = run_card(&controller, &card, &edit()).unwrap();
    assert_eq!(outcome.status, "blocked", "{outcome:?}");
    assert_eq!(outcome.checks["shared_tree"], "failed", "{outcome:?}");
    assert_removed(&marker, 3);
}

/// A card that runs in its own worktree, with build output from an attempt.
fn worktree_card(controller: &Arc<Controller>, project: &str) -> (String, PathBuf) {
    let card = card(controller, project);
    let api = harness::server::Api::new(controller.clone());
    let (status, body) = api.handle(
        "PUT",
        &format!("/api/cards/{card}/execution"),
        r#"{"worktree":true}"#,
    );
    assert_eq!(status, 200, "{body}");
    let record = controller.card_worktree(&card).unwrap();
    let tree = PathBuf::from(record["path"].as_str().unwrap());
    write_output(&tree);
    (card, tree)
}

fn write_output(root: &Path) {
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(root.join("target/debug/out"), "build output").unwrap();
}

fn assert_target_removed(tree: &Path) {
    assert!(!tree.join("target").exists(), "{tree:?} kept its target");
    assert!(tree.join("app.rs").is_file());
    assert!(tree.join(".git").is_file());
}

#[test]
fn a_reviewed_card_worktree_loses_only_its_build_output() {
    let (_repo, controller, project) = fixture("evid-review");
    set_check(&controller, &project, "test -f app.rs");
    let (card, tree) = worktree_card(&controller, &project);
    let outcome = run_card(&controller, &card, &edit()).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_target_removed(&tree);
    assert!(std::fs::read_to_string(tree.join("app.rs"))
        .unwrap()
        .contains("b + a"));
}

#[test]
fn a_blocked_or_failed_card_worktree_loses_its_build_output() {
    let (_repo, controller, project) = fixture("evid-blocked");
    set_check(&controller, &project, "exit 1");
    let (card, tree) = worktree_card(&controller, &project);
    let outcome = run_card(&controller, &card, &edit()).unwrap();
    assert_eq!(outcome.status, "blocked", "{outcome:?}");
    assert_target_removed(&tree);

    let (card, tree) = worktree_card(&controller, &project);
    let outcome = run_card(&controller, &card, &scripted(Vec::new())).unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    assert_target_removed(&tree);
}

#[test]
fn a_waiting_card_worktree_keeps_its_build_output() {
    let (_repo, controller, project) = fixture("evid-waiting");
    set_check(&controller, &project, "test -f app.rs");
    let (card, tree) = worktree_card(&controller, &project);
    let mut policy = scripted(vec![call(
        "question",
        json!({"questions":[{"question":"Which one?","header":"Choice","options":[]}]}),
    )]);
    policy.approval_wait = Some(std::time::Duration::from_millis(50));
    let outcome = run_card(&controller, &card, &policy).unwrap();
    assert_eq!(outcome.status, "waiting_for_operator", "{outcome:?}");
    assert!(tree.join("target/debug/out").is_file());
}

#[test]
fn the_enrolled_checkout_keeps_its_build_output() {
    let (repo, controller, project) = fixture("evid-enrolled");
    set_check(&controller, &project, "test -f app.rs");
    write_output(&repo.root);
    let card = card(&controller, &project);
    let outcome = run_card(&controller, &card, &edit()).unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert!(repo.root.join("target/debug/out").is_file());
}
