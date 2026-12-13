//! Windows-only checks for the W6 ConPTY terminal sessions: a session runs
//! one command inside a pseudoconsole, records its state, ends with the
//! child's exit code, and stop, timeout and cancel end the whole tree.
//! These run on the ci.yml windows-latest job; they only compile here
//! (`cargo check --tests --target x86_64-pc-windows-gnu`).
#![cfg(windows)]

use harness::windows_terminal_seam::{parse_session_state, session_script, ParsedState, Session};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{CloseHandle, STILL_ACTIVE},
    System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
};

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "entropy-windows-terminal-{name}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("create the temp root");
    root
}

/// Whether a process is still running: `OpenProcess` must succeed and report
/// `STILL_ACTIVE`. A terminated or vanished process fails one of those.
fn process_alive(pid: u32) -> bool {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe {
        CloseHandle(handle);
    }
    ok != 0 && code == STILL_ACTIVE as u32
}

/// Poll until a file exists and is non-empty, so the test never inspects a
/// record the session has not written yet.
fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if path.metadata().is_ok_and(|meta| meta.len() > 0) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the file {} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn script_for(root: &Path, name: &str, command: &str) -> PathBuf {
    let path = root.join(format!("{name}.ps1"));
    let text = session_script(
        None,
        &Default::default(),
        command,
        &root.join(format!("{name}.json")),
    );
    std::fs::write(&path, format!("\u{feff}{text}")).expect("write the session script");
    path
}

fn spawn(root: &Path, script: &Path) -> Session {
    spawn_with_env(root, script, &[])
}

fn spawn_with_env(root: &Path, script: &Path, env: &[(String, String)]) -> Session {
    Session::spawn(
        harness::windows_exec_seam::powershell_program(),
        &[
            "-NoProfile",
            "-NonInteractive",
            "-File",
            &script.to_string_lossy(),
        ],
        root,
        env,
        120,
        30,
    )
    .expect("spawn the terminal session")
}

#[test]
fn session_runs_a_command_and_records_its_state() {
    let root = temp_root("run");
    let script = script_for(
        &root,
        "run",
        "Set-Location $env:TEMP; Write-Output 'entropy-w6-hello'; exit 7",
    );
    let mut session = spawn(&root, &script);
    let (code, output, interrupted) = session
        .wait(None, Some(Instant::now() + Duration::from_secs(120)))
        .expect("the session waits");
    assert!(interrupted.is_none(), "the command was not cancelled");
    assert_eq!(code, 7, "the session reports the child's exit code");
    let stdout = String::from_utf8_lossy(&output);
    assert!(
        stdout.contains("entropy-w6-hello"),
        "state written: {}; stdout was: {stdout}",
        root.join("run.json").is_file()
    );
    // The state file records the cwd the session ended in.
    let state_file = root.join("run.json");
    wait_for_file(&state_file);
    let data = std::fs::read(&state_file).expect("read the state file");
    let parsed: ParsedState =
        parse_session_state(&data, &root, None, &[]).expect("the state file parses");
    assert!(
        parsed.cwd.is_empty()
            || parsed
                .cwd
                .to_uppercase()
                .starts_with(&root.to_string_lossy().to_uppercase()),
        "the session recorded an unsafe cwd: {:?}",
        parsed.cwd
    );
    drop(session);
}

#[test]
fn timeout_ends_the_whole_tree_with_the_timeout_exit_code() {
    let root = temp_root("timeout");
    let pidfile = root.join("child.pid");
    let script = script_for(
        &root,
        "timeout",
        &format!(
            "$p = Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 120' -PassThru -NoNewWindow; $p.Id | Out-File -FilePath '{}' -NoNewline -Encoding ascii; Start-Sleep -Seconds 120",
            pidfile.display()
        ),
    );
    let mut session = spawn(&root, &script);
    wait_for_file(&pidfile);
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("read the child PID")
        .trim()
        .parse()
        .expect("parse the child PID");
    assert!(
        process_alive(pid),
        "child {pid} should be alive before the timeout"
    );
    let (code, _output, interrupted) = session
        .wait(None, Some(Instant::now() + Duration::from_millis(500)))
        .expect("the session waits");
    assert!(interrupted.is_none(), "a timeout is not a cancel");
    assert_eq!(code, 124, "the timeout reports the coreutils exit code");
    let deadline = Instant::now() + Duration::from_secs(60);
    while process_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "child {pid} survived the session end"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(session);
}

#[test]
fn cancel_ends_the_whole_tree() {
    let root = temp_root("cancel");
    let pidfile = root.join("child.pid");
    let script = script_for(
        &root,
        "cancel",
        &format!(
            "$p = Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 120' -PassThru -NoNewWindow; $p.Id | Out-File -FilePath '{}' -NoNewline -Encoding ascii; Start-Sleep -Seconds 120",
            pidfile.display()
        ),
    );
    let mut session = spawn(&root, &script);
    wait_for_file(&pidfile);
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("read the child PID")
        .trim()
        .parse()
        .expect("parse the child PID");
    assert!(
        process_alive(pid),
        "child {pid} should be alive before the cancel"
    );
    let token = harness::windows_terminal_seam::stopped_cancellation();
    let (code, _output, interrupted) = session
        .wait(
            Some(&token),
            Some(Instant::now() + Duration::from_secs(120)),
        )
        .expect("the session waits");
    assert_eq!(interrupted, Some("session stopped"));
    assert_ne!(code, 0);
    let deadline = Instant::now() + Duration::from_secs(60);
    while process_alive(pid) {
        assert!(Instant::now() < deadline, "child {pid} survived the cancel");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(session);
}

#[test]
fn session_merges_stdout_and_stderr_into_one_stream() {
    // ConPTY presents one console: what the child writes to stdout and what
    // it writes to stderr both land in the single captured stream.
    let root = temp_root("streams");
    let script = script_for(
        &root,
        "streams",
        "Write-Output 'out-stream-line'; Write-Error 'err-stream-line'; exit 3",
    );
    let mut session = spawn(&root, &script);
    let (code, output, interrupted) = session
        .wait(None, Some(Instant::now() + Duration::from_secs(120)))
        .expect("the session waits");
    drop(session);
    assert!(interrupted.is_none(), "the command was not cancelled");
    assert_eq!(code, 3, "the session reports the child's exit code");
    let text = String::from_utf8_lossy(&output);
    assert!(
        text.contains("out-stream-line"),
        "stdout was missing from the merged stream: {text}"
    );
    assert!(
        text.contains("err-stream-line"),
        "stderr was missing from the merged stream: {text}"
    );
}

#[test]
fn session_carries_a_unicode_environment_block() {
    // The environment block is UTF-16 and flagged CREATE_UNICODE_ENVIRONMENT,
    // so a non-ASCII value reaches the child intact.
    let root = temp_root("unicode-env");
    let secret = "héllo — 世界 ✓";
    let script = script_for(&root, "unicode", "Write-Output $env:ENTROPY_UNICODE");
    let mut session = spawn_with_env(
        &root,
        &script,
        &[("ENTROPY_UNICODE".to_string(), secret.to_string())],
    );
    let (code, output, interrupted) = session
        .wait(None, Some(Instant::now() + Duration::from_secs(120)))
        .expect("the session waits");
    drop(session);
    assert!(interrupted.is_none(), "the command was not cancelled");
    assert_eq!(code, 0, "the command should succeed");
    let text = String::from_utf8_lossy(&output);
    assert!(
        text.contains(secret),
        "the Unicode environment value did not reach the child: {text}"
    );
}

#[test]
fn resize_changes_the_console_size_the_child_sees() {
    let root = temp_root("resize");
    let first = root.join("width1.txt");
    let second = root.join("width2.txt");
    let flag = root.join("flag");
    let command = format!(
        "[IO.File]::WriteAllText('{}', [string]$Host.UI.RawUI.WindowSize.Width); while (-not (Test-Path -LiteralPath '{}')) {{ Start-Sleep -Milliseconds 50 }}; Start-Sleep -Milliseconds 200; [IO.File]::WriteAllText('{}', [string]$Host.UI.RawUI.WindowSize.Width)",
        first.display(),
        flag.display(),
        second.display()
    );
    let script = script_for(&root, "resize", &command);
    let mut session = spawn(&root, &script);
    wait_for_file(&first);
    session.resize(100, 40).expect("resize the pseudoconsole");
    std::fs::write(&flag, b"1").expect("raise the flag");
    let (_code, _output, interrupted) = session
        .wait(None, Some(Instant::now() + Duration::from_secs(120)))
        .expect("the session waits");
    assert!(interrupted.is_none());
    let before = std::fs::read_to_string(&first).expect("read the first width");
    wait_for_file(&second);
    let after = std::fs::read_to_string(&second).expect("read the second width");
    assert_ne!(before, after, "the resize did not reach the child");
    assert_eq!(after.trim(), "100", "the child saw width {after}");
    drop(session);
}
