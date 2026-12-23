//! Without TMPDIR the controller keeps its scratch files in the state directory.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

fn start(root: &Path) -> Child {
    start_with(root, None)
}

fn start_with(root: &Path, tmpdir: Option<&Path>) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_entropy-server"));
    match tmpdir {
        Some(dir) => command.env("TMPDIR", dir),
        None => command.env_remove("TMPDIR"),
    };
    command
        .env_remove("ENTROPY_WEB_DIR")
        .env("HOME", root)
        .env("ENTROPY_STATE_DIR", root.join("state"))
        .env("ENTROPY_LISTEN", "127.0.0.1:0")
        .env("ENTROPY_MODELS_DEV_URL", "http://127.0.0.1:0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn listening(server: &mut Child) -> bool {
    let mut first = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    first.starts_with("entropy controller listening")
}

fn fixture(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("entropy-scratch-{}-{name}", std::process::id()));
    harness::controller::Controller::seed_fixture_catalog(&root.join("state")).unwrap();
    root
}

#[test]
fn the_server_creates_a_private_scratch_directory() {
    let root = fixture("private");
    let mut server = start(&root);
    let up = listening(&mut server);
    let mode =
        std::fs::metadata(root.join("state/scratch")).map(|meta| meta.permissions().mode() & 0o777);
    let _ = server.kill();
    let _ = server.wait();
    std::fs::remove_dir_all(root).unwrap();
    assert!(up);
    assert_eq!(mode.ok(), Some(0o700));
}

#[test]
fn an_unusable_scratch_directory_stops_the_start() {
    let root = fixture("unusable");
    std::fs::write(root.join("state/scratch"), "not a directory").unwrap();
    let message = refused(start(&root));
    std::fs::remove_dir_all(root).unwrap();
    assert!(message.contains("scratch directory"), "{message}");
}

#[test]
fn a_tmpdir_that_the_sandbox_cannot_mount_stops_the_start() {
    let root = fixture("inside");
    let message = refused(start_with(&root, Some(&root.join("state/worktrees"))));
    let mut server = start_with(&root, Some(&root.join("state/scratch")));
    let up = listening(&mut server);
    let _ = server.kill();
    let _ = server.wait();
    std::fs::remove_dir_all(root).unwrap();
    assert!(message.contains("in the state directory"), "{message}");
    assert!(up);
}

/// The message of a server that must not start.
fn refused(mut server: Child) -> String {
    let up = listening(&mut server);
    if up {
        let _ = server.kill();
    }
    let status = server.wait().unwrap();
    let mut message = String::new();
    server
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut message)
        .unwrap();
    assert!(!up && !status.success(), "{message}");
    message
}
