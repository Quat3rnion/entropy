//! Projects have directories; SSH URLs are validated before Git runs.

use harness::board::Board;
use harness::controller::Controller;
use harness::git_projects::{locate, validate_ssh_url, GitProjectError};
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::process::Command;
use std::sync::Arc;
use uuid::Uuid;

fn make_repo(name: &str) -> std::path::PathBuf {
    let root = scratch_root().join(format!("{name}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@entropy.local"],
        vec!["config", "user.name", "Entropy Test"],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    root
}

fn enrollment_query(folder: &std::path::Path) -> String {
    format!(
        "/api/fs/enrollment?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("path", folder.to_str().unwrap())
            .finish()
    )
}

#[test]
fn ssh_urls_are_validated_without_shell_metacharacters_or_passwords() {
    assert!(validate_ssh_url("git@github.com:org/repo.git").is_ok());
    assert!(validate_ssh_url("ssh://git@git.lumina.software/org/repo.git").is_ok());
    assert!(matches!(
        validate_ssh_url("https://github.com/org/repo.git"),
        Err(GitProjectError::InvalidUrl(_))
    ));
    assert!(validate_ssh_url("git@host:repo; rm -rf /").is_err());
    assert!(validate_ssh_url("ssh://user:pass@host/repo").is_err());
}

#[test]
fn project_directory_and_remote_survive_reopen_and_api_reads() {
    let root = scratch_root();
    std::fs::create_dir_all(&root).unwrap();
    let db = root.join(format!("m14-project-{}.db", Uuid::new_v4()));
    let checkout = make_repo("m14-checkout");
    let id = {
        let board = Board::open(&db).unwrap();
        let project = board.create_project("demo").unwrap();
        let located = locate(&board, &project.id, checkout.to_str().unwrap()).unwrap();
        assert_eq!(
            located.directory.as_deref(),
            Some(checkout.canonicalize().unwrap().to_str().unwrap())
        );
        assert!(located.default_branch.is_some());
        project.id
    };
    {
        let reopened = Board::open(&db).unwrap();
        let project = reopened.project(&id).unwrap();
        assert!(project.directory.is_some());
        assert!(reopened.projects().unwrap().iter().any(|p| p.id == id));
    }
    std::fs::remove_file(&db).ok();

    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m14-api"), 1).unwrap());
    let api = Api::new(controller.clone());
    let (status, body) = api.handle("POST", "/api/projects", r#"{"name":"api demo"}"#);
    assert_eq!(status, 201);
    let created: Value = serde_json::from_str(&body).unwrap();
    let project_id = created["id"].as_str().unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{project_id}/location"),
        &json!({"directory": checkout.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let located: Value = serde_json::from_str(&body).unwrap();
    assert!(located["directory"]
        .as_str()
        .unwrap()
        .contains("m14-checkout"));

    let (status, body) = api.handle(
        "POST",
        "/api/projects/clone",
        &json!({"name":"bad","git_url":"https://example.test/repo.git"}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
}

#[test]
#[cfg(target_os = "linux")]
fn checkout_enrollment_creates_untracked_guidance_only_on_explicit_opt_in() {
    let folder = make_repo("m14-guidance-checkout");
    let root = Controller::scratch("m14-guidance-checkout");
    let mut controller = Controller::open_fixture(&root, 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![folder.clone()]);
    let project = controller
        .board
        .create_project("checkout guidance")
        .unwrap();
    let api = Api::new(Arc::new(controller));
    let route = format!("/api/projects/{}/location", project.id);
    let query = enrollment_query(&folder);
    let guidance = folder.join("AGENTS.md");
    let probe = |state| {
        let (status, body) = api.handle("GET", &query, "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"kind":"checkout", "agents_md":state})
        );
    };
    for payload in [
        json!({"directory":folder}),
        json!({"directory":folder,"create_agents_md":false}),
    ] {
        let (status, body) = api.handle("POST", &route, &payload.to_string());
        assert_eq!(status, 200, "{body}");
        assert!(!guidance.exists());
    }
    let (status, body) = api.handle(
        "POST",
        &route,
        &json!({"directory":folder,"create_agents_md":"true"}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    probe("missing");
    assert!(!guidance.exists());
    let (status, body) = api.handle(
        "POST",
        &route,
        &json!({"directory":folder,"create_agents_md":true}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["directory"],
        folder.to_str().unwrap()
    );
    let text = std::fs::read_to_string(&guidance).unwrap();
    assert!(text.starts_with("# Project guidance\n"));
    assert!(text.contains("README"));
    assert!(text.contains("verified"));
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(&folder)
            .output()
            .unwrap()
    };
    assert!(git(&["ls-files"]).stdout.is_empty());
    assert!(!git(&["rev-parse", "--verify", "HEAD"]).status.success());
    assert!(git(&["remote"]).stdout.is_empty());
    probe("existing");
}

#[test]
#[cfg(target_os = "linux")]
fn guidance_is_unavailable_under_a_group_writable_parent() {
    use std::os::unix::fs::PermissionsExt;

    let home = Controller::scratch("m14-guidance-shared-parent");
    let parent = home.join("shared");
    let checkout = parent.join("checkout");
    let plain = parent.join("plain");
    for folder in [&checkout, &plain] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let init = Command::new("git")
        .current_dir(&checkout)
        .args(["init", "--quiet"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o775)).unwrap();
    let mut controller = Controller::open_fixture(&home.join("state"), 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![home]);
    let project = controller.board.create_project("shared parent").unwrap();
    let api = Api::new(Arc::new(controller));
    let route = format!("/api/projects/{}/location", project.id);
    for (folder, kind, initialize_git) in [(&checkout, "checkout", false), (&plain, "plain", true)]
    {
        let (status, body) = api.handle("GET", &enrollment_query(folder), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"kind":kind})
        );
        let (status, body) = api.handle(
            "POST",
            &route,
            &json!({"directory":folder,"initialize_git":initialize_git,"create_agents_md":true})
                .to_string(),
        );
        assert_eq!(status, 400, "{body}");
        assert!(body.contains("Enroll without creating guidance."), "{body}");
        assert!(!folder.join("AGENTS.md").exists());
    }
    assert!(!plain.join(".git").exists());
    let (status, body) = api.handle("POST", &route, &json!({"directory":checkout}).to_string());
    assert_eq!(status, 200, "{body}");
    assert!(!checkout.join("AGENTS.md").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn enrollment_does_not_mask_existing_root_guidance() {
    let folder = make_repo("m14-guidance-fallback");
    std::fs::write(folder.join("CLAUDE.md"), "Keep this project guidance.").unwrap();
    let mut controller =
        Controller::open_fixture(&Controller::scratch("m14-guidance-fallback-state"), 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![folder.clone()]);
    let project = controller
        .board
        .create_project("fallback guidance")
        .unwrap();
    let api = Api::new(Arc::new(controller));
    let (status, body) = api.handle("GET", &enrollment_query(&folder), "");
    assert_eq!(status, 200, "{body}");
    assert!(serde_json::from_str::<Value>(&body)
        .unwrap()
        .get("agents_md")
        .is_none());
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{}/location", project.id),
        &json!({"directory":folder,"create_agents_md":true}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert!(!folder.join("AGENTS.md").exists());
    assert_eq!(
        std::fs::read_to_string(folder.join("CLAUDE.md")).unwrap(),
        "Keep this project guidance."
    );
}

#[test]
#[cfg(target_os = "linux")]
fn guidance_enrollment_preserves_every_existing_entry() {
    use std::os::unix::fs::{symlink, MetadataExt};

    let folder = make_repo("m14-guidance-existing");
    let outside = Controller::scratch("m14-guidance-targets");
    std::fs::create_dir_all(&outside).unwrap();
    let existing_target = outside.join("existing");
    let dangling_target = outside.join("missing");
    std::fs::write(&existing_target, "external bytes").unwrap();
    let guidance = folder.join("AGENTS.md");
    let mut controller = Controller::open_fixture(&outside.join("state"), 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![folder.clone()]);
    let project = controller
        .board
        .create_project("preserved guidance")
        .unwrap();
    let api = Api::new(Arc::new(controller));
    let route = format!("/api/projects/{}/location", project.id);
    let query = enrollment_query(&folder);
    let payload = json!({"directory":folder,"create_agents_md":true}).to_string();
    for kind in [
        "file",
        "symlink",
        "dangling",
        "hardlink",
        "fifo",
        "directory",
    ] {
        match kind {
            "file" => std::fs::write(&guidance, "local bytes").unwrap(),
            "symlink" => symlink(&existing_target, &guidance).unwrap(),
            "dangling" => symlink(&dangling_target, &guidance).unwrap(),
            "hardlink" => std::fs::hard_link(&existing_target, &guidance).unwrap(),
            "fifo" => rustix::fs::mknodat(
                rustix::fs::CWD,
                &guidance,
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::RUSR,
                0,
            )
            .unwrap(),
            "directory" => std::fs::create_dir(&guidance).unwrap(),
            _ => unreachable!(),
        }
        let before = std::fs::symlink_metadata(&guidance).unwrap();
        let (status, body) = api.handle("GET", &query, "");
        assert_eq!(status, 200, "{kind}: {body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["agents_md"],
            "existing"
        );
        let (status, body) = api.handle("POST", &route, &payload);
        assert_eq!(status, 200, "{kind}: {body}");
        let after = std::fs::symlink_metadata(&guidance).unwrap();
        assert_eq!(before.ino(), after.ino(), "{kind}");
        assert_eq!(before.mode(), after.mode(), "{kind}");
        assert_eq!(before.mtime_nsec(), after.mtime_nsec(), "{kind}");
        if kind == "file" {
            assert_eq!(std::fs::read_to_string(&guidance).unwrap(), "local bytes");
        }
        if kind == "directory" {
            assert_eq!(std::fs::read_dir(&guidance).unwrap().count(), 0);
            std::fs::remove_dir(&guidance).unwrap();
        } else {
            std::fs::remove_file(&guidance).unwrap();
        }
    }
    assert_eq!(
        std::fs::read_to_string(existing_target).unwrap(),
        "external bytes"
    );
    assert!(!dangling_target.exists());
}

#[test]
#[cfg(target_os = "linux")]
fn plain_folder_requires_separate_init_authority_and_can_retry_without_guidance() {
    let root = Controller::scratch("m14-guidance-plain");
    let state = root.join("state");
    let fresh = root.join("fresh");
    let pending = root.join("pending");
    for folder in [&fresh, &pending] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let open = || {
        let mut controller = Controller::open_fixture(&state, 1).unwrap();
        controller.explorer = harness::fs::FileExplorer::new(vec![root.clone()]);
        Arc::new(controller)
    };
    let enroll = |api: &Api, id, folder, init| {
        api.handle(
            "POST",
            &format!("/api/projects/{id}/location"),
            &json!({"directory":folder,"initialize_git":init,"create_agents_md":true}).to_string(),
        )
    };
    let controller = open();
    let new_project = controller.board.create_project("new checkout").unwrap();
    let retry_project = controller.board.create_project("retry").unwrap();
    let api = Api::new(controller.clone());
    assert_eq!(std::fs::read_dir(&fresh).unwrap().count(), 0);
    let (status, body) = enroll(&api, &new_project.id, &fresh, true);
    assert_eq!(status, 200, "{body}");
    assert!(fresh.join(".git/HEAD").is_file());
    assert!(fresh.join("AGENTS.md").is_file());
    let key = harness::effect::effect_key(&["project.create_agents_md", pending.to_str().unwrap()]);
    controller.effects.begin(&key, "interrupted").unwrap();
    drop(api);
    drop(controller);

    let controller = open();
    let api = Api::new(controller.clone());
    let (status, body) = enroll(&api, &retry_project.id, &pending, true);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Git was initialized"), "{body}");
    assert!(body.contains("creation will not be retried"), "{body}");
    assert!(pending.join(".git/HEAD").is_file());
    assert!(!pending.join("AGENTS.md").exists());
    let (status, body) = api.handle("GET", &enrollment_query(&pending), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"kind":"checkout"})
    );
    let (status, body) = enroll(&api, &retry_project.id, &pending, false);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("creation will not be retried"), "{body}");
    assert!(controller
        .board
        .project(&retry_project.id)
        .unwrap()
        .directory
        .is_none());
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{}/location", retry_project.id),
        &json!({"directory":pending}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert!(!pending.join("AGENTS.md").exists());
    assert_eq!(
        controller.effects.get(&key).unwrap().unwrap().status,
        harness::effect::EffectStatus::Pending
    );
}

#[cfg(target_os = "linux")]
#[test]
fn folder_probe_is_read_only_and_initialization_requires_opt_in() {
    let root = Controller::scratch("m14-enrollment");
    let folder = root.join("project with spaces");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("notes.txt"), "existing content").unwrap();
    let mut controller = Controller::open_fixture(&root.join("state"), 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![root]);
    let project = controller.board.create_project("folder project").unwrap();
    let api = Api::new(Arc::new(controller));
    let path = folder.to_str().unwrap();
    let query = enrollment_query(&folder);
    let probe = |kind| {
        let (status, body) = api.handle("GET", &query, "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"kind": kind, "agents_md": "missing"})
        );
    };
    probe("plain");
    let route = format!("/api/projects/{}/location", project.id);
    // A plain folder imports as it is. Git comes only with an explicit request.
    for (payload, expected) in [
        (json!({"directory":path}), 200),
        (json!({"directory":path,"initialize_git":false}), 200),
        (json!({"directory":path,"initialize_git":"true"}), 400),
    ] {
        let (status, body) = api.handle("POST", &route, &payload.to_string());
        assert_eq!(status, expected, "{body}");
        assert!(!folder.join(".git").exists());
    }
    let (status, body) = api.handle(
        "POST",
        &route,
        &json!({"directory":path,"initialize_git":true}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let project: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(project["directory"], path);
    assert!(project["git_url"].is_null());
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&folder)
            .args(args)
            .output()
            .unwrap()
    };
    let branch = git(&["symbolic-ref", "--short", "HEAD"]);
    assert!(branch.status.success());
    assert_eq!(
        project["default_branch"],
        String::from_utf8_lossy(&branch.stdout).trim()
    );
    let configured = git(&["config", "--get", "init.defaultBranch"]);
    if configured.status.success() {
        assert_eq!(
            project["default_branch"],
            String::from_utf8_lossy(&configured.stdout).trim()
        );
    }
    assert!(!folder.join(".git/hooks").exists());
    assert!(!git(&["config", "--local", "--get", "core.worktree"])
        .status
        .success());
    assert!(!git(&["rev-parse", "--verify", "HEAD"]).status.success());
    assert!(git(&["ls-files"]).stdout.is_empty());
    assert!(git(&["remote"]).stdout.is_empty());
    assert!(!folder.join("AGENTS.md").exists());
    assert_eq!(
        std::fs::read_to_string(folder.join("notes.txt")).unwrap(),
        "existing content"
    );
    probe("checkout");
}

#[test]
#[cfg(target_os = "linux")]
fn explicit_enrollment_retries_after_a_no_write_failure_and_reopen() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        eprintln!("Run this permission test as an unprivileged user.");
        return;
    }
    let root = Controller::scratch("m14-enrollment-retry");
    let folder = root.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("notes.txt"), "preserve me").unwrap();
    let open = || {
        let mut controller = Controller::open_fixture(&root.join("state"), 1).unwrap();
        controller.explorer = harness::fs::FileExplorer::new(vec![root.clone()]);
        Arc::new(controller)
    };
    let controller = open();
    let project = controller.board.create_project("retry").unwrap();
    let route = format!("/api/projects/{}/location", project.id);
    let init = json!({"directory":folder,"initialize_git":true}).to_string();
    let api = Api::new(controller.clone());
    let original_permissions = std::fs::metadata(&folder).unwrap().permissions();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (status, body) = api.handle("POST", &route, &init);
    std::fs::set_permissions(&folder, original_permissions).unwrap();
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Could not prepare Git initialization"),
        "{body}"
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    assert!(controller
        .board
        .project(&project.id)
        .unwrap()
        .directory
        .is_none());
    drop(api);
    drop(controller);

    let api = Api::new(open());
    assert!(!folder.join(".git").exists());
    let (status, body) = api.handle("POST", &route, &init);
    assert_eq!(status, 200, "{body}");
    assert!(folder.join(".git/HEAD").is_file());
    assert_eq!(
        std::fs::read_to_string(folder.join("notes.txt")).unwrap(),
        "preserve me"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn explicit_enrollment_does_not_replay_unknown_or_partial_git_initialization() {
    let root = Controller::scratch("m14-enrollment-pending");
    let state = root.join("state");
    let open = || {
        let mut controller = Controller::open_fixture(&state, 1).unwrap();
        controller.explorer = harness::fs::FileExplorer::new(vec![root.clone()]);
        Arc::new(controller)
    };
    for partial in [false, true] {
        let folder = root.join(if partial { "partial" } else { "unknown" });
        std::fs::create_dir_all(&folder).unwrap();
        let controller = open();
        let project = controller.board.create_project("pending").unwrap();
        let nonce = Uuid::new_v4();
        let stage = folder.join(format!(".entropy-git-{nonce}"));
        let key =
            harness::effect::effect_key(&["project.initialize_git", folder.to_str().unwrap()]);
        controller
            .effects
            .begin(&key, &format!("{}:{nonce}", project.id))
            .unwrap();
        if partial {
            std::fs::create_dir_all(stage.join(".git")).unwrap();
            std::fs::write(stage.join(".git/HEAD"), "partial metadata").unwrap();
        }
        drop(controller);

        let controller = open();
        let api = Api::new(controller.clone());
        let (status, body) = api.handle(
            "POST",
            &format!("/api/projects/{}/location", project.id),
            &json!({"directory":folder,"initialize_git":true}).to_string(),
        );
        assert_eq!(status, 400, "{body}");
        assert!(
            body.contains("initialization will not be retried"),
            "{body}"
        );
        assert!(!folder.join(".git").exists());
        assert_eq!(
            std::fs::read_dir(&folder).unwrap().count(),
            usize::from(partial)
        );
        if partial {
            assert_eq!(
                std::fs::read_to_string(stage.join(".git/HEAD")).unwrap(),
                "partial metadata"
            );
        }
        assert_eq!(
            controller.effects.get(&key).unwrap().unwrap().status,
            harness::effect::EffectStatus::Pending
        );
    }
}

#[test]
fn enrollment_refuses_unsafe_folders_without_changing_legacy_checkout_enrollment() {
    let checkout = make_repo("m14-enrollment-checkout");
    let root = Controller::scratch("m14-enrollment-boundaries");
    let allowed = root.join("allowed");
    let outside = root.join("allowed-other");
    let repo = allowed.join("repo");
    let nested = repo.join("nested");
    let worktree = allowed.join("worktree");
    let bare = allowed.join("bare");
    let broken = allowed.join("broken");
    let broken_nested = broken.join("nested");
    let plain = allowed.join("plain");
    for dir in [&outside, &nested, &broken_nested, &plain] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let git = |folder: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(folder)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}: {:?}", args, out);
    };
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Entropy",
            "-c",
            "user.email=test@entropy.local",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-qm",
            "Fixture",
            "--allow-empty",
        ],
    );
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            worktree.to_str().unwrap(),
        ],
    );
    git(&allowed, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    std::fs::write(broken.join(".git"), "gitdir: missing").unwrap();
    let mut controller = Controller::open_fixture(&root.join("state"), 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![allowed.clone()]);
    let project = controller.board.create_project("no effects").unwrap();
    let route = format!("/api/projects/{}/location", project.id);
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("operator", harness::auth::Role::Operator, "fixture-pass")
        .unwrap();
    let operator = controller
        .auth
        .authenticate("operator", "fixture-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("viewer", harness::auth::Role::Viewer, "fixture-pass")
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let api = Api::new(Arc::new(controller));
    let call = |method, path: &str, body: &str| {
        api.handle_with_auth(method, path, body, Some(&operator.token))
    };
    let init =
        |folder: &std::path::Path| json!({"directory":folder,"initialize_git":true}).to_string();
    let plain_query = enrollment_query(&plain);
    assert_eq!(api.handle("GET", &plain_query, "").0, 401);
    assert_eq!(
        api.handle_with_auth("GET", &plain_query, "", Some(&viewer.token))
            .0,
        403
    );
    assert_eq!(
        api.handle_with_auth("POST", &route, &init(&plain), Some(&viewer.token))
            .0,
        403
    );
    assert_eq!(
        call(
            "POST",
            "/api/projects/missing-project/location",
            &init(&plain)
        )
        .0,
        400
    );
    assert!(!plain.join(".git").exists());
    let guidance =
        |folder: &std::path::Path| json!({"directory":folder,"create_agents_md":true}).to_string();
    assert_eq!(
        api.handle_with_auth("POST", &route, &guidance(&repo), Some(&viewer.token))
            .0,
        403
    );

    for folder in [&bare, &broken, &broken_nested, &outside] {
        assert_eq!(
            call("GET", &enrollment_query(folder), "").0,
            400,
            "{folder:?}"
        );
    }
    for folder in [&nested, &bare, &broken, &broken_nested, &outside] {
        assert_eq!(call("POST", &route, &init(folder)).0, 400, "{folder:?}");
    }
    for folder in [&nested, &bare, &broken_nested, &outside] {
        assert!(!folder.join(".git").exists(), "{folder:?}");
    }
    assert_eq!(
        std::fs::read_to_string(broken.join(".git")).unwrap(),
        "gitdir: missing"
    );
    #[cfg(unix)]
    {
        let symlink = allowed.join("escape");
        std::os::unix::fs::symlink(&outside, &symlink).unwrap();
        assert_eq!(call("GET", &enrollment_query(&symlink), "").0, 400);
        assert_eq!(call("POST", &route, &init(&symlink)).0, 400);
        assert!(!outside.join(".git").exists());
        let alias = allowed.join("alias");
        std::os::unix::fs::symlink(&repo, &alias).unwrap();
        let (status, body) = call("GET", &enrollment_query(&alias), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"kind":"checkout"})
        );
        assert_eq!(call("POST", &route, &guidance(&alias)).0, 400);
        assert!(!repo.join("AGENTS.md").exists());
    }
    for folder in [&nested, &checkout] {
        let (status, body) = call("POST", &route, &guidance(folder));
        assert_eq!(status, 400, "{folder:?}: {body}");
        assert!(!folder.join("AGENTS.md").exists(), "{folder:?}");
        assert_eq!(
            call("POST", &route, &json!({"directory":folder}).to_string()).0,
            200,
            "{folder:?}",
        );
    }
    assert!(!repo.join("AGENTS.md").exists());
    for folder in [&nested, &worktree] {
        let (status, body) = call("GET", &enrollment_query(folder), "");
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            if cfg!(target_os = "linux") && folder == &worktree {
                json!({"kind":"checkout", "agents_md":"missing"})
            } else {
                json!({"kind":"checkout"})
            }
        );
    }
    let original_gitfile = std::fs::read(worktree.join(".git")).unwrap();
    assert_eq!(call("POST", &route, &init(&worktree)).0, 400);
    assert_eq!(
        call(
            "POST",
            &route,
            &json!({"directory":worktree,"initialize_git":false}).to_string()
        )
        .0,
        200
    );
    assert_eq!(
        std::fs::read(worktree.join(".git")).unwrap(),
        original_gitfile
    );
    assert_eq!(call("GET", &enrollment_query(&checkout), "").0, 400);
    assert_eq!(
        call("POST", &route, &json!({"directory":checkout}).to_string()).0,
        200
    );
    #[cfg(unix)]
    {
        std::fs::rename(&allowed, root.join("old-root")).unwrap();
        std::os::unix::fs::symlink(&outside, &allowed).unwrap();
        assert_eq!(call("GET", &enrollment_query(&allowed), "").0, 400);
        assert_eq!(call("POST", &route, &init(&allowed)).0, 400);
        assert_eq!(call("POST", &route, &guidance(&allowed)).0, 400);
        assert!(!outside.join(".git").exists());
        assert!(!outside.join("AGENTS.md").exists());
    }
}
