use super::WorktreeGuard;
use crate::fixture::DisposableRepo;
use std::time::Duration;

/// An entry that `git worktree add` of another process has not finished.
fn half_written(repo: &DisposableRepo) -> std::path::PathBuf {
    let entry = repo.root.join(".git/worktrees/other");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("gitdir"), "/nowhere/.git\n").unwrap();
    std::fs::write(entry.join("HEAD"), "ref: refs/heads/other\n").unwrap();
    std::fs::write(entry.join("commondir"), "").unwrap();
    entry
}

fn branch_exists(repo: &DisposableRepo, branch: &str) -> bool {
    repo.git(&[
        "show-ref",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch}"),
    ])
    .status
    .success()
}

#[test]
fn worktrees_of_one_repository_do_not_meet_a_half_written_entry() {
    let repo = DisposableRepo::new("worktree-turn");
    let done = std::sync::atomic::AtomicBool::new(false);
    let failures: Vec<String> = std::thread::scope(|scope| {
        // A reader of the list, which is not tried again after a failure.
        let reader = scope.spawn(|| {
            let mut failures = Vec::new();
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                let listed = repo.git(&["worktree", "list", "--porcelain"]);
                if !listed.status.success() {
                    failures.push(String::from_utf8_lossy(&listed.stderr).into_owned());
                }
            }
            failures
        });
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                let repo = &repo;
                scope.spawn(move || {
                    let mut failures = Vec::new();
                    for round in 0..25 {
                        let card = format!("turn-{thread}-{round}");
                        match WorktreeGuard::create(&repo.root, "turn", &card, None) {
                            Ok(guard) => assert!(guard.root.join("app.rs").is_file()),
                            Err(error) => failures.push(error.to_string()),
                        }
                    }
                    failures
                })
            })
            .collect();
        let mut failures: Vec<String> = threads
            .into_iter()
            .flat_map(|thread| thread.join().unwrap())
            .collect();
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        failures.extend(reader.join().unwrap());
        failures
    });
    assert!(
        failures.is_empty(),
        "{} commands failed, the first: {}",
        failures.len(),
        failures[0]
    );
}

#[test]
fn a_worktree_is_added_when_another_process_finishes_its_entry() {
    let repo = DisposableRepo::new("worktree-retry");
    let entry = half_written(&repo);
    let other = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        std::fs::remove_dir_all(entry).unwrap();
    });
    let guard = WorktreeGuard::create(&repo.root, "retry", "card", None);
    other.join().unwrap();
    let guard = guard.unwrap_or_else(|error| panic!("{error}"));
    assert!(guard.root.join("app.rs").is_file());
    assert!(branch_exists(&repo, "entropy/card"));
}

#[test]
fn a_failed_worktree_add_leaves_no_branch_of_its_own() {
    let repo = DisposableRepo::new("worktree-leftover");
    repo.git_ok(&["branch", "entropy/kept"]);
    let entry = half_written(&repo);
    assert!(WorktreeGuard::create(&repo.root, "left", "new", None).is_err());
    assert!(WorktreeGuard::create(&repo.root, "left", "kept", None).is_err());
    std::fs::remove_dir_all(entry).unwrap();
    assert!(!branch_exists(&repo, "entropy/new"));
    assert!(branch_exists(&repo, "entropy/kept"));
}

#[test]
fn a_linked_worktree_shares_the_turn_of_its_repository() {
    let repo = DisposableRepo::new("worktree-key");
    let linked = WorktreeGuard::create(&repo.root, "key", "card", None).unwrap();
    let (send, taken) = std::sync::mpsc::channel();
    let other = super::worktree_turn(&repo.root, || {
        let linked = linked.root.clone();
        let other = std::thread::spawn(move || {
            super::worktree_turn(&linked, || send.send(()).unwrap());
        });
        assert!(taken.recv_timeout(Duration::from_millis(500)).is_err());
        other
    });
    taken.recv_timeout(Duration::from_secs(60)).unwrap();
    other.join().unwrap();
}
