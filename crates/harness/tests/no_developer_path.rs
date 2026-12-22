//! Installed files must not need a directory of the development host.

use std::path::Path;

#[test]
fn shipped_files_name_no_developer_directory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let found: Vec<&str> = [
        "crates/harness/src/types.rs",
        "crates/harness/src/fs.rs",
        "crates/harness/src/browser.rs",
        "crates/harness/src/controller.rs",
        "crates/harness/src/git_projects.rs",
        "scripts/install.sh",
        "scripts/backup.sh",
        "scripts/restore.sh",
        "Containerfile",
        "compose.yaml",
    ]
    .into_iter()
    .filter(|file| {
        std::fs::read_to_string(root.join(file))
            .unwrap()
            .contains("/arboretum")
    })
    .collect();
    assert!(found.is_empty(), "{found:?}");
}
