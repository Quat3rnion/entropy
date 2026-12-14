//! Audit 7.02 regressions: the CLI keeps its version entry points side-effect
//! free and reports a bad state directory with a useful message, not a panic.

use std::process::Command;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_entropy-cli"))
}

#[test]
fn version_subcommand_still_reports_the_version() {
    let output = cli().arg("version").output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "the version subcommand must report the package version, got: {stdout}"
    );
}

#[test]
fn version_flag_reports_the_version_without_side_effects() {
    let output = cli().arg("--version").output().unwrap();
    assert!(
        output.status.success(),
        "--version must be accepted: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "--version must report the package version, got: {stdout}"
    );
}

#[test]
fn bad_state_exits_with_a_message_not_a_panic() {
    let dir = harness::controller::Controller::scratch("cli-bad-state");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("board.db"), b"not a database").unwrap();
    let output = cli()
        .args(["sessions", "--dir", dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!output.status.success(), "a bad state directory must fail");
    assert_eq!(
        output.status.code(),
        Some(1),
        "a bad state must exit 1, not panic with a backtrace"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked"),
        "a bad state must not panic: {stderr}"
    );
    assert!(
        stderr.contains("cannot open controller state"),
        "the error must name the state path and the cause: {stderr}"
    );
}
