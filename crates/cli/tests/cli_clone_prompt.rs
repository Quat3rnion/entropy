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

#[test]
fn an_interrupt_at_the_passphrase_prompt_leaves_nothing() {
    let dir = harness::controller::Controller::scratch("clone-interrupt");
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    harness::controller::Controller::seed_fixture_catalog(&state).unwrap();
    // Like SSH at its prompt: no echo, then a wait for the terminal.
    let ssh = dir.join("ssh");
    std::fs::write(
        &ssh,
        "#!/bin/sh\nstty -echo </dev/tty\n: > \"$PROMPT_SHOWN\"\nread -r answer </dev/tty\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let shown = dir.join("shown");
    let status = dir.join("status");
    let terminal = dir.join("terminal");
    // The shell catches the interrupt, so that it can report what follows.
    let command = format!(
        "trap : INT; '{}' project-clone --dir '{}' --name clone --git-url git@example.invalid:a/b.git; \
         echo $? > '{}'; stty -a </dev/tty > '{}'",
        env!("CARGO_BIN_EXE_entropy-cli"),
        state.display(),
        status.display(),
        terminal.display()
    );
    let mut child = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .env("SHELL", "/bin/sh")
        .env("GIT_SSH_COMMAND", &ssh)
        .env("PROMPT_SHOWN", &shown)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !shown.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    input.write_all(b"\x03").unwrap();
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    let status = std::fs::read_to_string(&status).unwrap_or_default();
    let terminal = std::fs::read_to_string(&terminal).unwrap_or_default();
    let projects = harness::controller::Controller::open_fixture(&state, 1)
        .unwrap()
        .board
        .projects()
        .unwrap();
    let clones = std::fs::read_dir(state.join("projects")).map_or(0, |entries| entries.count());
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(status.trim(), "130", "the exit status shows the interrupt");
    assert!(projects.is_empty(), "{projects:?}");
    assert_eq!(clones, 0);
    assert!(
        terminal.split_whitespace().any(|flag| flag == "echo"),
        "{terminal}"
    );
}
