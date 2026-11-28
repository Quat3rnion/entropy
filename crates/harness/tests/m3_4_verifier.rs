//! M3.4 acceptance: base-fail/candidate-pass evidence with named revisions,
//! and detection of a shared-tree false positive from unrelated dirty edits.

use harness::fixture::DisposableRepo;
use harness::verifier::{verify, CheckOutcome};
use harness::workspace::Workspace;

#[test]
fn verifier_distinguishes_base_candidate_and_not_run() {
    let repo = DisposableRepo::new("m3-4-clean");
    repo.write("app.rs", "pub fn add() -> i32 { 0 }\n");
    repo.git_ok(&["add", "app.rs"]);
    repo.git_ok(&["commit", "-q", "-m", "bug baseline"]);
    let ws = Workspace::new(repo.root.clone());
    ws.claim("app.rs", "A").unwrap();
    ws.edit(
        "card-A",
        "app.rs",
        "A",
        "pub fn add() -> i32 { 1 } // FIXED\n",
    )
    .unwrap();

    let result = verify(&repo, &ws, "card-A", "grep -q FIXED app.rs").unwrap();
    assert_eq!(result.base, CheckOutcome::Failed, "bug must fail on base");
    assert_eq!(result.candidate, CheckOutcome::Passed);
    assert_eq!(result.shared_tree, CheckOutcome::Passed);
    assert!(!result.dirty_false_positive);
    assert_ne!(result.base_revision, result.candidate_revision);
    assert!(result.candidate_revision.starts_with("patch-"));
}

#[test]
fn unrelated_dirty_changes_cannot_fake_a_green_candidate() {
    let repo = DisposableRepo::new("m3-4-false-positive");
    repo.write("app.rs", "pub fn add() -> i32 { 0 }\n");
    repo.write("parser.rs", "pub fn parse() -> usize { 0 }\n");
    repo.git_ok(&["add", "."]);
    repo.git_ok(&["commit", "-q", "-m", "bug baseline"]);
    let ws = Workspace::new(repo.root.clone());
    ws.claim("app.rs", "A").unwrap();
    ws.edit(
        "card-A",
        "app.rs",
        "A",
        "pub fn add() -> i32 { 1 } // FIXED\n",
    )
    .unwrap();
    // An unrelated worker's dirty change makes the shared checkout pass.
    repo.write("parser.rs", "pub fn parse() -> usize { 1 } // FIXED\n");

    let command = "grep -q FIXED app.rs && grep -q FIXED parser.rs";
    let result = verify(&repo, &ws, "card-A", command).unwrap();
    assert_eq!(result.shared_tree, CheckOutcome::Passed);
    assert_eq!(result.candidate, CheckOutcome::Failed);
    assert!(
        result.dirty_false_positive,
        "clean verifier must expose the shared-tree false positive"
    );
}
