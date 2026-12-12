//! Windows-only regression for the bounded SSH execution (milestone W6 of
//! the Windows port): `capture` must start a local dummy child, return its
//! output, and stay inside the deadline. No network, no sshd, no real host.
#![cfg(windows)]

use harness::hosts_seam::{capture_for_test, Output};
use std::process::Command;
use std::time::Duration;

#[test]
fn refuses_a_thread_owned_by_a_different_process() {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    let thread = unsafe { GetCurrentThreadId() };
    let wrong_owner = std::process::id().wrapping_add(1);
    harness::hosts_seam::check_thread_owner(thread, std::process::id()).unwrap();
    let err = harness::hosts_seam::check_thread_owner(thread, wrong_owner).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn capture_runs_a_local_dummy_child_and_returns_its_output() {
    let mut command = Command::new("cmd.exe");
    command.args(["/C", "echo entropy-capture-probe"]);
    let out: Output = capture_for_test(&mut command, Duration::from_secs(30))
        .expect("the dummy child must run inside the deadline");
    assert_eq!(out.code, Some(0), "the dummy child must exit cleanly");
    assert!(
        out.stdout.contains("entropy-capture-probe"),
        "the dummy child's output must be captured"
    );
    assert!(!out.timed_out);
    assert!(!out.truncated);
}
