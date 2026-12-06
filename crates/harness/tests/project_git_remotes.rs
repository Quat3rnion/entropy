use harness::{auth::Role, controller::Controller, git_projects::locate, server::Api};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command, sync::Arc};

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn viewer_reads_all_local_remotes_without_credentials_or_rewrites() {
    let root = Controller::scratch("project-git-remotes");
    let ctl = Controller::open_fixture(&root, 1).unwrap();
    let checkout = root.join("checkout");
    fs::create_dir(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    let project = ctl.board.create_project("demo").unwrap();
    locate(&ctl.board, &project.id, checkout.to_str().unwrap()).unwrap();
    let config = checkout.join(".git/config");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(
        r#"
[remote "origin"]
    url = https://encoded%40user:encrypted%3Asecret@git.example.test/team/project.git?token=secret#private
    url = ssh://account@git.example.test:2222/team/project.git
    pushurl = git@push.example.test:team/project.git
    pushurl = https://account:secret@backup.example.test/team/project.git?auth=more-secret
[remote "github"]
    url = git@github.com:team/project.git
    pushurl = https://reset.example.test/team/project.git
    pushurl =
[remote "hidden"]
    url = ext::custom-helper private-data
    url = /home/private-user/repo
    url = file:///home/private-user/repo
    url = https://example.test/team/repo%1b%5b31m
    url = "https://example.test/team/repo\nsecret"
    url = https:/malformed.example.test/secret
[remote "fetch.only"]
    fetch = +refs/heads/*:refs/remotes/fetch.only/*
[include]
    path = included-remotes
[url "https://rewrite.example.test/"]
    insteadOf = git@github.com:
"#,
    );
    fs::write(&config, &text).unwrap();
    fs::write(
        checkout.join(".git/included-remotes"),
        // Even a malformed include must not be read during checkout validation.
        "[remote \"included\"]\nurl = https://included.example.test/example.git\n[!!\n",
    )
    .unwrap();
    ctl.auth.setup_owner("owner", "fixture-pass").unwrap();
    ctl.auth.set_required(true).unwrap();
    ctl.auth
        .set_password("viewer", Role::Viewer, "fixture-pass")
        .unwrap();
    let viewer = ctl
        .auth
        .authenticate("viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    let api = Api::new(Arc::new(ctl));
    let path = format!("/api/projects/{}/git/remotes", project.id);
    assert_eq!(api.handle("GET", &path, "").0, 401);
    let (status, body) = api.handle_with_auth("GET", &path, "", Some(&viewer.token));
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"remotes": [
            {"name":"fetch.only", "fetch":[], "push":[]},
            {"name":"github", "fetch":["github.com:team/project.git"], "push":["github.com:team/project.git"]},
            {"name":"hidden", "fetch":vec!["[hidden]"; 6], "push":vec!["[hidden]"; 6]},
            {"name":"origin",
             "fetch":["https://git.example.test/team/project.git", "ssh://git.example.test:2222/team/project.git"],
             "push":["push.example.test:team/project.git", "https://backup.example.test/team/project.git"]}
        ]})
    );
    assert_eq!(fs::read_to_string(config).unwrap(), text);
}

#[test]
fn empty_checkout_is_not_the_same_as_an_unavailable_checkout() {
    let root = Controller::scratch("project-remotes-availability");
    let ctl = Controller::open_fixture(&root, 1).unwrap();
    let checkout = root.join("checkout");
    let child = checkout.join("child");
    fs::create_dir_all(&child).unwrap();
    git(&checkout, &["init", "-q"]);
    let project = ctl.board.create_project("demo").unwrap();
    let api = Api::new(Arc::new(ctl));
    let board = &api.controller.board;
    let path = format!("/api/projects/{}/git/remotes", project.id);
    assert_eq!(api.handle("GET", &path, "").0, 404);
    locate(board, &project.id, checkout.to_str().unwrap()).unwrap();
    let (status, body) = api.handle("GET", &path, "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"remotes":[]})
    );
    git(
        &checkout,
        &[
            "config",
            "remote.origin.url",
            "https://parent.example.test/team/project.git",
        ],
    );
    locate(board, &project.id, child.to_str().unwrap()).unwrap();
    let (status, body) = api.handle("GET", &path, "");
    assert_eq!(status, 404, "{body}");
    assert!(!body.contains("parent.example.test"));
    fs::remove_dir(&child).unwrap();
    assert_eq!(api.handle("GET", &path, "").0, 404);

    locate(board, &project.id, checkout.to_str().unwrap()).unwrap();
    let config = checkout.join(".git/config");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("[core]\nworktree = ../..\n");
    fs::write(&config, text).unwrap();
    assert_eq!(api.handle("GET", &path, "").0, 404);
}

#[test]
fn linked_worktree_reads_its_common_config_but_rejects_other_gitdir_pointers() {
    let root = Controller::scratch("project-remotes-worktree");
    let ctl = Controller::open_fixture(&root, 1).unwrap();
    let checkout = root.join("checkout");
    let linked = root.join("linked");
    fs::create_dir(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    git(
        &checkout,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            "initial",
            "--allow-empty",
        ],
    );
    git(
        &checkout,
        &["worktree", "add", "-q", linked.to_str().unwrap()],
    );
    git(
        &checkout,
        &[
            "config",
            "remote.origin.url",
            "https://example.test/team/project.git",
        ],
    );
    let project = ctl.board.create_project("demo").unwrap();
    locate(&ctl.board, &project.id, linked.to_str().unwrap()).unwrap();
    let api = Api::new(Arc::new(ctl));
    let path = format!("/api/projects/{}/git/remotes", project.id);
    let (status, body) = api.handle("GET", &path, "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"remotes":[{"name":"origin","fetch":["https://example.test/team/project.git"],"push":["https://example.test/team/project.git"]}]})
    );

    let marker = linked.join(".git");
    let original = fs::read_to_string(&marker).unwrap();
    // Pointing at a valid repo directly must not expose its config.
    fs::write(
        &marker,
        format!("gitdir: {}\n", checkout.join(".git").display()),
    )
    .unwrap();
    assert_eq!(api.handle("GET", &path, "").0, 404);
    fs::write(marker, original).unwrap();

    git(&checkout, &["config", "extensions.worktreeConfig", "true"]);
    git(
        &linked,
        &[
            "config",
            "--worktree",
            "remote.in-worktree.url",
            "https://ignored.example.test/team/project.git",
        ],
    );
    assert_eq!(api.handle("GET", &path, ""), (200, body));

    #[cfg(unix)]
    {
        let external_config = root.join("external-config");
        let config = checkout.join(".git/config");
        fs::rename(&config, &external_config).unwrap();
        std::os::unix::fs::symlink(external_config, config).unwrap();
        assert_eq!(api.handle("GET", &path, "").0, 404);
    }
}
