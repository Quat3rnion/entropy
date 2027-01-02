//! The collector holds a bounded part of each output stream.

use super::command_output;
use std::process::Command;

const LIMIT: usize = 9 * 1024 * 1024;

#[test]
fn each_stream_keeps_a_bounded_head_and_tail() {
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "for fd in 1 2; do { echo first; head -c 20000000 /dev/zero; echo; echo last; } >&$fd; done",
    ]);
    let (output, _) = command_output(&mut command, None, None, true).unwrap();
    for stream in [&output.stdout, &output.stderr] {
        assert!(stream.len() < LIMIT, "{} bytes", stream.len());
        assert!(stream.starts_with(b"first\n"));
        assert!(stream.ends_with(b"last\n"));
        let text = String::from_utf8_lossy(stream);
        assert!(text.contains("[output truncated:"));
        // A strict parser must not accept a cut stream as complete.
        assert!(std::str::from_utf8(stream).is_err());
    }
}

#[test]
fn an_endless_command_still_ends_at_its_timeout() {
    let mut command = Command::new("timeout");
    command.args(["1", "sh", "-c", "while :; do echo xxxxxxxxxxxxxxxx; done"]);
    let (output, _) = command_output(&mut command, None, None, true).unwrap();
    assert_eq!(output.status.code(), Some(124));
    assert!(output.stdout.len() < LIMIT);
}

#[test]
fn a_short_output_is_unchanged() {
    let mut command = Command::new("sh");
    command.args(["-c", "printf out; printf err >&2"]);
    let (output, _) = command_output(&mut command, None, None, true).unwrap();
    assert_eq!(output.stdout, b"out");
    assert_eq!(output.stderr, b"err");
}

#[test]
fn unconfined_detached_descendant_stops_draining_after_timeout() {
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "echo before-detach; setsid sh -c 'sleep 6' </dev/null & echo after-detach",
    ]);
    let start = std::time::Instant::now();
    let (output, _) = command_output(&mut command, None, None, true).unwrap();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "drain waited too long: {:?}",
        start.elapsed()
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stdout.starts_with(b"before-detach\n")
            && String::from_utf8_lossy(&output.stdout).contains("after-detach\n"),
        "{:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}
