//! The controller keeps a `sudo` password in memory, so no other process of its
//! user may read that memory.
#![cfg(target_os = "linux")]

use harness::controller::Controller;
use std::time::{Duration, Instant};

#[test]
fn a_process_of_the_same_user_cannot_read_the_controller() {
    let dir = Controller::scratch("protected");
    Controller::seed_fixture_catalog(&dir).unwrap();
    let mut server = std::process::Command::new(env!("CARGO_BIN_EXE_entropy-server"))
        .env("ENTROPY_STATE_DIR", &dir)
        .env("ENTROPY_LISTEN", "127.0.0.1:0")
        .env("ENTROPY_MODELS_DEV_URL", "http://127.0.0.1:0")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let environment = format!("/proc/{}/environ", server.id());
    let start = Instant::now();
    let refused = loop {
        match std::fs::read(&environment) {
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => break true,
            _ if start.elapsed() > Duration::from_secs(20) => break false,
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let running = server.try_wait().unwrap().is_none();
    let _ = server.kill();
    let _ = server.wait();
    assert!(running, "the controller stopped");
    assert!(refused, "the environment of the controller is readable");
}
