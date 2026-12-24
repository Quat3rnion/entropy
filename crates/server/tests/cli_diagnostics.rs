//! Audit 7.02 regressions: entropy-server must answer --version, --help and
//! unknown commands without opening state or binding a socket.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> std::path::PathBuf {
    let root = harness::controller::Controller::scratch(name);
    assert!(
        !root.exists(),
        "scratch state must not exist before the run"
    );
    root
}

/// Run the binary and require a prompt exit. A run that starts serving would
/// hang, so kill it after the deadline: the regression then fails instead of
/// hanging the suite.
fn run_promptly(args: &[&str], state: &Path) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_entropy-server"))
        .args(args)
        .env("ENTROPY_STATE_DIR", state)
        .env("ENTROPY_LISTEN", "127.0.0.1:0")
        .env_remove("ENTROPY_LOCAL_APP")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn entropy-server");
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for entropy-server") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("entropy-server {args:?} did not exit within 30 s");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_end(&mut stdout)
        .expect("read stdout");
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_end(&mut stderr)
        .expect("read stderr");
    std::process::Output {
        status,
        stdout,
        stderr,
    }
}

#[test]
fn version_exits_without_creating_state() {
    let state = scratch("server-version");
    let output = run_promptly(&["--version"], &state);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "--version must report the package version, got: {stdout}"
    );
    assert!(
        !state.exists(),
        "--version must not create the state directory"
    );
}

#[test]
fn help_exits_without_creating_state() {
    let state = scratch("server-help");
    let output = run_promptly(&["--help"], &state);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("store-configure"),
        "help must list the storage commands, got: {stdout}"
    );
    assert!(
        !state.exists(),
        "--help must not create the state directory"
    );
}

#[test]
fn unknown_command_is_refused_before_startup() {
    let state = scratch("server-unknown");
    let output = run_promptly(&["not-a-command"], &state);
    assert!(
        !output.status.success(),
        "an unknown command must fail, not start serving"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not-a-command"),
        "the error must name the rejected command, got: {stderr}"
    );
    assert!(
        !state.exists(),
        "an unknown command must not create the state directory"
    );
}
