//! A managed command must not destroy bytes that the controller cannot
//! attribute to it. Denied content goes to a private quarantine first.

use super::{ManagedProcess, ProcessOutcome};
use crate::fixture::DisposableRepo;
use crate::sandbox::{Mode, Sandbox};
use crate::workspace::Workspace;
use std::path::{Path, PathBuf};

fn sandbox(state: &Path) -> Sandbox {
    let mut sandbox = Sandbox::default();
    sandbox.settings.sandbox.mode = Mode::Off;
    sandbox.state_dir = Some(state.to_path_buf());
    sandbox
}

/// Every quarantined copy of `path`.
fn quarantined(state: &Path, path: &str) -> Vec<String> {
    let Ok(runs) = std::fs::read_dir(state.join("command-quarantine")) else {
        return Vec::new();
    };
    runs.filter_map(|run| std::fs::read_to_string(run.ok()?.path().join(path)).ok())
        .collect()
}

fn run(project: &DisposableRepo, state: &Path, script: &str) -> ProcessOutcome {
    let ws = Workspace::new(project.root.clone());
    ManagedProcess::new(&ws, "card", "owner")
        .with_sandbox(sandbox(state))
        .run("sh", &["-c", script])
        .expect("run")
}

fn state_dir(label: &str) -> (DisposableRepo, PathBuf) {
    let state = DisposableRepo::new(label);
    let root = state.root.canonicalize().unwrap();
    (state, root)
}

#[test]
fn denied_content_is_kept_before_it_is_reverted_or_removed() {
    let project = DisposableRepo::new("quarantine-project");
    let (_keep, state) = state_dir("quarantine-state");
    let original = project.read("config.rs");

    let outcome = run(
        &project,
        &state,
        "printf 'operator edit' > config.rs; printf 'operator notes' > notes.md",
    );

    assert_eq!(outcome.denied_paths, ["config.rs", "notes.md"]);
    assert_eq!(project.read("config.rs"), original);
    assert!(!project.root.join("notes.md").exists());
    assert_eq!(quarantined(&state, "config.rs"), ["operator edit"]);
    assert_eq!(quarantined(&state, "notes.md"), ["operator notes"]);
    let footer = &outcome.terminal_footer;
    assert!(footer.contains("command-quarantine"), "{footer}");
    assert!(footer.contains("config.rs"), "{footer}");
    assert!(footer.contains("notes.md"), "{footer}");
}

#[test]
fn a_quarantine_failure_leaves_the_files_and_fails_the_command() {
    let project = DisposableRepo::new("quarantine-fail-project");
    let (keep, state) = state_dir("quarantine-fail-state");
    // A file where the directory must be.
    keep.write("command-quarantine", "not a directory");
    let ws = Workspace::new(project.root.clone());

    let error = ManagedProcess::new(&ws, "card", "owner")
        .with_sandbox(sandbox(&state))
        .run(
            "sh",
            &[
                "-c",
                "printf 'operator edit' > config.rs; printf new > notes.md",
            ],
        )
        .expect_err("the command must fail");

    assert!(error.to_string().contains("quarantine"), "{error}");
    assert_eq!(project.read("config.rs"), "operator edit");
    assert_eq!(project.read("notes.md"), "new");
}

#[test]
fn a_removed_directory_and_a_replaced_file_are_restored() {
    let project = DisposableRepo::new("quarantine-tree-project");
    let (_keep, state) = state_dir("quarantine-tree-state");
    project.write("src/lib.rs", "library");
    let original = project.read("app.rs");

    let outcome = run(
        &project,
        &state,
        "rm -r src; rm app.rs; mkdir app.rs; printf inner > app.rs/file",
    );

    assert_eq!(outcome.exit_status, 0, "{}", outcome.stderr);
    assert_eq!(project.read("src/lib.rs"), "library");
    assert_eq!(project.read("app.rs"), original);
    assert_eq!(quarantined(&state, "app.rs/file"), ["inner"]);
}

#[cfg(unix)]
#[test]
fn a_restored_file_keeps_its_mode_and_one_copy_set_remains() {
    use std::os::unix::fs::PermissionsExt;
    let project = DisposableRepo::new("quarantine-mode-project");
    let (_keep, state) = state_dir("quarantine-mode-state");
    project.write("run.sh", "#!/bin/sh\n");
    std::fs::set_permissions(
        project.path("run.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    run(&project, &state, "printf changed > run.sh");

    let mode = std::fs::metadata(project.path("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    let originals = state.join("command-originals");
    // At most the copies that the next command of this root can reuse.
    assert!(std::fs::read_dir(originals).map_or(0, |entries| entries.count()) <= 1);
}

#[cfg(unix)]
#[test]
fn a_new_quarantine_removes_the_ones_older_than_30_days() {
    let project = DisposableRepo::new("quarantine-age-project");
    let (keep, state) = state_dir("quarantine-age-state");
    keep.write("command-quarantine/old/file", "old");
    keep.write("command-quarantine/recent/file", "recent");
    let age = std::time::Duration::from_secs(31 * 24 * 60 * 60);
    std::fs::File::open(state.join("command-quarantine/old"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - age)
        .unwrap();

    run(&project, &state, "printf new > notes.md");

    assert!(!state.join("command-quarantine/old").exists());
    assert!(state.join("command-quarantine/recent").exists());
    assert_eq!(quarantined(&state, "notes.md"), ["new"]);
}

#[test]
fn an_edit_between_two_commands_is_what_the_second_restores() {
    let project = DisposableRepo::new("quarantine-between-project");
    let (_keep, state) = state_dir("quarantine-between-state");
    project.write("notes.md", "first");
    project.write("other.md", "other");
    std::thread::sleep(std::time::Duration::from_millis(2100));
    run(&project, &state, "true");
    project.write("notes.md", "operator");

    run(&project, &state, "printf denied > notes.md; rm other.md");

    assert_eq!(project.read("notes.md"), "operator");
    assert_eq!(project.read("other.md"), "other");
}

/// A run of another project with one sparse file.
fn other_run(state: &Path, name: &str, gib: u64) {
    let run = state.join("command-quarantine").join(name);
    std::fs::create_dir_all(&run).unwrap();
    std::fs::File::create(run.join("data"))
        .unwrap()
        .set_len(gib * 1024 * 1024 * 1024)
        .unwrap();
}

#[test]
fn a_full_quarantine_of_one_project_does_not_stop_another() {
    let project = DisposableRepo::new("quarantine-other-project");
    let (_keep, state) = state_dir("quarantine-other-state");
    other_run(&state, "0000000000000000-recent", 11);
    let outcome = run(&project, &state, "true");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn a_command_does_not_start_above_the_total_quarantine_limit() {
    let project = DisposableRepo::new("quarantine-total-project");
    let (_keep, state) = state_dir("quarantine-total-state");
    for name in [
        "0000000000000000-a",
        "1111111111111111-b",
        "old-without-project",
    ] {
        other_run(&state, name, 14);
    }
    let ws = Workspace::new(project.root.clone());
    let error = ManagedProcess::new(&ws, "card", "owner")
        .with_sandbox(sandbox(&state))
        .run("sh", &["-c", "echo ran > ran"])
        .expect_err("over the total limit");
    assert!(error.to_string().contains("all projects"), "{error}");
    assert!(!project.path("ran").exists());
}
