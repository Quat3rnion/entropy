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
    let roots: Vec<String> = serde_json::from_str(&body).unwrap();
    assert_eq!(
        roots,
        FileExplorer::new(FileExplorer::default_roots()).roots()
    );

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

#[test]
fn filesystem_endpoints_decode_encoded_paths() {
    let (root, _, _) = fixture();
    std::fs::create_dir(root.join("my dir")).unwrap();
    let file = "my file + 100%.txt";
    std::fs::write(root.join("my dir").join(file), "special name").unwrap();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m16-encoded-paths"), 1).unwrap());
    let project = controller.board.create_project("files").unwrap().id;
    controller
        .board
        .set_project_location(&project, root.to_str().unwrap(), None, None)
        .unwrap();
    let api = Api::new(controller);

    let (status, listing) = api.handle(
        "GET",
        &format!("/api/fs/project?project={project}&path=my%20dir"),
        "",
    );
    let (read_status, preview) = api.handle(
        "GET",
        &format!("/api/fs/read?project={project}&path=my%20dir/my%20file%20%2B%20100%25.txt"),
        "",
    );
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!((status, read_status), (200, 200), "{listing}\n{preview}");
    let entries: Value = serde_json::from_str(&listing).unwrap();
    assert_eq!(entries[0]["name"], file);
    let read: Value = serde_json::from_str(&preview).unwrap();
    assert_eq!(read["path"], format!("my dir/{file}"));
    assert_eq!(read["text"], "special name");
}

#[test]
fn read_and_read_project_bound_memory_and_list_project_canonicalizes_root() {
    use harness::tools::{
        NetworkPolicy, ToolContext, ToolEgress, ToolError, ToolRegistry, ToolServices,
    };
    use std::io::Write;

    let real = scratch_root().join(format!("m16-real-{}", Uuid::new_v4()));
    let link = scratch_root().join(format!("m16-link-{}", Uuid::new_v4()));
    std::fs::create_dir_all(real.join("src")).unwrap();
    std::fs::write(real.join("src/hello.txt"), "hello world\n").unwrap();
    let mut huge = std::fs::File::create(real.join("huge.txt")).unwrap();
    huge.write_all(b"prefix-0123456789abcdef").unwrap();
    huge.set_len(16 * 1024 * 1024 + 1).unwrap();
    drop(huge);

    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let explorer = FileExplorer::new(vec![real.clone()]);
    #[cfg(unix)]
    {
        let root_entries = explorer.list_project(&link, "").unwrap();
        let src_entry = root_entries.iter().find(|e| e.name == "src").unwrap();
        assert_eq!(src_entry.path, "src");
        let nested_entries = explorer.list_project(&link, "src").unwrap();
        let file_entry = nested_entries
            .iter()
            .find(|e| e.name == "hello.txt")
            .unwrap();
        assert_eq!(file_entry.path, "src/hello.txt");
    }

    let (text, truncated) = explorer.read_project(&real, "huge.txt", 16).unwrap();
    assert!(truncated);
    assert_eq!(text, "prefix-012345678");

    let ctx = ToolContext {
        root: real.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(real.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let egress = ToolEgress {
        policy: NetworkPolicy::Offline,
    };
    let err = ToolRegistry::builtins()
        .call("read", &json!({"path": "huge.txt"}), &ctx, &egress)
        .unwrap_err();
    assert!(
        matches!(err, ToolError::BadArguments(ref msg) if msg.contains("byte_offset")),
        "expected BadArguments redirecting to byte_offset, got {err:?}"
    );
    let page = ToolRegistry::builtins()
        .call(
            "read",
            &json!({"path": "huge.txt", "byte_offset": 0, "max_bytes": 16}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(page.output.contains("prefix-012345678"), "{}", page.output);

    #[cfg(unix)]
    std::fs::remove_file(&link).ok();
    std::fs::remove_dir_all(&real).ok();
}
