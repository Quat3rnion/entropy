//! Regression coverage for hardened editor saves (t_ab70f2d8): the version
//! check must survive concurrent saves, binary content and NUL characters are
//! refused, a symlink swapped in after the read is not overwritten, no
//! world-readable temp carries file content, and platform-hostile paths are
//! refused.

use harness::controller::Controller;
use harness::fs::FileExplorer;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

struct Fixture {
    root: std::path::PathBuf,
    controller: Arc<Controller>,
    project: String,
}

fn fixture() -> Fixture {
    let root = scratch_root().join(format!("fs-edit-hardening-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("README.md"), "hello\n").unwrap();
    std::fs::write(root.join("other.txt"), "hello\n").unwrap();
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("fs-edit-hardening"), 1).unwrap());
    let project = controller
        .board
        .create_project("edit hardening")
        .unwrap()
        .id;
    controller
        .board
        .set_project_location(&project, root.to_str().unwrap(), None, None)
        .unwrap();
    Fixture {
        root,
        controller,
        project,
    }
}

fn api(fixture: &Fixture) -> (Arc<Api>, String) {
    let api = Arc::new(Api::new(fixture.controller.clone()));
    let proof = api.interactive_proof().to_string();
    (api, proof)
}

/// The transport the HTTP layer records for a direct loopback request; the
/// launch proof only counts over it.
fn loopback() -> harness::server::Transport {
    harness::server::Transport {
        loopback: true,
        direct_authority: true,
    }
}

fn save(api: &Api, proof: &str, fixture: &Fixture, version: &str, text: &str) -> (u16, String) {
    api.handle_with_proof(
        "POST",
        "/api/fs/save",
        &json!({"project": fixture.project, "path": "README.md", "version": version, "text": text})
            .to_string(),
        None,
        Some(proof),
        Some(loopback()),
    )
}

fn read_version(api: &Api, proof: &str, fixture: &Fixture) -> String {
    let (status, text) = api.handle_with_proof(
        "POST",
        "/api/fs/edit",
        &json!({"project": fixture.project, "path": "README.md"}).to_string(),
        None,
        Some(proof),
        Some(loopback()),
    );
    assert_eq!(status, 200, "{text}");
    serde_json::from_str::<Value>(&text).unwrap()["version"]
        .as_str()
        .unwrap()
        .to_string()
}

fn no_temp_left(root: &std::path::Path) {
    let leftovers: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".entropy-edit-")
        })
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

#[test]
fn concurrent_saves_resolve_to_one_winner_and_one_conflict() {
    let fixture = fixture();
    let (api, proof) = api(&fixture);
    let version = read_version(&api, &proof, &fixture);

    // Two saves race with the same stale version. Exactly one may win; the
    // other must report the conflict instead of silently overwriting.
    let results: Vec<(u16, String)> = std::thread::scope(|scope| {
        ["one\n", "two\n"]
            .into_iter()
            .map(|text| {
                let api = api.clone();
                let proof = proof.clone();
                let project = fixture.project.clone();
                let version = version.clone();
                scope.spawn(move || {
                    api.handle_with_proof(
                        "POST",
                        "/api/fs/save",
                        &json!({"project": project, "path": "README.md", "version": version, "text": text}).to_string(),
                        None,
                        Some(&proof),
                        Some(loopback()),
                    )
                })
            })
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    let mut statuses: Vec<u16> = results.iter().map(|(status, _)| *status).collect();
    statuses.sort_unstable();
    assert_eq!(
        statuses,
        vec![200, 409],
        "exactly one stale save must win: {results:?}"
    );
    let winner = results.iter().find(|(status, _)| *status == 200).unwrap();
    let loser = results.iter().find(|(status, _)| *status == 409).unwrap();
    assert!(loser.1.contains("reload"), "conflict body: {}", loser.1);
    let final_text = std::fs::read_to_string(fixture.root.join("README.md")).unwrap();
    let winning_text = winner.1.parse::<Value>().unwrap()["version"]
        .as_str()
        .map(|version| {
            // The winner's reported version must match what landed on disk.
            let bytes = std::fs::read(fixture.root.join("README.md")).unwrap();
            assert_eq!(
                harness::types::revision_of(&bytes),
                version,
                "the winner reports the version of the bytes it wrote"
            );
            final_text.clone()
        })
        .unwrap_or(final_text);
    assert!(
        winning_text == "one\n" || winning_text == "two\n",
        "final content: {winning_text}"
    );
    no_temp_left(&fixture.root);
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn binary_content_and_nul_text_are_refused() {
    let fixture = fixture();
    let (api, proof) = api(&fixture);

    // A file with a NUL byte is binary; the editor must refuse it instead of
    // handing the UI content that JSON and terminals cannot represent.
    std::fs::write(fixture.root.join("binary.bin"), [b'a', 0, b'b']).unwrap();
    let (status, _) = api.handle_with_proof(
        "POST",
        "/api/fs/edit",
        &json!({"project": fixture.project, "path": "binary.bin"}).to_string(),
        None,
        Some(&proof),
        Some(loopback()),
    );
    assert_eq!(status, 400, "a binary file must be refused");

    // Saving text that carries a NUL must be refused and leave the file.
    let version = read_version(&api, &proof, &fixture);
    let (status, _) = save(&api, &proof, &fixture, &version, "a\0b");
    assert_eq!(status, 400, "NUL text must be refused");
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("README.md")).unwrap(),
        "hello\n"
    );
    no_temp_left(&fixture.root);
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn symlink_swapped_in_after_the_read_is_not_overwritten() {
    let fixture = fixture();
    let (api, proof) = api(&fixture);
    let version = read_version(&api, &proof, &fixture);

    // Swap the file for a symlink to another file with identical content.
    // The save must not follow or replace the link.
    std::fs::remove_file(fixture.root.join("README.md")).unwrap();
    std::os::unix::fs::symlink("other.txt", fixture.root.join("README.md")).unwrap();
    let (status, _) = save(&api, &proof, &fixture, &version, "mine\n");
    assert_ne!(status, 200, "the swapped symlink must refuse the save");
    assert!(
        std::fs::symlink_metadata(fixture.root.join("README.md"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the symlink must stay a symlink"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("other.txt")).unwrap(),
        "hello\n",
        "the link target must stay untouched"
    );
    no_temp_left(&fixture.root);
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn platform_hostile_paths_are_refused() {
    let fixture = fixture();
    let explorer = FileExplorer::new(vec![fixture.root.clone()]);
    for rel in [
        "/etc/passwd",
        "src\\main.rs",
        "a:b",
        "..\\escape.txt",
        "nul\0byte",
    ] {
        assert!(
            explorer.read_editable(&fixture.root, rel, 65_536).is_err(),
            "path {rel:?} must be refused"
        );
    }
    assert_eq!(
        explorer
            .read_editable(&fixture.root, "README.md", 65_536)
            .unwrap(),
        b"hello\n".to_vec(),
        "a plain path still works"
    );
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn provider_image_edit_rejects_traversal_and_symlinks_in_trusted_local() {
    use harness::provider_config::ProviderStore;
    use harness::sandbox::{ProjectSettings, WorkspaceMode};
    use harness::tools::{
        NetworkPolicy, ToolContext, ToolEgress, ToolError, ToolRegistry, ToolServices,
    };
    use harness::workspace::Workspace;

    let fixture = fixture();
    let parent = scratch_root().join(format!("fs-edit-parent-{}", Uuid::new_v4()));
    let repo_root = parent.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();
    let outside_img = parent.join("outside.png");
    std::fs::write(&outside_img, [0x89, b'P', b'N', b'G']).unwrap();
    std::os::unix::fs::symlink(&outside_img, repo_root.join("escape.png")).unwrap();
    fixture
        .controller
        .board
        .set_project_location(&fixture.project, repo_root.to_str().unwrap(), None, None)
        .unwrap();

    // Explicit default TrustedLocal mode.
    let mut settings = ProjectSettings::default();
    settings.sandbox.workspace = WorkspaceMode::TrustedLocal;
    fixture
        .controller
        .board
        .set_project_settings(&fixture.project, &settings)
        .unwrap();

    let providers = ProviderStore::open_in_memory().unwrap();
    let ctx = ToolContext {
        root: repo_root.clone(),
        workspace: Arc::new(Workspace::new(repo_root)),
        card_id: "card-img".into(),
        owner: "agent".into(),
        services: ToolServices {
            project: Some(fixture.project.clone()),
            providers: Some(&providers),
            ..ToolServices::default()
        },
        board: Some(fixture.controller.board.clone()),
        journal: None,
    };
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };
    let registry = ToolRegistry::builtins();

    for path in ["../outside.png", "escape.png"] {
        let err = registry
            .call(
                "provider_image_edit",
                &json!({"prompt": "tint blue", "image_path": path}),
                &ctx,
                &egress,
            )
            .expect_err(&format!("expected traversal/symlink rejection for {path}"));
        assert!(
            matches!(
                err,
                ToolError::BadArguments(_) | ToolError::Denied(_) | ToolError::Workspace(_)
            ),
            "unexpected error for {path}: {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("relative to the workspace") || msg.contains("escapes the workspace"),
            "unexpected message for {path}: {msg}"
        );
    }

    std::fs::remove_dir_all(&parent).ok();
    std::fs::remove_dir_all(&fixture.root).ok();
}

#[test]
fn ast_rewrite_requires_fresh_preview_and_enforces_workspace_access() {
    use harness::sandbox::{AgentWorkspaceRules, ProjectSettings, WorkspaceMode, WorkspaceRules};
    use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
    use harness::workspace::Workspace;

    assert!(
        std::process::Command::new("ast-grep")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success()),
        "ast-grep must be installed for the ast tool"
    );

    let fixture = fixture();
    let outside_dir = scratch_root().join(format!("ast-outside-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_rs = outside_dir.join("outside.rs");
    std::fs::write(&outside_rs, "fn secret_outside() -> i32 { 1 }\n").unwrap();
    std::os::unix::fs::symlink(&outside_rs, fixture.root.join("escape.rs")).unwrap();
    std::os::unix::fs::symlink(&outside_dir, fixture.root.join("escape-dir")).unwrap();

    // A filename containing `..` inside the workspace must remain allowed.
    std::fs::write(
        fixture.root.join("foo..bar.rs"),
        "fn target() -> i32 { 1 }\n",
    )
    .unwrap();
    std::fs::create_dir_all(fixture.root.join("allowed")).unwrap();
    std::fs::create_dir_all(fixture.root.join("secret")).unwrap();
    std::fs::create_dir_all(fixture.root.join("readonly")).unwrap();
    std::fs::write(
        fixture.root.join("allowed/ok.rs"),
        "fn target() -> i32 { 1 }\n",
    )
    .unwrap();
    std::fs::write(
        fixture.root.join("secret/hidden.rs"),
        "fn target() -> i32 { 99 }\n",
    )
    .unwrap();
    std::fs::write(
        fixture.root.join("readonly/ro.rs"),
        "fn target() -> i32 { 7 }\n",
    )
    .unwrap();

    let ctx = ToolContext {
        root: fixture.root.clone(),
        workspace: Arc::new(Workspace::new(fixture.root.clone())),
        card_id: "card-ast".into(),
        owner: "agent".into(),
        services: ToolServices {
            project: Some(fixture.project.clone()),
            agent: Some("worker".into()),
            ..ToolServices::default()
        },
        board: Some(fixture.controller.board.clone()),
        journal: None,
    };
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };
    let registry = ToolRegistry::builtins();

    // Symlink escaping ctx.root is rejected.
    for path in ["escape.rs", "escape-dir/outside.rs"] {
        let err = registry
            .call(
                "ast",
                &json!({"action": "search", "pattern": "fn $N() -> i32 { $$$B }", "lang": "rs", "paths": [path]}),
                &ctx,
                &egress,
            )
            .expect_err(&format!("symlink path {path} must be rejected"));
        assert!(
            err.to_string().contains("escapes the workspace"),
            "unexpected error for {path}: {err}"
        );
    }

    // Non-string entries in `paths` are rejected rather than silently dropped.
    assert!(
        registry
            .call(
                "ast",
                &json!({"action": "search", "pattern": "fn target() -> i32 { $$$B }", "lang": "rs", "paths": [123, "foo..bar.rs"]}),
                &ctx,
                &egress,
            )
            .is_err(),
        "non-string paths entry must be rejected"
    );

    // Filenames containing `..` inside the workspace are allowed.
    let res = registry
        .call(
            "ast",
            &json!({"action": "search", "pattern": "fn target() -> i32 { $$$B }", "lang": "rs", "paths": ["foo..bar.rs"]}),
            &ctx,
            &egress,
        )
        .expect("foo..bar.rs must be allowed");
    assert!(res.output.contains("target"), "{}", res.output);

    // Invalid search syntax / flags surface stderr instead of claiming zero matches.
    let bad_glob = registry
        .call(
            "ast",
            &json!({"action": "search", "pattern": "fn target()", "lang": "rs", "glob": "[invalid"}),
            &ctx,
            &egress,
        )
        .expect_err("invalid glob must error with stderr");
    assert!(
        bad_glob.to_string().to_lowercase().contains("glob")
            || bad_glob.to_string().contains("invalid"),
        "expected stderr detail, got: {bad_glob}"
    );
    let bad_lang = registry
        .call(
            "ast",
            &json!({"action": "search", "pattern": "fn target()", "lang": "notalang"}),
            &ctx,
            &egress,
        )
        .expect_err("invalid lang must error with stderr");
    assert!(
        bad_lang.to_string().contains("notalang") || bad_lang.to_string().contains("invalid"),
        "expected stderr detail, got: {bad_lang}"
    );

    // Managed WorkspaceAccess: secret/hidden.rs is unreadable; readonly/ro.rs is read-only.
    let mut settings = ProjectSettings::default();
    settings.sandbox.workspace = WorkspaceMode::Managed;
    settings.sandbox.workspace_rules = WorkspaceRules {
        read: vec![
            "allowed/**".into(),
            "readonly/**".into(),
            "foo..bar.rs".into(),
        ],
        write: vec!["allowed/**".into(), "foo..bar.rs".into()],
        agents: [("worker".into(), AgentWorkspaceRules::default())]
            .into_iter()
            .collect(),
    };
    fixture
        .controller
        .board
        .set_project_settings(&fixture.project, &settings)
        .unwrap();

    // Direct search on denied file is rejected; workspace-wide search omits it.
    let denied_read = registry
        .call(
            "ast",
            &json!({"action": "search", "pattern": "fn target() -> i32 { $$$B }", "lang": "rs", "paths": ["secret/hidden.rs"]}),
            &ctx,
            &egress,
        )
        .expect_err("denied path must be rejected");
    assert!(
        denied_read
            .to_string()
            .contains("denied by the workspace policy"),
        "{denied_read}"
    );
    let broad = registry
        .call(
            "ast",
            &json!({"action": "search", "pattern": "fn target() -> i32 { $$$B }", "lang": "rs"}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(broad.output.contains("ok.rs"), "{}", broad.output);
    assert!(!broad.output.contains("hidden.rs"), "{}", broad.output);

    // Direct rewrite apply on read-only file is rejected; file remains untouched.
    let denied_write = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn target() -> i32 { 7 }", "rewrite": "fn changed() -> i32 { 7 }", "lang": "rs", "paths": ["readonly/ro.rs"], "apply": true}),
            &ctx,
            &egress,
        )
        .expect_err("read-only path must not be writable");
    assert!(
        denied_write
            .to_string()
            .contains("denied by the workspace policy"),
        "{denied_write}"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("readonly/ro.rs")).unwrap(),
        "fn target() -> i32 { 7 }\n"
    );

    // Preview then modify file -> apply must refuse (with and without preview_token).
    let preview = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn target() -> i32 { 1 }", "rewrite": "fn renamed() -> i32 { 1 }", "lang": "rs", "paths": ["allowed/ok.rs"]}),
            &ctx,
            &egress,
        )
        .unwrap();
    let token = preview
        .output
        .lines()
        .find_map(|line| line.strip_prefix("preview_token: "))
        .map(str::trim)
        .expect("preview output must contain preview_token")
        .to_string();
    std::fs::write(
        fixture.root.join("allowed/ok.rs"),
        "fn target() -> i32 { 1 } // concurrent edit\n",
    )
    .unwrap();
    let stale_with_token = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn target() -> i32 { 1 }", "rewrite": "fn renamed() -> i32 { 1 }", "lang": "rs", "paths": ["allowed/ok.rs"], "apply": true, "preview_token": token}),
            &ctx,
            &egress,
        )
        .expect_err("stale apply with preview_token must be refused");
    assert!(
        stale_with_token.to_string().contains("preview")
            || stale_with_token.to_string().contains("changed"),
        "{stale_with_token}"
    );
    let stale_without_token = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn target() -> i32 { 1 }", "rewrite": "fn renamed() -> i32 { 1 }", "lang": "rs", "paths": ["allowed/ok.rs"], "apply": true}),
            &ctx,
            &egress,
        )
        .expect_err("stale apply without preview_token must be refused");
    assert!(
        stale_without_token.to_string().contains("preview")
            || stale_without_token.to_string().contains("changed"),
        "{stale_without_token}"
    );
    assert!(std::fs::read_to_string(fixture.root.join("allowed/ok.rs"))
        .unwrap()
        .contains("fn target()"));

    // Fresh preview + apply succeeds and writes through workspace attribution.
    let fresh = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn target() -> i32 { 1 }", "rewrite": "fn renamed() -> i32 { 1 }", "lang": "rs", "paths": ["allowed/ok.rs"]}),
            &ctx,
            &egress,
        )
        .unwrap();
    let fresh_token = fresh
        .output
        .lines()
        .find_map(|line| line.strip_prefix("preview_token: "))
        .map(str::trim)
        .unwrap()
        .to_string();
    let applied = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn target() -> i32 { 1 }", "rewrite": "fn renamed() -> i32 { 1 }", "lang": "rs", "paths": ["allowed/ok.rs"], "apply": true, "preview_token": fresh_token}),
            &ctx,
            &egress,
        )
        .unwrap();
    assert!(
        applied.output.contains("rewrite applied"),
        "{}",
        applied.output
    );
    assert!(std::fs::read_to_string(fixture.root.join("allowed/ok.rs"))
        .unwrap()
        .contains("fn renamed()"));

    // Cap apply: true output at 32_000 bytes (plus truncation marker).
    std::fs::create_dir_all(fixture.root.join("allowed/big")).unwrap();
    for file_idx in 0..20 {
        let mut content = String::new();
        for i in 0..30 {
            content.push_str(&format!("fn f_{file_idx:02}_{i:02}() -> i32 {{ {i} }}\n"));
        }
        std::fs::write(
            fixture.root.join(format!("allowed/big/f_{file_idx:02}.rs")),
            &content,
        )
        .unwrap();
    }
    let big_preview = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn $N() -> i32 { $V }", "rewrite": "fn rewritten_$N() -> i32 { $V }", "lang": "rs", "paths": ["allowed/big"]}),
            &ctx,
            &egress,
        )
        .unwrap();
    let big_token = big_preview
        .output
        .lines()
        .find_map(|line| line.strip_prefix("preview_token: "))
        .map(str::trim)
        .unwrap()
        .to_string();
    let big_applied = registry
        .call(
            "ast",
            &json!({"action": "rewrite", "pattern": "fn $N() -> i32 { $V }", "rewrite": "fn rewritten_$N() -> i32 { $V }", "lang": "rs", "paths": ["allowed/big"], "apply": true, "preview_token": big_token}),
            &ctx,
            &egress,
        )
        .unwrap();
    // Formatter notices are appended after call_ast returns; the ast output
    // itself before any formatter notice must stay within 32_000 bytes.
    let ast_body = big_applied
        .output
        .split("\n[truncated at 32000 bytes]")
        .next()
        .unwrap_or(&big_applied.output);
    let tail: String = big_applied
        .output
        .chars()
        .rev()
        .take(200)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert!(
        big_applied.output.contains("[truncated at 32000 bytes]") && ast_body.len() <= 32_000,
        "expected capped apply output, got len={} body_len={} tail={tail:?}",
        big_applied.output.len(),
        ast_body.len()
    );
    let after_marker = big_applied
        .output
        .split_once("[truncated at 32000 bytes]")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    assert!(
        after_marker.trim().is_empty()
            || after_marker.contains("formatted")
            || after_marker.contains("rustfmt"),
        "unexpected trailing bytes after truncation marker: len={} tail={tail:?}",
        after_marker.len()
    );

    std::fs::remove_dir_all(&outside_dir).ok();
    std::fs::remove_dir_all(&fixture.root).ok();
}
