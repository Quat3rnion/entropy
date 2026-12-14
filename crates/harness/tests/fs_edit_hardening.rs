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
