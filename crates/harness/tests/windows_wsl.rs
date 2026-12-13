//! Windows-only checks for the W4 WSL2 worker execution path: a project
//! that opted in runs worker commands in the distro under bubblewrap, with
//! no interop escape and no native fallback. These run on the ci.yml
//! windows-latest job; they only compile here (`cargo check --tests
//! --target x86_64-pc-windows-gnu`). On a host without a usable WSL
//! surface the confined run must refuse, never fall back. Set
//! `ENTROPY_REQUIRE_WSL=1` on a host with a live distro to make any
//! refusal a failure instead of an honest not_run.
#![cfg(windows)]

use harness::sandbox::Mode;
use harness::wsl_seam::{
    probe, run_test_command, run_test_command_with, to_wsl_path, TestCancellation, Unavailable,
};
use std::path::PathBuf;

/// The opt-in required live mode: with `ENTROPY_REQUIRE_WSL=1` every
/// refusal fails the suite, so a green run proves real execution.
fn require_live_wsl() -> bool {
    std::env::var("ENTROPY_REQUIRE_WSL").as_deref() == Ok("1")
}

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "entropy-windows-wsl-{name}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("create the temp root");
    root
}

#[test]
fn drive_paths_translate_to_wsl_mounts() {
    assert_eq!(
        to_wsl_path(std::path::Path::new(r"C:\Users\dev\project")).unwrap(),
        "/mnt/c/Users/dev/project"
    );
    // The verbatim local drive root the Windows temp API hands out.
    assert_eq!(
        to_wsl_path(std::path::Path::new(
            r"\\?\C:\Users\EntropyTest\AppData\Local\Temp\scratch"
        ))
        .unwrap(),
        "/mnt/c/Users/EntropyTest/AppData/Local/Temp/scratch"
    );
    assert!(to_wsl_path(std::path::Path::new(r"\\server\share")).is_err());
    assert!(to_wsl_path(std::path::Path::new(r"\\.\C:\x")).is_err());
}

#[test]
fn the_probe_reports_an_honest_surface() {
    match probe(None) {
        Ok(()) => eprintln!("WSL2 confinement probe: available"),
        Err(Unavailable::Surface(reason) | Unavailable::Confinement(reason)) => {
            assert!(!reason.is_empty());
            if require_live_wsl() {
                panic!("required WSL live mode: the surface is unavailable: {reason}");
            }
            eprintln!("WSL2 confined execution: not_run ({reason}); checking refusal only");
        }
    }
}

#[test]
fn an_unconfined_wsl_run_reports_why_it_is_unconfined() {
    let root = temp_root("unconfined");
    let result = run_test_command(
        &root,
        "sh",
        &["-c", "echo entropy-w4-hello; exit 5"],
        None,
        Mode::Off,
    );
    match result {
        Ok((output, unconfined, interrupted)) => {
            assert!(interrupted.is_none(), "the command was not cancelled");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("entropy-w4-hello"), "stdout was: {stdout}");
            assert_eq!(output.status.code(), Some(5));
            assert!(unconfined.is_some(), "the run reports why it is unconfined");
        }
        Err(err) => {
            if require_live_wsl() {
                panic!("required WSL live mode: the unconfined run was refused: {err}");
            }
            // Without wsl.exe the run must fail loudly, never switch to the
            // native surface.
            assert!(
                probe(None).is_err(),
                "the WSL surface was available but the run failed: {err}"
            );
        }
    }
}

#[test]
fn a_confined_wsl_run_is_bubblewrap_confined_without_interop() {
    let root = temp_root("confined");
    std::fs::write(root.join("marker.txt"), "content").expect("write the marker");
    let sibling = root.with_extension("outside");
    std::fs::write(&sibling, "outside").expect("write a marker outside the workspace");
    // Exit 40: the workspace is not visible inside the sandbox.
    // Exit 41: a Windows drive leaked into the sandbox mounts.
    // Exit 42: a Windows binary is reachable through the sandbox PATH.
    let script = "test -f marker.txt || exit 40; \
test ! -e \"${PWD}.outside\" && test ! -e /mnt/c/Windows/System32/cmd.exe || exit 41; \
command -v cmd.exe >/dev/null 2>&1 && exit 42; \
echo entropy-w4-confined";
    let result = run_test_command(&root, "sh", &["-c", script], None, Mode::Required);
    std::fs::remove_file(sibling).expect("remove the outside marker");
    let surface = probe(None);
    match result {
        Ok((output, unconfined, interrupted)) => {
            assert!(interrupted.is_none(), "the command was not cancelled");
            assert!(unconfined.is_none(), "a Required run must stay confined");
            assert!(
                surface.is_ok(),
                "a confined run happened without an available surface"
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("entropy-w4-confined"),
                "status: {}; stdout: {stdout}; stderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.status.code(), Some(0));
        }
        Err(err) => {
            if require_live_wsl() {
                panic!("required WSL live mode: the confined run was refused: {err}");
            }
            // The refusal path: no WSL surface, and never a native fallback.
            assert!(
                surface.is_err(),
                "the surface was available but the confined run failed: {err}"
            );
            assert!(
                err.contains("worker sandbox required") || err.contains("WSL2"),
                "the refusal must name the WSL surface: {err}"
            );
        }
    }
}

/// The argv sentinel: a secret reaches the worker's environment but never
/// any argv. The script asserts the value is in its environment and absent
/// from its own command line; exit 44 means the secret never arrived, exit
/// 45 means a value leaked into an argv, exit 46 means the transport
/// reference itself leaked into the sandbox, exit 47 means the WSLENV gate
/// leaked past the wrapper's keep filter.
#[test]
fn a_secret_never_appears_in_any_wsl_argv() {
    let root = temp_root("secret-argv");
    // The script text splits the sentinel value across adjacent quoted
    // fragments, so the literal never appears in its own command line; the
    // fragments concatenate at runtime for the comparisons.
    let script = "test \"${W4_SECRET}\" = 'w4-s3cret''-value' || exit 44; \
tr '\\0' ' ' < /proc/self/cmdline | grep -q \"w4-s3cret\"\"-value\" && exit 45; \
test -z \"${ENTROPY_WSL_SECRET_0+x}\" || exit 46; \
test -z \"${WSLENV+x}\" || exit 47; \
echo entropy-w4-secret-ok";
    let result = run_test_command_with(
        &root,
        "sh",
        &["-c", script],
        None,
        Mode::Required,
        &[("W4_SECRET", "w4-s3cret-value")],
        None,
    );
    let surface = probe(None);
    match result {
        Ok((output, unconfined, interrupted)) => {
            assert!(interrupted.is_none(), "the command was not cancelled");
            assert!(unconfined.is_none(), "a Required run must stay confined");
            assert!(surface.is_ok(), "surface unavailable but run succeeded");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("entropy-w4-secret-ok"), "stdout: {stdout}");
            assert_eq!(output.status.code(), Some(0));
        }
        Err(err) => {
            if require_live_wsl() {
                panic!("required WSL live mode: the secret run was refused: {err}");
            }
            assert!(
                surface.is_err(),
                "surface available but secret run failed: {err}"
            );
        }
    }
}

/// The cancellation sentinel: stopping a run must reach the Linux workload,
/// not just the Windows launcher. The script heartbeats into the workspace;
/// after the stop the heartbeat must freeze, proving the distro-side
/// process died with the session.
#[test]
fn stopping_a_run_reaches_the_linux_workload() {
    let root = temp_root("cancel");
    let heartbeat = root.join("hb.txt");
    // Heartbeat into the workspace (visible to the sandbox) every 100ms.
    let script = "while :; do printf x >> hb.txt || exit 1; sleep 0.1; done";
    let stopper = TestCancellation::new();
    let token = stopper.token();
    let marker = heartbeat.clone();
    let stop_after = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if std::fs::metadata(&marker).is_ok_and(|m| m.len() >= 3) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        stopper.stop();
    });
    let result = run_test_command_with(
        &root,
        "sh",
        &["-c", script],
        None,
        Mode::Required,
        &[],
        Some(&token),
    );
    stop_after.join().unwrap();
    let surface = probe(None);
    match result {
        Ok((_, unconfined, interrupted)) => {
            assert!(unconfined.is_none());
            assert!(interrupted.is_some(), "a stopped run must report the stop");
            assert!(surface.is_ok(), "surface unavailable but run succeeded");
            // Appending avoids the truncate/write gap of a replaced counter.
            let stopped = std::fs::read(&heartbeat).expect("the Linux workload started");
            assert!(stopped.len() >= 3, "no sustained heartbeat before stop");
            std::thread::sleep(std::time::Duration::from_secs(1));
            assert_eq!(
                std::fs::read(&heartbeat).unwrap(),
                stopped,
                "the Linux workload kept running after the stop"
            );
        }
        Err(err) => {
            if require_live_wsl() {
                panic!("required WSL live mode: the stopped run was refused: {err}");
            }
            assert!(
                surface.is_err(),
                "surface available but stopped run failed: {err}"
            );
        }
    }
}
