//! A symbolic link in a narrowed Managed workspace never widens what the
//! worker can reach.

use super::{Mode, ProjectSettings, Sandbox, WorkspaceMode};
use crate::fixture::DisposableRepo;
use std::os::unix::fs::symlink;
use std::path::Path;

fn managed() -> Sandbox {
    let mut settings = ProjectSettings::default();
    settings.sandbox.mode = Mode::Required;
    settings.sandbox.workspace = WorkspaceMode::Managed;
    settings.sandbox.workspace_rules.read = vec!["docs/**".into()];
    Sandbox {
        settings,
        ..Default::default()
    }
}

fn stdout(root: &Path, script: &str) -> Result<String, String> {
    managed()
        .run(root, "sh", &["-c", script], &[], None, "target")
        .map(|out| String::from_utf8_lossy(&out.output.stdout).into_owned())
}

#[test]
fn links_to_denied_or_outside_files_are_not_mounted() {
    if !Path::new("/usr/bin/bwrap").exists() {
        return;
    }
    let outside = DisposableRepo::new("narrow-link-outside");
    outside.write("id_key", "outside-secret\n");
    let repo = DisposableRepo::new("narrow-link-project");
    repo.write("docs/readme.md", "readable\n");
    repo.write("secrets/prod.env", "denied-secret\n");
    symlink(&outside.root, repo.path("docs/keys")).unwrap();
    symlink("../secrets/prod.env", repo.path("docs/env")).unwrap();

    let out = stdout(
        &repo.root,
        "cat docs/readme.md; cat docs/keys/id_key docs/env; \
         echo changed > docs/keys/id_key; exit 0",
    )
    .expect("run");

    assert!(out.contains("readable"), "{out}");
    assert!(!out.contains("secret"), "{out}");
    assert_eq!(outside.read("id_key"), "outside-secret\n");
}

#[test]
fn a_linked_build_directory_is_refused() {
    if !Path::new("/usr/bin/bwrap").exists() {
        return;
    }
    let outside = DisposableRepo::new("narrow-target-outside");
    let repo = DisposableRepo::new("narrow-target-project");
    repo.write("docs/readme.md", "readable\n");
    symlink(&outside.root, repo.path("target")).unwrap();

    let result = stdout(&repo.root, "echo planted > target/planted; true");

    assert!(!outside.root.join("planted").exists());
    let error = result.expect_err("a linked build directory must be refused");
    assert!(error.contains("symbolic link"), "{error}");
}
