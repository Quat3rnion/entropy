//! Checkouts below the state directory run in the sandbox. The rest of the
//! state directory stays out of reach.

use super::{Mode, Sandbox};
use crate::fixture::DisposableRepo;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@localhost",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A state directory with secrets, two cloned projects and a linked
/// worktree of project `p` below `scratch`.
fn layout(label: &str) -> (DisposableRepo, PathBuf) {
    let keep = DisposableRepo::new(label);
    keep.write("state/secret.key", "state-secret\n");
    keep.write("state/scratch/other/file", "sibling-secret\n");
    let state = keep.path("state").canonicalize().unwrap();
    for name in ["p", "q"] {
        let project = state.join("projects").join(name);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("app.txt"), format!("app-{name}\n")).unwrap();
        git(&project, &["init", "-q"]);
        git(&project, &["add", "app.txt"]);
        git(&project, &["commit", "-qm", "init"]);
    }
    git(
        &state.join("projects/p"),
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            state.join("scratch/x").to_str().unwrap(),
        ],
    );
    (keep, state)
}

fn sandbox(state: &Path) -> Sandbox {
    let mut sandbox = Sandbox::default();
    sandbox.settings.sandbox.mode = Mode::Required;
    sandbox.state_dir = Some(state.to_path_buf());
    sandbox
}

#[test]
fn checkouts_below_the_state_directory_run_without_its_other_entries() {
    if !Path::new("/usr/bin/bwrap").exists() {
        return;
    }
    let (_keep, state) = layout("state-area-run");
    let script = format!(
        "cat app.txt; git log --oneline >/dev/null && echo git-ok; \
         cat {0}/secret.key {0}/scratch/other/file {0}/projects/q/app.txt; ls {0}/projects; exit 0",
        state.display()
    );
    for root in ["scratch/x", "projects/p"] {
        let out = sandbox(&state)
            .run(
                &state.join(root),
                "sh",
                &["-c", &script],
                &[],
                None,
                "target",
            )
            .unwrap_or_else(|error| panic!("{root}: {error}"));
        let text = String::from_utf8_lossy(&out.output.stdout);
        assert!(text.contains("app-p"), "{root}: {text}");
        assert!(text.contains("git-ok"), "{root}: {text}");
        assert!(!text.contains("secret"), "{root}: {text}");
        assert!(!text.contains("app-q"), "{root}: {text}");
        assert!(!text.lines().any(|line| line == "q"), "{root}: {text}");
    }
}

#[test]
fn other_state_paths_are_refused() {
    let (keep, state) = layout("state-area-refused");
    for name in ["profile", "command-quarantine/run"] {
        std::fs::create_dir_all(state.join(name)).unwrap();
    }
    symlink("../profile", state.join("scratch/link")).unwrap();
    let sandbox = sandbox(&state);
    for bad in [
        "",
        "scratch",
        "projects",
        "profile",
        "command-quarantine/run",
        "scratch/link",
        "scratch/../profile",
    ] {
        assert!(sandbox.assert_root(&state.join(bad)).is_err(), "{bad}");
    }
    assert!(
        sandbox.assert_root(&keep.root).is_err(),
        "state inside root"
    );
    for good in ["scratch/x", "projects/p"] {
        sandbox.assert_root(&state.join(good)).expect(good);
    }

    // A checkout that names the Git directory of a different project.
    let forged = state.join("scratch/forged");
    std::fs::create_dir_all(&forged).unwrap();
    std::fs::copy(state.join("scratch/x/.git"), forged.join(".git")).unwrap();
    assert!(sandbox.assert_root(&forged).is_err(), "forged link");
}
