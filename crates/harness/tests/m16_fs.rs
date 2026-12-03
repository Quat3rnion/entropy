//! Contained project file browsing and directory picking.

use harness::board::Board;
use harness::controller::Controller;
use harness::fs::FileExplorer;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

fn fixture() -> (std::path::PathBuf, Board, String) {
    let root = scratch_root().join(format!("m16-fs-{}", Uuid::new_v4()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("README.md"), "hello").unwrap();
    std::fs::write(root.join("src/main.rs"), "token=SECRET-DUMMY-1234\n").unwrap();
    std::fs::create_dir_all(root.join("outside")).unwrap();
    std::fs::write(root.join("outside/secret.txt"), "outside").unwrap();
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("files").unwrap();
    board
        .set_project_location(&project.id, root.to_str().unwrap(), None, None)
        .unwrap();
    (root, board, project.id)
}

#[test]
fn project_browsing_is_contained_and_previews_are_redacted() {
    let (root, board, project_id) = fixture();
    let explorer = FileExplorer::new(vec![root.clone()]);
    let entries = explorer.list_project(&root, "").unwrap();
    assert!(entries
        .iter()
        .any(|e| e.name == "src" && e.kind == harness::fs::FsKind::Directory));
    assert!(entries.iter().any(|e| e.name == "README.md"));
    let nested = explorer.list_project(&root, "src").unwrap();
    assert!(nested.iter().any(|e| e.name == "main.rs"));
    assert!(explorer.list_project(&root, "../").is_err());

    let (text, truncated) = explorer.read_project(&root, "src/main.rs", 8).unwrap();
    assert!(truncated);
    assert!(!text.contains("SECRET-DUMMY-1234"));
    assert!(text.contains("[redacted]"));

    let outside = root
        .parent()
        .unwrap()
        .join(format!("m16-outside-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&outside).unwrap();
    assert!(explorer.browse(outside.to_str().unwrap()).is_err());
    let _ = board.project(&project_id).unwrap();
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&outside).ok();
}

#[test]
fn filesystem_endpoints_expose_the_explorer() {
    let (root, _board, _fixture_project) = fixture();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m16-api"), 1).unwrap());
    let project = controller.board.create_project("api files").unwrap();
    let project_id = project.id;
    controller
        .board
        .set_project_location(&project_id, root.to_str().unwrap(), None, None)
        .unwrap();
    let api = Api::new(controller);

    let (status, body) = api.handle("GET", "/api/fs/roots", "");
    assert_eq!(status, 200);
    let roots: Value = serde_json::from_str(&body).unwrap();
    assert!(roots
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r.as_str().unwrap().contains("Projects")));

    let (status, body) = api.handle(
        "GET",
        &format!("/api/fs/project?project={}&path=", project_id),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let entries: Value = serde_json::from_str(&body).unwrap();
    assert!(entries
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["name"] == "src"));

    let (status, body) = api.handle(
        "GET",
        &format!("/api/fs/read?project={}&path=src/main.rs", project_id),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let read: Value = serde_json::from_str(&body).unwrap();
    assert!(!read["text"].as_str().unwrap().contains("SECRET-DUMMY-1234"));

    let (status, body) = api.handle(
        "GET",
        &format!("/api/fs/project?project={}&path=../", project_id),
        "",
    );
    assert_eq!(status, 400, "{body}");

    let (status, _) = api.handle(
        "POST",
        &format!("/api/cards/{}/specify", "card-missing"),
        &json!({"goal":"x"}).to_string(),
    );
    assert_eq!(status, 400);

    std::fs::remove_dir_all(&root).ok();
}
