//! `project-clone` in a terminal lets SSH ask for a passphrase.

#![cfg(target_os = "linux")]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn project_clone_in_a_terminal_can_ask_for_a_passphrase() {
    let dir = harness::controller::Controller::scratch("clone-prompt");
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    harness::controller::Controller::seed_fixture_catalog(&state).unwrap();
    // A stand-in for SSH that reads a passphrase from the terminal.
    let ssh = dir.join("ssh");
    std::fs::write(
        &ssh,
        "#!/bin/sh\nread -r answer </dev/tty || exit 1\nprintf '%s' \"$answer\" > \"$PROMPT_ANSWER\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let answer = dir.join("answer");
    let command = format!(
        "exec '{}' project-clone --dir '{}' --name clone --git-url git@example.invalid:a/b.git",
        env!("CARGO_BIN_EXE_entropy-cli"),
        state.display()
    );
    let mut child = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .env("SHELL", "/bin/sh")
        .env("GIT_SSH_COMMAND", &ssh)
        .env("PROMPT_ANSWER", &answer)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    std::thread::sleep(Duration::from_secs(2));
    input.write_all(b"passphrase\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let ended = child.try_wait().unwrap().is_some();
    let _ = child.kill();
    let _ = child.wait();
    let read = std::fs::read_to_string(&answer).unwrap_or_default();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(ended, "the clone waited for the terminal");
    assert_eq!(read, "passphrase");
}
