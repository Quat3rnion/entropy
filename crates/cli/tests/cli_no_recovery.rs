//! A command that writes one row must not run restart recovery.

use harness::controller::Controller;
use harness::sessions::SessionStatus;
use std::process::Command;

#[test]
fn inject_leaves_a_running_session_running() {
    let dir = Controller::scratch("cli-no-recovery");
    let first = Controller::open_fixture(&dir, 1).unwrap();
    let session = first
        .sessions
        .create("worker", "no-such-project", "live work")
        .unwrap();
    drop(first);

    let output = Command::new(env!("CARGO_BIN_EXE_entropy-cli"))
        .arg("inject")
        .arg("--dir")
        .arg(&dir)
        .args(["--session", &session.id, "--kind", "steer", "--text", "go"])
        .env("ENTROPY_MODELS_DEV_URL", "http://127.0.0.1:0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let c = Controller::open_quiet(&dir, 1).unwrap();
    assert_eq!(
        c.sessions.get(&session.id).unwrap().unwrap().status,
        SessionStatus::Running
    );
    drop(c);
    std::fs::remove_dir_all(dir).unwrap();
}
