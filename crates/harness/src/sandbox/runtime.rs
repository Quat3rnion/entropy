use super::*;

#[derive(Clone, Serialize)]
pub struct Runtime {
    pub available: bool,
    pub mechanism: &'static str,
    pub version: Option<String>,
    pub reason: Option<String>,
}

pub fn runtime() -> Runtime {
    runtime_for(PlatformCapabilities::detect())
}

pub fn runtime_for(platform: PlatformCapabilities) -> Runtime {
    detect_for(platform, bwrap_path()).1
}

pub(super) fn detect() -> (PathBuf, Runtime) {
    detect_for(PlatformCapabilities::detect(), bwrap_path())
}

pub(super) fn detect_for(platform: PlatformCapabilities, path: PathBuf) -> (PathBuf, Runtime) {
    if let Some(reason) = platform.remote_worker_refusal() {
        return (path, unavailable(None, reason.into()));
    }
    #[cfg(target_os = "linux")]
    if platform.worker_sandbox() == WorkerSandbox::Bubblewrap {
        return probe_bwrap(path);
    }
    // Windows (milestone W3): report the native backend honestly, so
    // fallback_reason only refuses when the container genuinely cannot start.
    #[cfg(windows)]
    {
        probe_windows(path)
    }
    #[cfg(not(windows))]
    {
        (
            path,
            unavailable(None, "worker sandbox requires Linux".into()),
        )
    }
}

/// Probe the native Windows isolation backend once per process: a confined
/// process must start, exit cleanly, and clean up after itself.
#[cfg(windows)]
pub(super) fn probe_windows(path: PathBuf) -> (PathBuf, Runtime) {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Option<Runtime>>> = OnceLock::new();
    let mut cached = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(status) = &*cached {
        return (path, status.clone());
    }
    let result = (|| {
        let mut env = Vec::new();
        if let Some(value) = std::env::var_os("PATH") {
            env.push(("PATH".to_string(), value.to_string_lossy().into_owned()));
        }
        if let Some(value) = std::env::var_os("SystemRoot") {
            env.push((
                "SystemRoot".to_string(),
                value.to_string_lossy().into_owned(),
            ));
        }
        // A batch desktop can start cmd.exe but fail to initialize PowerShell.
        // Probe the worker shell with a disposable profile and redirected stdin.
        let private = std::env::temp_dir().join(format!("entropy-probe-{}", uuid::Uuid::new_v4()));
        let home = private.join("home");
        for (name, dir) in [
            ("USERPROFILE", home.clone()),
            ("HOME", home.clone()),
            ("APPDATA", home.join("AppData")),
            ("LOCALAPPDATA", home.join("AppData/Local")),
            ("TEMP", private.clone()),
            ("TMP", private.clone()),
        ] {
            env.push((name.into(), dir.to_string_lossy().into_owned()));
        }
        let worker = crate::windows_isolation::ConfinedWorker::new(
            crate::windows_exec::powershell_program().to_string(),
            ["-NoProfile", "-NonInteractive", "-Command", "-"]
                .map(String::from)
                .into(),
            Some("[Console]::Out.Write('entropy-ready'); exit 0\r\n".into()),
            private.clone(),
            env,
            vec![crate::windows_isolation::GrantItem::allow(
                private.clone(),
                true,
                crate::windows_isolation::Walk::None,
            )],
            false,
            "probe",
            Some(std::time::Instant::now() + std::time::Duration::from_secs(30)),
            Some(private),
        );
        let result = worker.launch()?.output(None, None)?;
        if !result.output.status.success() || result.output.stdout != b"entropy-ready" {
            return Err(format!(
                "confined PowerShell readiness probe failed ({})",
                result.output.status
            ));
        }
        Ok(())
    })();
    let runtime = match result {
        Ok(()) => Runtime {
            available: true,
            mechanism: "appcontainer",
            version: None,
            reason: None,
        },
        Err(reason) => unavailable(None, reason),
    };
    *cached = Some(runtime.clone());
    (path, runtime)
}

pub(super) fn bwrap_path() -> PathBuf {
    std::env::var_os("ENTROPY_BWRAP")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/bwrap"))
}

pub(super) fn unavailable(version: Option<String>, reason: String) -> Runtime {
    Runtime {
        available: false,
        mechanism: "none",
        version,
        reason: Some(reason),
    }
}

#[cfg(target_os = "linux")]
pub(super) const WRITES: &str = "write-file,remove-dir,remove-file,make-char,make-dir,make-reg,make-sock,make-fifo,make-block,make-sym,refer,truncate,ioctl-dev";
pub(super) const RUSTUP_HOME: &str = "/tmp/rustup";
pub(super) const CARGO_HOME: &str = "/tmp/cargo";

/// The read-only system mounts of a confined worker. The WSL builder in
/// `crate::wsl` applies the same list inside the distro.
pub(crate) const SYSTEM_MOUNTS: &[&str] = &[
    "/usr",
    "/bin",
    "/lib",
    "/lib64",
    "/etc/ld.so.cache",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/passwd",
    "/etc/group",
    // Debian-family packages resolve tools such as cc through this directory.
    "/etc/alternatives",
    "/etc/ssl/certs",
    "/etc/ca-certificates/extracted",
    "/etc/pki/tls/certs",
];

#[cfg(all(test, target_os = "linux"))]
#[test]
pub(super) fn system_mounts_cover_the_debian_cc_symlink_chain() {
    use std::os::unix::fs::symlink;

    let repo = crate::fixture::DisposableRepo::new("sandbox-alternatives");
    repo.write("usr/bin/gcc", "compiler");
    std::fs::create_dir_all(repo.path("etc/alternatives")).unwrap();
    symlink("/etc/alternatives/cc", repo.path("usr/bin/cc")).unwrap();
    symlink("/usr/bin/gcc", repo.path("etc/alternatives/cc")).unwrap();

    let mut path = PathBuf::from("/usr/bin/cc");
    loop {
        assert!(
            SYSTEM_MOUNTS.iter().any(|mount| path.starts_with(mount)),
            "{} is outside the read-only system mounts",
            path.display()
        );
        let file = repo.root.join(path.strip_prefix("/").unwrap());
        if !file.is_symlink() {
            assert!(file.is_file());
            break;
        }
        path = std::fs::read_link(file).unwrap();
    }
}

#[cfg(target_os = "linux")]
pub(super) fn landlock(command: &mut Command, paths: &[&Path]) {
    // Run the Landlock launcher inside the new mount namespace, immediately
    // before the worker exec. Restricting bwrap itself would prevent it from
    // making the new mount tree and its device nodes.
    command
        .args(["/usr/bin/setpriv", "--no-new-privs", "--landlock-access"])
        .arg(format!("fs:{WRITES}"));
    for path in paths {
        command
            .arg("--landlock-rule")
            .arg(format!("path-beneath:{WRITES}:{}", path.display()));
    }
    for device in ["/dev/null", "/dev/zero", "/dev/tty"] {
        command
            .arg("--landlock-rule")
            .arg(format!("path-beneath:write-file,ioctl-dev:{device}"));
    }
    command.arg("--");
}

#[cfg(target_os = "linux")]
pub(super) fn base_command(bwrap: &Path, host_network: bool) -> Command {
    let mut command = Command::new(bwrap);
    command.env_clear().args([
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
    ]);
    if host_network {
        command.arg("--share-net");
    }
    command
}

/// An extension gets no checkout, credentials, home or host network.
/// Callers add only the input and output mounts needed for that operation.
pub(crate) fn plugin_command() -> Result<Command, String> {
    #[cfg(target_os = "linux")]
    {
        let (path, status) = detect();
        if !status.available {
            return Err(status.reason.unwrap_or_else(|| "bwrap unavailable".into()));
        }
        let mut command = base_command(&path, false);
        for dir in ["/usr", "/bin", "/lib", "/lib64", "/etc/ld.so.cache"] {
            command.args(["--ro-bind-try", dir, dir]);
        }
        command.args([
            "--dev",
            "/dev",
            "--size",
            "33554432",
            "--tmpfs",
            "/tmp",
            "--setenv",
            "PATH",
            "/usr/bin:/bin",
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "TMPDIR",
            "/tmp",
        ]);
        Ok(command)
    }
    #[cfg(not(target_os = "linux"))]
    Err("plugin process isolation requires Linux and bwrap".into())
}

#[cfg(target_os = "linux")]
pub(super) fn probe_bwrap(path: PathBuf) -> (PathBuf, Runtime) {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Option<(PathBuf, Runtime)>>> = OnceLock::new();
    let mut cached = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some((cached_path, status)) = &*cached {
        if *cached_path == path {
            return (path, status.clone());
        }
    }
    let result = (|| {
        if !path.is_absolute() {
            return unavailable(None, "ENTROPY_BWRAP must be an absolute path".into());
        }
        let version = match Command::new(&path).arg("--version").env_clear().output() {
            Ok(out) if out.status.success() => {
                Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
            }
            Ok(out) => return unavailable(None, format!("bwrap --version: {}", diagnostic(&out))),
            Err(err) => return unavailable(None, format!("bwrap unavailable: {err}")),
        };
        let probe = || {
            let mut cmd = base_command(&path, false);
            for dir in ["/usr", "/bin", "/lib", "/lib64"] {
                cmd.args(["--ro-bind-try", dir, dir]);
            }
            // Mount a fresh procfs exactly as the worker command does. A
            // non-privileged container with a masked, read-only /proc refuses
            // this ("Mount too revealing"), so the probe must exercise it or
            // warmup reports ready while every worker command fails (issue #4).
            cmd.args([
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--remount-ro",
                "/proc",
                "--tmpfs",
                "/tmp",
                "--",
            ]);
            cmd
        };
        match probe().arg("/usr/bin/true").output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                return unavailable(version, format!("bwrap cannot start: {}", diagnostic(&out)))
            }
            Err(err) => return unavailable(version, format!("bwrap cannot start: {err}")),
        }
        let mut command = probe();
        landlock(&mut command, &[Path::new("/tmp")]);
        let landlock_ok = command
            .arg("/usr/bin/true")
            .output()
            .is_ok_and(|out| out.status.success());
        Runtime {
            available: true,
            mechanism: if landlock_ok {
                "bwrap+landlock"
            } else {
                "bwrap"
            },
            version,
            reason: (!landlock_ok).then(|| "Landlock or setpriv is unavailable".to_string()),
        }
    })();
    *cached = Some((path.clone(), result.clone()));
    (path, result)
}

pub(super) fn diagnostic(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.trim().is_empty() {
        out.status.to_string()
    } else {
        stderr.trim().chars().take(500).collect()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
pub(super) fn platform_eligibility_does_not_make_a_failed_probe_available() {
    use std::os::unix::fs::PermissionsExt;

    let repo = crate::fixture::DisposableRepo::new("platform-probe");
    repo.write(
        "bwrap",
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'bwrap fixture'; exit 0; fi\nexit 23\n",
    );
    let path = repo.path("bwrap");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let platform = PlatformCapabilities::linux_for_test();
    assert_eq!(platform.worker_sandbox(), WorkerSandbox::Bubblewrap);
    let (_, status) = detect_for(platform, path);
    assert!(!status.available);
    assert_eq!(status.mechanism, "none");
    assert_eq!(status.version.as_deref(), Some("bwrap fixture"));
    assert!(status.reason.unwrap().starts_with("bwrap cannot start:"));
}

/// A container with a masked, read-only /proc lets bwrap start but refuses a
/// fresh procfs mount (issue #4). The probe must mount /proc the way the
/// worker does, so a host that cannot do it reports the sandbox unavailable
/// instead of a false "ready".
#[cfg(all(test, target_os = "linux"))]
#[test]
pub(super) fn a_probe_that_cannot_mount_proc_is_not_available() {
    use std::os::unix::fs::PermissionsExt;

    let repo = crate::fixture::DisposableRepo::new("platform-proc");
    // Succeeds for --version and a plain probe, but fails whenever --proc is
    // requested, like a non-privileged container with a revealing /proc.
    repo.write(
        "bwrap",
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'bwrap fixture'; exit 0; fi\nfor a in \"$@\"; do if [ \"$a\" = --proc ]; then echo \"bwrap: Can't mount proc on /proc: Operation not permitted\" >&2; exit 1; fi; done\nexit 0\n",
    );
    let path = repo.path("bwrap");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let platform = PlatformCapabilities::linux_for_test();
    let (_, status) = detect_for(platform, path);
    assert!(
        !status.available,
        "a host that cannot mount proc is not ready"
    );
    assert_eq!(status.mechanism, "none");
    assert!(status.reason.unwrap().contains("mount proc"));
}

/// Do not let a secret mapping replace sandbox control variables or the
/// dynamic loader environment of the trusted Landlock launcher.
pub(crate) fn reserved_env(name: &str) -> bool {
    name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || name.starts_with("ENTROPY_WORKER_VALUE_")
        || matches!(
            name,
            "GLIBC_TUNABLES"
                | "GCONV_PATH"
                | "LOCPATH"
                | "HOSTALIASES"
                | "PATH"
                | "HOME"
                | "TMPDIR"
                | "CARGO_HOME"
                | "CARGO_INSTALL_ROOT"
                | "CARGO_NET_OFFLINE"
                | "CARGO_TARGET_DIR"
                | "RUSTUP_HOME"
                | "RUSTUP_TOOLCHAIN"
                | "BASH_ENV"
                | "ENV"
                | "BASHOPTS"
                | "SHELLOPTS"
                | "BASH_XTRACEFD"
                | "PS4"
        )
}
