//! Windows-only checks for the W2 worker execution path: an unconfined
//! (`Mode::Off`) command runs through PowerShell, and closing its Job object
//! kills the whole process tree. These run on the ci.yml windows-latest job;
//! they only compile here (`cargo check --tests --target x86_64-pc-windows-gnu`).
#![cfg(windows)]

use harness::windows_exec_seam::{run_unconfined, spawn_script};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{CloseHandle, STILL_ACTIVE},
    System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
};

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "entropy-windows-exec-{name}-{}",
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

/// Poll until the worker's child has recorded its PID, so the test never
/// inspects a process that has not started yet.
fn wait_for_pid(pidfile: &Path, child: &mut std::process::Child) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(pidfile) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                return pid;
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            use std::io::Read;
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .take(4096)
                .read_to_string(&mut stderr)
                .unwrap();
            let mut stdout = Vec::new();
            child
                .stdout
                .take()
                .unwrap()
                .take(4096)
                .read_to_end(&mut stdout)
                .unwrap();
            panic!(
                "PowerShell exited before child readiness ({status}): {stderr}; stdout: {}",
                String::from_utf8_lossy(&stdout)
            );
        }
        assert!(
            Instant::now() < deadline,
            "no child readiness at {} (worker PID {})",
            pidfile.display(),
            child.id()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

// Run a second copy of this test binary under the worker. No second shell,
// nested quoting or PowerShell startup profile is involved in readiness.
#[test]
fn job_descendant() {
    let Some(path) = std::env::var_os("ENTROPY_TEST_CHILD_PID_FILE") else {
        return;
    };
    let path = PathBuf::from(path);
    let ready = path.with_extension("ready");
    std::fs::write(&ready, std::process::id().to_string()).unwrap();
    std::fs::rename(ready, path).unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

#[test]
fn unconfined_command_runs_through_powershell() {
    let root = temp_root("run");
    let (output, unconfined, interrupted) = run_unconfined(
        &root,
        "sh",
        &["-c", "Write-Output 'entropy-w2-hello'; exit 7"],
    )
    .expect("the unconfined PowerShell path runs the command");
    assert!(interrupted.is_none(), "the command was not cancelled");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("entropy-w2-hello"), "stdout was: {stdout}");
    assert_eq!(output.status.code(), Some(7));
    assert!(unconfined.is_some(), "the run reports why it is unconfined");
}

#[test]
fn closing_the_job_kills_the_whole_tree() {
    let root = temp_root("job");
    let pidfile = root.join("child.pid");
    // Let the descendant report its own readiness. Keep the parent alive
    // until job close so shell teardown cannot race the liveness check.
    let escape = |p: &Path| p.to_str().unwrap().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference='Stop'; [Environment]::SetEnvironmentVariable('ENTROPY_TEST_CHILD_PID_FILE','{}'); & '{}' '--exact' 'job_descendant' '--nocapture'; exit $LASTEXITCODE\n",
        escape(&pidfile),
        escape(&std::env::current_exe().unwrap())
    );
    let (mut child, mut job) = spawn_script(&root, &script).expect("spawn the worker");
    let pid = wait_for_pid(&pidfile, &mut child);
    assert_ne!(pid, child.id());
    assert!(child.try_wait().unwrap().is_none(), "worker exited early");
    assert!(
        process_alive(pid),
        "child {pid} should be alive before the close"
    );
    // Closing the job ends the whole tree, exactly as stop, timeout and cancel
    // do on the worker path.
    job.close();
    let deadline = Instant::now() + Duration::from_secs(60);
    while process_alive(pid) || child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "worker or child {pid} survived the job close"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::remove_dir_all(root).unwrap();
}
