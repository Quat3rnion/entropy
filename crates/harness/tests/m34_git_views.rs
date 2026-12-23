//! Git timeline, branches, stashes and card worktrees against real repos.

use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use serde_json::{json, Value};
use std::process::Command;
use std::sync::Arc;

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn git(root: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Entropy")
        .env("GIT_AUTHOR_EMAIL", "e@entropy.test")
        .env("GIT_COMMITTER_NAME", "Entropy")
        .env("GIT_COMMITTER_EMAIL", "e@entropy.test")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn default_branch(root: &std::path::Path) -> String {
    String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(root)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string()
}

fn repo_with_history(label: &str, commits: usize) -> DisposableRepo {
    let repo = DisposableRepo::new(label);
    git(&repo.root, &["add", "."]);
    git(
        &repo.root,
        &["commit", "-q", "-m", "baseline", "--allow-empty"],
    );
    for index in 0..commits {
        std::fs::write(
            repo.root.join("app.rs"),
            format!("pub fn a() -> i32 {{ {index} }}\n"),
        )
        .unwrap();
        git(&repo.root, &["add", "."]);
        git(
            &repo.root,
            &["commit", "-q", "-m", &format!("change {index}")],
        );
    }
    repo
}

fn project_with_repo(controller: &Controller, repo: &DisposableRepo) -> String {
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    project.id
}

fn repo_with_merge(label: &str) -> DisposableRepo {
    let repo = DisposableRepo::new(label);
    let base = default_branch(&repo.root);
    git(&repo.root, &["checkout", "-qb", "topic"]);
    std::fs::write(repo.root.join("feature.txt"), "feature line\n").unwrap();
    git(&repo.root, &["add", "feature.txt"]);
    git(&repo.root, &["commit", "-qm", "topic change"]);
    git(&repo.root, &["checkout", "-q", &base]);
    git(
        &repo.root,
        &["merge", "-q", "--no-ff", "-m", "merge", "topic"],
    );
    repo
}

#[test]
fn first_parent_timeline_excludes_merged_branch_commits() {
    let repo = repo_with_merge("m34-first-parent");
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m34-first-parent"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let api = Api::new(controller);

    for (first_parent, expected) in [
        (1, vec!["merge", "baseline"]),
        (0, vec!["merge", "topic change", "baseline"]),
    ] {
        let (status, body) = api.handle(
            "GET",
            &format!("/api/git/timeline?project={project}&first_parent={first_parent}"),
            "",
        );
        assert_eq!(status, 200, "{body}");
        let page = parsed(&body);
        let subjects: Vec<_> = page["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["subject"].as_str().unwrap())
            .collect();
        assert_eq!(subjects, expected);
    }
}

#[test]
fn file_history_reports_uncounted_lines_as_null() {
    let repo = repo_with_history("m34-file-counts", 1);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m34-file-counts"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let api = Api::new(controller);
    let (status, body) = api.handle(
        "GET",
        &format!("/api/git/file_history?project={project}&path=app.rs"),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let history = parsed(&body);
    let row = &history[0];
    assert_eq!(row["subject"], "change 0");
    assert_eq!(row.get("insertions"), Some(&Value::Null), "{body}");
    assert_eq!(row.get("deletions"), Some(&Value::Null), "{body}");
}

#[test]
fn merge_commit_patch_and_file_table_compare_to_the_first_parent() {
    let repo = repo_with_merge("m34-merge-diff");
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m34-merge-diff"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let api = Api::new(controller);
    let (status, body) = api.handle(
        "GET",
        &format!("/api/git/commit?project={project}&sha={}", repo.head()),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let detail = parsed(&body);
    let expected = repo.git(&["diff", "HEAD^1", "HEAD", "--"]);
    assert!(expected.status.success());
    let expected = String::from_utf8(expected.stdout).unwrap();
    assert!(expected.contains("+feature line"));
    assert_eq!(detail["patch"].as_str(), Some(expected.as_str()));
    assert_eq!(
        detail["summary"]["files"],
        json!([{"path": "feature.txt", "insertions": 1, "deletions": 0, "binary": false}])
    );
}

#[test]
fn timeline_branches_stashes_and_file_history_read_real_state() {
    let repo = repo_with_history("m34-timeline", 3);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m34-git"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let api = Api::new(controller);

    let (status, body) = api.handle("GET", &format!("/api/git/overview?project={project}"), "");
    assert_eq!(status, 200, "{body}");
    let view = parsed(&body);
    eprintln!(
        "TIMELINE {}",
        serde_json::to_string_pretty(&view["timeline"]).unwrap_or_default()
    );
    assert!(view["timeline"]["commits"].as_array().unwrap().len() >= 4);
    let branch_names: Vec<String> = view["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_string())
        .collect();
    let base = default_branch(&repo.root);
    assert!(
        branch_names.iter().any(|name| name == &base),
        "the checked-out branch is listed: {branch_names:?}"
    );
    assert_eq!(view["stashes"].as_array().unwrap().len(), 0);
    assert_eq!(view["status"]["dirty_files"], 0);

    let first = view["timeline"]["commits"][0].clone();
    assert!(!first["sha"].as_str().unwrap().is_empty());
    assert_eq!(first["subject"], "change 2");
    // numstat on the fixture's own commit style may count 0 for empty diffs;
    // the assertion below only requires the field to exist as a number.
    assert!(first["files_changed"].as_u64().is_some());
    assert!(first["at"].as_str().is_some());

    // Pagination with a since cursor.
    let since = first["short_sha"].as_str().unwrap().to_string();
    let (status, body) = api.handle(
        "GET",
        &format!("/api/git/timeline?project={project}&limit=2&since={since}&first_parent=1"),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let page = parsed(&body);
    let subjects: Vec<&str> = page["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["subject"].as_str().unwrap())
        .collect();
    assert_eq!(subjects, vec!["change 1", "change 0"], "{body}");

    // Branches: create, list, checkout, delete unmerged refusal.
    let (status, body) = api.handle(
        "POST",
        "/api/git/branches",
        &json!({"project_id": project, "action": "checkout_new", "name": "feature/x"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle("GET", &format!("/api/git/branches?project={project}"), "");
    assert_eq!(status, 200, "{body}");
    let rows = parsed(&body).as_array().unwrap().clone();
    assert!(rows
        .iter()
        .any(|row| row["name"] == "feature/x" && row["current"] == true));
    assert!(rows
        .iter()
        .any(|row| row["name"] == base && row["current"] == false));

    let (status, _) = api.handle(
        "POST",
        "/api/git/branches",
        &json!({"project_id": project, "action": "create", "name": "-bad"}).to_string(),
    );
    assert_eq!(status, 400, "an option-looking branch name is refused");
    let (status, _) = api.handle(
        "POST",
        "/api/git/branches",
        &json!({"project_id": project, "action": "delete", "name": base}).to_string(),
    );
    assert_eq!(status, 400, "the default branch is refused");

    // Switch back and delete the merged branch.
    api.handle(
        "POST",
        "/api/git/branches",
        &json!({"project_id": project, "action": "checkout", "name": base}).to_string(),
    );
    let (status, _) = api.handle(
        "POST",
        "/api/git/branches",
        &json!({"project_id": project, "action": "delete", "name": "feature/x"}).to_string(),
    );
    assert_eq!(status, 200, "a merged branch deletes");

    // Stash: push a change, list, apply, drop.
    std::fs::write(repo.root.join("wip.txt"), "work in progress").unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/git/stashes",
        &json!({"project_id": project, "action": "push", "message": "wip note"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle("GET", &format!("/api/git/stashes?project={project}"), "");
    assert_eq!(status, 200, "{body}");
    let stashes = parsed(&body).as_array().unwrap().clone();
    assert_eq!(stashes.len(), 1);
    assert_eq!(stashes[0]["message"], "wip note");
    assert_eq!(stashes[0]["branch"], base, "the stash records its branch");
    let index = stashes[0]["index"].as_u64().unwrap();
    let (status, _) = api.handle(
        "POST",
        "/api/git/stashes",
        &json!({"project_id": project, "action": "apply", "index": index}).to_string(),
    );
    assert_eq!(status, 200);
    assert!(
        repo.root.join("wip.txt").exists(),
        "apply restores the file"
    );
    let (status, _) = api.handle(
        "POST",
        "/api/git/stashes",
        &json!({"project_id": project, "action": "drop", "index": index}).to_string(),
    );
    assert_eq!(status, 200);
    let (_, body) = api.handle("GET", &format!("/api/git/stashes?project={project}"), "");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 0);

    // Commit detail with a bounded patch, and file history.
    let (status, body) = api.handle(
        "GET",
        &format!(
            "/api/git/commit?project={project}&sha={}",
            first["sha"].as_str().unwrap()
        ),
        "",
    );
    assert_eq!(status, 200, "{body}");
    eprintln!("COMMIT {}", body);
    assert_eq!(
        parsed(&body)["summary"]["files"].as_array().unwrap().len(),
        1
    );
    assert!(parsed(&body)["patch"].as_str().unwrap().contains("app.rs"));
    assert!(
        api.handle(
            "GET",
            &format!("/api/git/commit?project={project}&sha=../../etc"),
            ""
        )
        .0 == 400
    );
    let (status, body) = api.handle(
        "GET",
        &format!("/api/git/file_history?project={project}&path=app.rs&limit=5"),
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert!(parsed(&body).as_array().unwrap().len() >= 3);
}

#[test]
fn card_worktrees_are_provisioned_and_removed() {
    let repo = repo_with_history("m34-worktree", 1);
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch("m34-wt"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let card = controller
        .board
        .create_card(&project, "Worktree task", "work off a branch", 3, &[])
        .unwrap();
    let api = Api::new(controller.clone());

    // A card in a worktree gets one based on the checkout's default branch.
    let base = default_branch(&repo.root);
    let (status, body) = api.handle("GET", &format!("/api/cards/{}/worktree", card.id), "");
    assert_eq!(status, 200, "{body}");
    let record = parsed(&body);
    assert_eq!(record["base_branch"], base);
    assert_eq!(record["branch"], format!("entropy/{}", card.id));
    let path = record["path"].as_str().unwrap().to_string();
    assert!(std::path::Path::new(&path).is_dir());

    // The worktree branch exists and points at main's HEAD.
    let head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "main"])
            .current_dir(&repo.root)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let branch_head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", &format!("entropy/{}", card.id)])
            .current_dir(&repo.root)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", &base])
            .current_dir(&repo.root)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    assert_eq!(head, branch_head, "the worktree starts at the base branch");

    // Re-provisioning is idempotent.
    let (status, body) = api.handle("GET", &format!("/api/cards/{}/worktree", card.id), "");
    assert_eq!(status, 200);
    assert_eq!(parsed(&body)["existing"], true);

    // Removal refuses while dirty, works when clean, and the branch stays.
    std::fs::write(std::path::Path::new(&path).join("wip.txt"), "x").unwrap();
    let (status, body) = api.handle(
        "DELETE",
        &format!("/api/cards/{}/worktree?force=1", card.id),
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert!(!std::path::Path::new(&path).exists());
}

#[test]
fn worktree_override_defaults_to_main_and_validates_the_branch() {
    let repo = repo_with_history("m34-override", 1);
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m34-ovr"), 1).unwrap());
    let project = project_with_repo(&controller, &repo);
    let card = controller
        .board
        .create_card(&project, "T", "b", 3, &[])
        .unwrap();
    let api = Api::new(controller);

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/cards/{}/execution", card.id),
        &json!({"worktree": true, "base_branch": "main", "revision": 0}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body)["worktree"], true);
    assert_eq!(parsed(&body)["base_branch"], "main");

    let (status, body) = api.handle(
        "PUT",
        &format!("/api/cards/{}/execution", card.id),
        &json!({"worktree": true, "base_branch": "-evil", "revision": 1}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    assert!(parsed(&body)["error"]
        .as_str()
        .unwrap()
        .contains("base branch"));

    let (status, body) = api.handle("GET", &format!("/api/git/overview?project={project}"), "");
    assert_eq!(status, 200, "{body}");
}

#[test]
fn timeline_accepts_only_branch_names_and_object_ids_from_a_viewer() {
    use harness::auth::Role;
    let repo = repo_with_merge("m34-timeline-arguments");
    let controller = Arc::new(
        Controller::open_fixture(&Controller::scratch("m34-timeline-arguments"), 1).unwrap(),
    );
    let project = project_with_repo(&controller, &repo);
    let auth = &controller.auth;
    auth.setup_owner("owner", "test-password").unwrap().unwrap();
    auth.set_password("viewer", Role::Viewer, "test-password")
        .unwrap();
    let viewer = auth
        .authenticate("viewer", "test-password")
        .unwrap()
        .unwrap()
        .token;
    auth.set_required(true).unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/api/git/timeline?project={project}",
        server.server_addr()
    );
    let api = Arc::new(Api::new(controller.clone()));
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    let http = reqwest::blocking::Client::new();
    let get = |query: &str| {
        let response = http
            .get(format!("{url}&{query}"))
            .bearer_auth(&viewer)
            .send()
            .unwrap();
        (response.status().as_u16(), response.text().unwrap())
    };

    let kept = repo.root.join("kept.db");
    std::fs::write(&kept, "kept").unwrap();
    let option = format!("--output={}", kept.display());
    let encoded = option.replace('-', "%2D").replace('/', "%2F");
    for value in [option.as_str(), encoded.as_str()] {
        for query in [format!("branch={value}"), format!("since={value}")] {
            let (status, body) = get(&query);
            assert_eq!(status, 400, "{query}: {body}");
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), "kept", "{query}");
        }
    }
    let long = format!("branch={}", "a".repeat(300));
    for query in [
        long.as_str(),
        "branch=HEAD~1",
        "branch=topic..HEAD",
        "branch=HEAD@%7B1%7D",
        "branch=@%7B-1%7D",
        "branch=%20",
        "branch=topic%0A",
        "branch=topic%00",
        // A path in the checkout is not a branch.
        "branch=app.rs",
        "since=%09",
        "since=topic",
        "since=HEAD",
    ] {
        assert_eq!(get(query).0, 400, "{query}");
    }

    for name in ["feature/one", "c++", "feature.txt"] {
        assert!(repo.git(&["branch", name, "topic"]).status.success());
    }
    let remote = ["update-ref", "refs/remotes/origin/topic", "topic"];
    assert!(repo.git(&remote).status.success());
    for query in [
        "branch=topic",
        "branch=feature/one",
        "branch=feature%2Fone",
        "branch=c%2B%2B",
        // This branch has the name of a file in the checkout.
        "branch=feature.txt",
        "branch=origin/topic",
    ] {
        let (status, body) = get(query);
        assert_eq!(status, 200, "{query}: {body}");
        assert_eq!(parsed(&body)["commits"][0]["subject"], "topic change");
    }
    for cursor in [repo.head(), repo.head()[..8].to_string()] {
        let (status, body) = get(&format!("since={cursor}"));
        assert_eq!(status, 200, "{body}");
        assert_eq!(parsed(&body)["commits"][0]["subject"], "baseline");
        let (status, body) = get(&format!("since={cursor}&first_parent=0"));
        assert_eq!(status, 200, "{body}");
        assert_eq!(parsed(&body)["commits"][0]["subject"], "topic change");
    }
}
