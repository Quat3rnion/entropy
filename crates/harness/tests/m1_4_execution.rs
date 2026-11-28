//! M1.4 acceptance: shared-tree default, selectable worktrees, and child
//! processes confined to claimed paths or isolated in a worktree.

use harness::execution::{Isolation, ManagedProcess, WorkspaceMode, WorktreeGuard};
use harness::fixture::DisposableRepo;
use harness::workspace::Workspace;

const FORMATTER: &str =
    "printf '// fmt app\\n' >> app.rs; printf '// fmt parser\\n' >> parser.rs; printf '// fmt config\\n' >> config.rs";

#[test]
fn shared_tree_is_the_default() {
    assert_eq!(WorkspaceMode::default(), WorkspaceMode::SharedTree);
}

#[test]
fn confined_process_applies_only_claimed_paths_and_keeps_human_edit() {
    let repo = DisposableRepo::new("m1-4-confined");
    let ws = Workspace::new(repo.root.clone());
    ws.claim("app.rs", "A").unwrap();
    let human = repo.read("config.rs");
    let parser_before = repo.read("parser.rs");

    let outcome = ManagedProcess::new(&ws, "card-A", "A")
        .allow_path("app.rs")
        .run("sh", &["-c", FORMATTER])
        .unwrap();

    assert_eq!(outcome.isolation, Isolation::Confined);
    assert_eq!(outcome.exit_status, 0);
    assert!(outcome.applied_paths.contains(&"app.rs".to_string()));
    assert!(outcome.denied_paths.contains(&"parser.rs".to_string()));
    assert!(outcome.denied_paths.contains(&"config.rs".to_string()));
    assert_eq!(repo.read("config.rs"), human, "maintainer edit preserved");
    assert_eq!(repo.read("parser.rs"), parser_before);
    assert_eq!(ws.deltas_for("card-A").len(), 1);
}

#[test]
fn broad_writer_runs_in_an_isolated_worktree() {
    let repo = DisposableRepo::new("m1-4-isolated");
    let ws = Workspace::new(repo.root.clone());
    ws.claim("app.rs", "A").unwrap();
    let human = repo.read("config.rs");
    let parser_before = repo.read("parser.rs");

    let outcome = ManagedProcess::new(&ws, "card-A", "A")
        .allow_path("app.rs")
        .with_isolation(Isolation::IsolatedWorktree)
        .run("sh", &["-c", FORMATTER])
        .unwrap();

    assert_eq!(outcome.isolation, Isolation::IsolatedWorktree);
    assert!(outcome.applied_paths.contains(&"app.rs".to_string()));
    assert_eq!(repo.read("config.rs"), human);
    assert_eq!(repo.read("parser.rs"), parser_before);
    assert!(repo.read("app.rs").contains("// fmt app"));
    assert_eq!(ws.deltas_for("card-A").len(), 1);
}

#[test]
fn exclusive_window_uses_the_same_confinement() {
    let repo = DisposableRepo::new("m1-4-exclusive");
    let ws = Workspace::new(repo.root.clone());
    ws.claim("parser.rs", "A").unwrap();

    let outcome = ManagedProcess::new(&ws, "card-A", "A")
        .allow_path("parser.rs")
        .with_isolation(Isolation::Exclusive)
        .run("sh", &["-c", "printf '// fmt\\n' >> parser.rs"])
        .unwrap();

    assert_eq!(outcome.isolation, Isolation::Exclusive);
    assert!(outcome.applied_paths.contains(&"parser.rs".to_string()));
    assert!(outcome.denied_paths.is_empty());
}

#[test]
fn card_worktree_is_created_from_the_same_revision_and_removed() {
    let repo = DisposableRepo::new("m1-4-worktree");
    let guard = WorktreeGuard::create(&repo.root, "demo", "card-1").unwrap();
    assert!(guard.root.join("app.rs").exists());
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&guard.root)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(head.stdout).unwrap().trim(),
        repo.head()
    );
    let path = guard.root.clone();
    drop(guard);
    assert!(!path.exists(), "worktree must be removed on drop");
}
