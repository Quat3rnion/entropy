//! A failed SSH clone must not leave an enrolled project behind.

use harness::board::Board;
use harness::git_projects::clone;
use harness::types::scratch_root;
use uuid::Uuid;

#[test]
fn failed_clone_removes_the_temporary_project() {
    // Force the SSH transport to fail immediately without a network call.
    std::env::set_var("GIT_SSH_COMMAND", "false");
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let db = root.join(format!("m14-rollback-{}.db", Uuid::new_v4()));
    let board = Board::open(&db).unwrap();
    assert!(board.projects().unwrap().is_empty());

    let result = clone(&board, "doomed", "git@invalid.example:org/repo.git");
    assert!(result.is_err());
    assert!(
        board.projects().unwrap().is_empty(),
        "failed clone must not leave a project record"
    );
    std::fs::remove_file(&db).ok();
}
