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
