//! Removal of a card worktree: the checkout and its Git record go, the branch
//! and its commits stay, and the card can get a worktree again.

use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

struct Fixture {
    repo: DisposableRepo,
    api: Api,
    card: String,
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Entropy",
            "-c",
            "user.email=e@entropy.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

impl Fixture {
    fn new(label: &str) -> Self {
        let repo = DisposableRepo::new(label);
        git(
            &repo.root,
            &["commit", "-q", "--allow-empty", "-m", "baseline"],
        );
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch(label), 1).unwrap());
        let project = controller.board.create_project("demo").unwrap();
        harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project.id, "Worktree task", "body", 3, &[])
            .unwrap()
            .id;
        Self {
            repo,
            api: Api::new(controller),
            card,
        }
    }

    fn request(&self, method: &str, query: &str) -> (u16, Value) {
        let (status, body) = self.api.handle(
            method,
            &format!("/api/cards/{}/worktree{query}", self.card),
            "",
        );
        (status, serde_json::from_str(&body).unwrap())
    }

    fn provision(&self) -> PathBuf {
        let (status, body) = self.request("GET", "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["branch"], self.branch());
        PathBuf::from(body["path"].as_str().unwrap())
    }

    fn branch(&self) -> String {
        format!("entropy/{}", self.card)
    }

    fn registered(&self) -> bool {
        git(&self.repo.root, &["worktree", "list", "--porcelain"])
            .contains(&format!("refs/heads/{}", self.branch()))
    }
}

#[test]
fn removal_keeps_the_commits_and_the_card_can_get_a_worktree_again() {
    let f = Fixture::new("wt-remove-again");
    let main_branch = git(&f.repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let main_head = git(&f.repo.root, &["rev-parse", "HEAD"]);
    let first = f.provision();
    std::fs::write(first.join("work.txt"), "card work\n").unwrap();
    git(&first, &["add", "work.txt"]);
    git(&first, &["commit", "-q", "-m", "card work"]);
    let commit = git(&first, &["rev-parse", "HEAD"]);

    let (status, body) = f.request("DELETE", "");
    assert_eq!(status, 200, "{body}");
    assert!(!first.exists());
    assert!(!f.registered(), "Git still lists the removed worktree");
    assert_eq!(
        git(&f.repo.root, &["rev-parse", &f.branch()]),
        commit,
        "the branch and its commit stay"
    );

    let second = f.provision();
    assert_ne!(first, second);
    assert_eq!(git(&second, &["rev-parse", "HEAD"]), commit);
    assert_eq!(
        git(&second, &["rev-parse", "--abbrev-ref", "HEAD"]),
        f.branch(),
        "new commits go to the card branch"
    );
    assert_eq!(git(&second, &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read_to_string(second.join("work.txt")).unwrap(),
        "card work\n"
    );
    assert_eq!(
        git(&f.repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        main_branch
    );
    assert_eq!(git(&f.repo.root, &["rev-parse", "HEAD"]), main_head);
    assert_eq!(f.request("DELETE", "").0, 200);
}

#[test]
fn a_worktree_that_an_older_release_left_registered_is_replaced_or_removed() {
    let f = Fixture::new("wt-remove-stale");
    let stale = f.repo.root.with_extension("stale-worktree");
    let register = || {
        git(
            &f.repo.root,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                &f.branch(),
                stale.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&stale).unwrap();
        assert!(f.registered());
    };
    register();
    let path = f.provision();
    assert!(path.is_dir());
    assert_eq!(f.request("DELETE", "").0, 200);

    register();
    let (status, body) = f.request("DELETE", "");
    assert_eq!(status, 200, "{body}");
    assert!(!f.registered());
}

#[test]
fn removal_refuses_uncommitted_files_and_an_unreadable_state() {
    let f = Fixture::new("wt-remove-refuse");
    let path = f.provision();
    std::fs::write(path.join("draft.txt"), "draft").unwrap();
    let (status, body) = f.request("DELETE", "");
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("1 uncommitted"));

    // A Git setting that hides new files does not make them safe to delete.
    git(&path, &["config", "status.showUntrackedFiles", "no"]);
    let (status, body) = f.request("DELETE", "");
    assert_eq!(status, 400, "{body}");
    assert!(path.join("draft.txt").exists());

    // The state of the files is not known, so they are not deleted.
    let link = std::fs::read(path.join(".git")).unwrap();
    std::fs::write(path.join(".git"), "gitdir: /nonexistent\n").unwrap();
    let (status, body) = f.request("DELETE", "");
    assert_eq!(status, 400, "{body}");
    assert!(path.join("draft.txt").exists());
    std::fs::write(path.join(".git"), link).unwrap();
    assert_eq!(f.request("DELETE", "?force=1").0, 200);
    assert!(!path.exists());
}

#[test]
fn a_refusal_of_git_is_reported_and_keeps_the_worktree() {
    let f = Fixture::new("wt-remove-locked");
    let path = f.provision();
    git(&f.repo.root, &["worktree", "lock", path.to_str().unwrap()]);
    let (status, body) = f.request("DELETE", "");
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("locked"), "{body}");
    assert!(path.is_dir());
    git(
        &f.repo.root,
        &["worktree", "unlock", path.to_str().unwrap()],
    );
    assert_eq!(f.provision(), path, "the record stays");
    assert_eq!(f.request("DELETE", "").0, 200);
}

#[test]
fn removal_refuses_commits_that_are_on_no_branch() {
    let f = Fixture::new("wt-remove-detached");
    let path = f.provision();
    git(&path, &["checkout", "-q", "--detach"]);
    assert_eq!(git(&path, &["status", "--porcelain"]), "");
    git(
        &path,
        &["commit", "-q", "--allow-empty", "-m", "loose work"],
    );
    let (status, body) = f.request("DELETE", "");
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("on no branch"));
    git(&path, &["branch", "kept"]);
    assert_eq!(f.request("DELETE", "").0, 200);
}
