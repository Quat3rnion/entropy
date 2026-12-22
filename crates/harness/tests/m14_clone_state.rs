//! A cloned checkout is permanent: it lives in the controller state directory,
//! and a failed clone leaves no project.

#![cfg(unix)]

use harness::board::Board;
use harness::git_projects::clone;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

// One test: it changes process environment variables.
#[test]
fn clones_live_in_state_and_every_failure_removes_the_project() {
    let root = std::env::temp_dir().join(format!("m14-state-{}", uuid::Uuid::new_v4()));
    let state = root.join("state");
    let origin = root.join("origin");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "-q"]);
    git(&origin, &["commit", "-q", "--allow-empty", "-m", "base"]);
    // Runs the remote command locally in place of SSH.
    let ssh = root.join("ssh");
    std::fs::write(
        &ssh,
        "#!/bin/sh\neval \"last=\\${$#}\"\nexec sh -c \"$last\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::env::set_var("GIT_SSH_COMMAND", &ssh);
    std::env::set_var("GIT_SSH_VARIANT", "simple");
    let url = format!("git@example.invalid:{}", origin.display());
    let board = Board::open(&state.join("board.db")).unwrap();

    let project = clone(&board, "kept", &url).unwrap();
    let directory = std::path::PathBuf::from(project.directory.unwrap());
    assert_eq!(
        directory,
        state
            .canonicalize()
            .unwrap()
            .join("projects")
            .join(&project.id)
    );
    assert!(directory.join(".git").is_dir());

    // The last step fails: the row and the checkout go away.
    let db = rusqlite::Connection::open(state.join("board.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_location BEFORE UPDATE OF directory ON projects
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    assert!(clone(&board, "doomed", &url).is_err());
    assert_eq!(board.projects().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_dir(state.join("projects")).unwrap().count(),
        1
    );
    db.execute_batch("DROP TRIGGER refuse_location").unwrap();

    // The target directory cannot be created.
    std::fs::remove_dir_all(state.join("projects")).unwrap();
    std::fs::write(state.join("projects"), "not a directory").unwrap();
    let file = root.join("file");
    std::fs::write(&file, "x").unwrap();
    std::env::set_var("TMPDIR", &file);
    assert!(clone(&board, "blocked", &url).is_err());
    assert_eq!(board.projects().unwrap().len(), 1);

    std::fs::remove_dir_all(root).unwrap();
}
