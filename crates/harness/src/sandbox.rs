//! Process isolation for worker commands. Workspace layout and attribution
//! are independent: bubblewrap does not decide which deltas are accepted.

#[cfg(target_os = "linux")]
use crate::platform::WorkerSandbox;
use crate::platform::{PlatformCapabilities, ShellFamily, PHONE_REFUSAL};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Required,
    BestEffort,
    Off,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    #[default]
    None,
    Host,
}

/// Workspace file-access policy for a project.
///
/// The modes form a rollout ladder. `trusted_local` is the legacy default:
/// worker isolation follows `sandbox.mode`, and file tools confine paths
/// only through their own workspace path checks. A policy-bearing mode
/// never falls back to unconfined execution: a run on a surface that cannot
/// enforce it is refused.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    /// Existing behaviour. No filesystem policy is set.
    #[default]
    TrustedLocal,
    /// A controller-selected workspace root. File tools and worker
    /// subprocesses touch only that root, with no extra host mounts.
    Folder,
    /// Per-agent and per-project read/write rules plus directory mounts.
    /// Enforcement ships after Folder.
    Managed,
}

impl WorkspaceMode {
    /// The legacy default: no workspace policy is set.
    pub(crate) fn is_trusted_local(&self) -> bool {
        matches!(self, Self::TrustedLocal)
    }

    /// True when a run must enforce a filesystem boundary or be refused.
    pub(crate) fn requires_enforcement(&self) -> bool {
        !self.is_trusted_local()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub mode: Mode,
    pub network: Network,
    pub browser_allowlist: Vec<String>,
    /// Workspace file-access policy. Omitted or `trusted_local` preserves
    /// the behaviour of projects saved before this setting existed.
    #[serde(default, skip_serializing_if = "WorkspaceMode::is_trusted_local")]
    pub workspace: WorkspaceMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectSettings {
    pub offline: bool,
    pub local_only: bool,
    pub plan_mode: bool,
    pub auto_triage: bool,
    /// The background sweep starts every Ready card while capacity allows.
    /// On by default, also for projects saved before this setting existed.
    pub auto_dispatch: bool,
    /// Model turns one card run may use before it stops.
    pub max_turns: u32,
    /// Minutes one card run may take. None means no time limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_minutes: Option<u32>,
    /// Recorded USD one card run may spend. None means no cost limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_review_profile: Option<String>,
    /// Controller-owned fingerprint of the explicitly approved reviewer.
    #[doc(hidden)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_review_binding: Option<String>,
    /// Token budget for repository map context. None uses the model window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_map_budget: Option<usize>,
    pub sandbox: Policy,
    /// Operator-defined local regression command. It runs in the verifier sandbox.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_command: Option<String>,
    #[serde(skip_serializing_if = "WorkstationSettings::is_default")]
    pub workstation: WorkstationSettings,
    #[serde(skip_serializing_if = "crate::messaging::TransferSettings::is_default")]
    pub transfers: crate::messaging::TransferSettings,
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self {
            offline: false,
            local_only: false,
            plan_mode: false,
            auto_triage: true,
            auto_dispatch: true,
            max_turns: Self::DEFAULT_MAX_TURNS,
            max_minutes: None,
            max_cost_usd: None,
            auto_review_profile: None,
            auto_review_binding: None,
            repo_map_budget: None,
            sandbox: Policy::default(),
            verification_command: None,
            workstation: WorkstationSettings::default(),
            transfers: crate::messaging::TransferSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkstationSettings {
    pub quota_bytes: u64,
    pub cache_only: bool,
    pub cache_only_agents: Vec<String>,
    pub reset_overlay_on_card_run: bool,
}

impl Default for WorkstationSettings {
    fn default() -> Self {
        Self {
            quota_bytes: 5_000_000_000,
            cache_only: false,
            cache_only_agents: Vec::new(),
            reset_overlay_on_card_run: false,
        }
    }
}

impl WorkstationSettings {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

impl ProjectSettings {
    pub const DEFAULT_MAX_TURNS: u32 = 200;
    pub const MAX_TURNS_CEILING: u32 = 10_000;
    pub const MAX_MINUTES_CEILING: u32 = 10_080;
    pub const MAX_COST_CEILING_USD: f64 = 1_000_000.0;

    /// Check the run budget ranges and turn "0" into "not used".
    pub fn normalize_run_budget(&mut self) -> Result<(), String> {
        if !(1..=Self::MAX_TURNS_CEILING).contains(&self.max_turns) {
            return Err(format!(
                "max_turns must be between 1 and {}.",
                Self::MAX_TURNS_CEILING
            ));
        }
        if self.max_minutes == Some(0) {
            self.max_minutes = None;
        }
        if self
            .max_minutes
            .is_some_and(|minutes| minutes > Self::MAX_MINUTES_CEILING)
        {
            return Err(format!(
                "max_minutes must be null, 0, or between 1 and {} minutes.",
                Self::MAX_MINUTES_CEILING
            ));
        }
        if self.max_cost_usd == Some(0.0) {
            self.max_cost_usd = None;
        }
        if self.max_cost_usd.is_some_and(|cost| {
            !cost.is_finite() || cost < 0.0 || cost > Self::MAX_COST_CEILING_USD
        }) {
            return Err(format!(
                "max_cost_usd must be null, 0, or a positive amount of at most {} USD.",
                Self::MAX_COST_CEILING_USD
            ));
        }
        Ok(())
    }

    pub(crate) fn verification_command(&self) -> &str {
        self.verification_command
            .as_deref()
            .unwrap_or(crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK)
    }

    pub fn network_forbidden(&self) -> bool {
        self.offline || self.local_only
    }

    pub(crate) fn isolated_network_notice(&self, holds_profile_state: bool) -> &'static str {
        match (self.offline, self.local_only, holds_profile_state) {
            (true, true, _) => "none (offline and local-only); host loopback is not reachable",
            (true, false, _) => "none (offline); host loopback is not reachable",
            (false, true, _) => "none (local-only); host loopback is not reachable",
            (false, false, true) => "none (profile state); host loopback is not reachable",
            (false, false, false) => "none; host loopback is not reachable",
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Sandbox {
    pub settings: ProjectSettings,
    pub state_dir: Option<PathBuf>,
    pub read_only: bool,
    pub environment: Option<crate::environments::Runtime>,
    pub resources: Option<crate::resource_guard::Scope>,
    pub resource_permit: Option<std::sync::Arc<crate::resource_guard::Permit>>,
    pub resource_prepared: bool,
}

pub(crate) struct WorkerOutput {
    pub output: Output,
    pub unconfined: Option<String>,
    pub interrupted: Option<&'static str>,
    pub network_notice: &'static str,
}

impl WorkerOutput {
    pub fn notice(&self) -> String {
        self.unconfined
            .as_ref()
            .map(|reason| format!("unconfined: {reason}\n"))
            .unwrap_or_default()
    }
}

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

fn detect() -> (PathBuf, Runtime) {
    detect_for(PlatformCapabilities::detect(), bwrap_path())
}

fn detect_for(platform: PlatformCapabilities, path: PathBuf) -> (PathBuf, Runtime) {
    if let Some(reason) = platform.remote_worker_refusal() {
        return (path, unavailable(None, reason.into()));
    }
    #[cfg(target_os = "linux")]
    if platform.worker_sandbox() == WorkerSandbox::Bubblewrap {
        return probe_bwrap(path);
    }
    (
        path,
        unavailable(None, "worker sandbox requires Linux".into()),
    )
}

fn bwrap_path() -> PathBuf {
    std::env::var_os("ENTROPY_BWRAP")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/bwrap"))
}

fn unavailable(version: Option<String>, reason: String) -> Runtime {
    Runtime {
        available: false,
        mechanism: "none",
        version,
        reason: Some(reason),
    }
}

#[cfg(target_os = "linux")]
const WRITES: &str = "write-file,remove-dir,remove-file,make-char,make-dir,make-reg,make-sock,make-fifo,make-block,make-sym,refer,truncate,ioctl-dev";
const RUSTUP_HOME: &str = "/tmp/rustup";
const CARGO_HOME: &str = "/tmp/cargo";

#[cfg(target_os = "linux")]
const SYSTEM_MOUNTS: &[&str] = &[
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
fn system_mounts_cover_the_debian_cc_symlink_chain() {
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
fn landlock(command: &mut Command, paths: &[&Path]) {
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
fn base_command(bwrap: &Path, host_network: bool) -> Command {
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
fn probe_bwrap(path: PathBuf) -> (PathBuf, Runtime) {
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

fn diagnostic(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.trim().is_empty() {
        out.status.to_string()
    } else {
        stderr.trim().chars().take(500).collect()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn platform_eligibility_does_not_make_a_failed_probe_available() {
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
fn a_probe_that_cannot_mount_proc_is_not_available() {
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

impl Sandbox {
    pub(crate) fn prepare_command(&self, program: &str, args: &[&str]) -> Result<Self, String> {
        let mut sandbox = self.clone();
        if !sandbox.resource_prepared {
            if let Some(scope) = &sandbox.resources {
                sandbox.resource_permit = scope.command(program, args)?.map(std::sync::Arc::new);
            }
            sandbox.resource_prepared = true;
        }
        Ok(sandbox)
    }

    pub(crate) fn holds_profile_state(&self) -> bool {
        self.state_dir
            .as_ref()
            .is_some_and(|state| state.join("profile-memory").is_dir())
    }

    fn mode(&self) -> Mode {
        if self.holds_profile_state() {
            Mode::Required
        } else {
            self.settings.sandbox.mode
        }
    }

    pub fn assert_root(&self, root: &Path) -> Result<(), String> {
        self.mount_paths(root).map(|_| ())
    }

    pub(crate) fn checked_root(&self, root: &Path) -> Result<PathBuf, String> {
        self.mount_paths(root).map(|(root, _)| root)
    }

    fn mount_paths(&self, root: &Path) -> Result<(PathBuf, Vec<PathBuf>), String> {
        let root = root
            .canonicalize()
            .map_err(|err| format!("resolve workspace: {err}"))?;
        let protected = self
            .state_dir
            .clone()
            .into_iter()
            .chain(std::env::var_os("ENTROPY_STATE_DIR").map(PathBuf::from))
            .map(|path| path.canonicalize().unwrap_or(path))
            .collect::<Vec<_>>();
        check_mount(&protected, &root)?;
        Ok((root, protected))
    }

    fn fallback_reason(&self, reason: String) -> Result<String, String> {
        if let Some(reason) = PlatformCapabilities::detect().remote_worker_refusal() {
            return Err(reason.into());
        }
        if self
            .state_dir
            .as_deref()
            .is_some_and(crate::hosts::has_local_keys)
            || std::env::var_os("ENTROPY_STATE_DIR")
                .is_some_and(|dir| crate::hosts::has_local_keys(Path::new(&dir)))
        {
            return Err("Worker isolation is required while the controller holds SSH keys.".into());
        }
        if self.mode() == Mode::Required
            || self.settings.network_forbidden()
            || (self.mode() != Mode::Off
                && std::env::var("ENTROPY_LOCAL_APP").as_deref() == Ok("1"))
        {
            return Err(format!("worker sandbox required: {reason}"));
        }
        Ok(reason)
    }

    /// A run carrying a workspace policy is admitted only when the surface
    /// can enforce it. It never falls back to unconfined execution.
    fn workspace_admission(&self) -> Result<(), String> {
        match self.settings.sandbox.workspace {
            WorkspaceMode::TrustedLocal => Ok(()),
            WorkspaceMode::Folder if self.mode() != Mode::Off => Ok(()),
            WorkspaceMode::Folder => Err(
                "folder workspace policy requires worker sandbox enforcement; sandbox.mode is off"
                    .into(),
            ),
            WorkspaceMode::Managed => Err(
                "managed workspace policy is not enforced on this controller yet; refusing an unconfined run".into(),
            ),
        }
    }

    /// The refusal for a worker command that would otherwise run unconfined
    /// under a workspace policy. `None` preserves the legacy fallback.
    fn workspace_unconfined_refusal(&self, reason: &str) -> Option<String> {
        match self.settings.sandbox.workspace {
            WorkspaceMode::TrustedLocal => None,
            WorkspaceMode::Folder => Some(format!(
                "folder workspace policy cannot run unconfined: {reason}"
            )),
            WorkspaceMode::Managed => Some(format!(
                "managed workspace policy cannot run unconfined: {reason}"
            )),
        }
    }

    fn unconfined_command<S: AsRef<OsStr>>(
        root: &Path,
        program: &str,
        args: &[S],
        target: &str,
    ) -> Command {
        let mut cmd = Command::new(program);
        cmd.args(args).current_dir(root).env_clear();
        for key in [
            "PATH",
            "HOME",
            "LANG",
            "TERM",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.env("CARGO_TARGET_DIR", root.join(target));
        cmd
    }

    pub fn spawn(
        &self,
        root: &Path,
        program: &str,
        args: &[String],
        secrets: &[(&str, &str)],
    ) -> Result<(Child, Option<String>), String> {
        if PlatformCapabilities::detect().shell_family() == ShellFamily::Unavailable {
            return Err(PHONE_REFUSAL.into());
        }
        if self.environment.is_some() {
            return Err("Streaming subprocesses are not available in Docker environments.".into());
        }
        self.workspace_admission()?;
        let (root, protected) = self.mount_paths(root)?;
        let reason = if self.mode() == Mode::Off {
            "project sandbox.mode is off".into()
        } else {
            let (bwrap, status) = detect();
            #[cfg(target_os = "linux")]
            if status.available {
                let invocation = self.command(
                    &bwrap,
                    &status,
                    &root,
                    program,
                    args,
                    secrets,
                    self.read_only.then_some(&[]),
                    "target",
                    &[],
                    None,
                    &|path| check_mount(&protected, path),
                )?;
                return invocation.spawn().map(|child| (child, None));
            }
            status.reason.unwrap_or_else(|| "bwrap unavailable".into())
        };
        if let Some(refusal) = self.workspace_unconfined_refusal(&reason) {
            return Err(refusal);
        }
        let reason = self.fallback_reason(reason)?;
        let child = Self::unconfined_command(&root, program, args, "target")
            .envs(secrets.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("unconfined: {reason}; run {program}: {err}"))?;
        Ok((child, Some(reason)))
    }

    pub fn output<I, S>(&self, root: &Path, program: &str, args: I) -> Result<WorkerOutput, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args = args
            .into_iter()
            .map(|arg| arg.as_ref().to_owned())
            .collect::<Vec<_>>();
        self.run(
            root,
            program,
            &args,
            &[],
            self.read_only.then_some(&[]),
            "target",
        )
    }

    pub fn run<S: AsRef<OsStr>>(
        &self,
        root: &Path,
        program: &str,
        args: &[S],
        secrets: &[(&str, &str)],
        writable_files: Option<&[PathBuf]>,
        target: &str,
    ) -> Result<WorkerOutput, String> {
        self.run_interruptible(root, program, args, secrets, writable_files, target, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_interruptible<S: AsRef<OsStr>>(
        &self,
        root: &Path,
        program: &str,
        args: &[S],
        secrets: &[(&str, &str)],
        writable_files: Option<&[PathBuf]>,
        target: &str,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<WorkerOutput, String> {
        let platform = PlatformCapabilities::detect();
        if platform.shell_family() == ShellFamily::Unavailable {
            return Err(PHONE_REFUSAL.into());
        }
        if let Some(reason) = platform.remote_worker_refusal() {
            return Err(reason.into());
        }
        self.workspace_admission()?;
        let (root, protected) = self.mount_paths(root)?;
        let cancellation =
            cancellation.or_else(|| self.resources.as_ref().and_then(|scope| scope.token()));
        let acquired = if !self.resource_prepared {
            self.resources
                .as_ref()
                .map(|scope| scope.command(program, args))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let permit = self.resource_permit.as_deref().or(acquired.as_ref());
        if let Some(environment) = &self.environment {
            if !platform.docker_workers() {
                return Err("Docker workers are unavailable on this platform.".into());
            }
            let mut settings = self.settings.clone();
            if self.holds_profile_state() {
                settings.sandbox.network = Network::None;
            }
            return environment.run(
                &root,
                program,
                args,
                secrets,
                writable_files,
                target,
                &settings,
                cancellation,
                permit,
            );
        }
        let check_mount = |path: &Path| check_mount(&protected, path);

        let mode = self.mode();
        let reason = if mode == Mode::Off {
            "project sandbox.mode is off".to_string()
        } else {
            let (bwrap, status) = detect();
            #[cfg(target_os = "linux")]
            if status.available {
                let invocation = self.command(
                    &bwrap,
                    &status,
                    &root,
                    program,
                    args,
                    secrets,
                    writable_files,
                    target,
                    &[],
                    None,
                    &check_mount,
                )?;
                match invocation.output(cancellation, permit) {
                    Ok(output) => return Ok(output),
                    Err(error) => error,
                }
            } else {
                status.reason.unwrap_or_else(|| "bwrap unavailable".into())
            }
            #[cfg(not(target_os = "linux"))]
            status.reason.unwrap_or_else(|| "bwrap unavailable".into())
        };
        if let Some(refusal) = self.workspace_unconfined_refusal(&reason) {
            return Err(refusal);
        }
        let reason = self.fallback_reason(reason)?;
        // An explicit opt-out cannot promise filesystem or network isolation.
        // Do not pass ambient controller credentials even in this mode.
        let mut command =
            if permit.is_some() && cfg!(any(target_os = "linux", target_os = "android")) {
                // The supervisor records this process group before letting the
                // shell exec the command. If it dies earlier, PDEATHSIG kills
                // the stopped shell, which has not spawned any descendants.
                let mut launch = vec![
                    OsStr::new("-c"),
                    OsStr::new("kill -STOP \"$$\"; exec \"$@\""),
                    OsStr::new("entropy-resource"),
                    OsStr::new(program),
                ];
                if Path::new(program)
                    .file_name()
                    .is_some_and(|name| name == "timeout")
                {
                    launch.push(OsStr::new("--foreground"));
                }
                launch.extend(args.iter().map(AsRef::as_ref));
                Self::unconfined_command(&root, "/bin/sh", &launch, target)
            } else {
                Self::unconfined_command(&root, program, args, target)
            };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if permit.is_some() {
            use std::os::unix::process::CommandExt;
            let parent = std::process::id() as libc::pid_t;
            // This stops the group leader if the controller dies. Commands
            // run in a PID namespace on the normal confined path.
            unsafe {
                command.pre_exec(move || {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::getppid() != parent {
                        return Err(std::io::Error::other("controller exited"));
                    }
                    Ok(())
                });
            }
        }
        let (output, interrupted) = command_output(
            command.envs(secrets.iter().copied()),
            cancellation,
            permit,
            true,
        )
        .map_err(|err| format!("unconfined: {reason}; run {program}: {err}"))?;
        Ok(WorkerOutput {
            output,
            unconfined: Some(reason),
            interrupted,
            network_notice: "unconfined; network isolation is not enforced",
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn confined(&self) -> bool {
        self.environment.is_none() && self.mode() != Mode::Off && detect().1.available
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn overlay_available(&self, storage: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        use std::sync::{Mutex, OnceLock};

        if !self.confined() || std::env::var_os("ENTROPY_DISABLE_WORKSTATION_OVERLAY").is_some() {
            return false;
        }
        let (bwrap, _) = detect();
        let Ok(metadata) = storage.metadata() else {
            return false;
        };
        type ProbeCache = std::collections::HashMap<(PathBuf, u64), bool>;
        static CACHE: OnceLock<Mutex<ProbeCache>> = OnceLock::new();
        let mut cache = CACHE
            .get_or_init(|| Mutex::new(ProbeCache::new()))
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *cache
            .entry((bwrap.clone(), metadata.dev()))
            .or_insert_with(|| {
                let dir = storage.join(format!("probe-{}", uuid::Uuid::new_v4()));
                let upper = dir.join("upper");
                let work = dir.join("work");
                let valid = crate::workstation::private_dir(&upper.join("bin")).is_ok()
                    && crate::workstation::private_dir(&work).is_ok()
                    && base_command(&bwrap, false)
                        .args([
                            "--ro-bind",
                            "/usr",
                            "/usr",
                            "--ro-bind-try",
                            "/lib64",
                            "/lib64",
                        ])
                        .args(["--overlay-src", "/usr/local", "--overlay"])
                        .arg(&upper)
                        .arg(&work)
                        .args([
                            "/usr/local",
                            "--",
                            "/usr/bin/touch",
                            "/usr/local/bin/.entropy-overlay-probe",
                        ])
                        .output()
                        .is_ok_and(|output| output.status.success());
                crate::workstation::remove_run_dir(&dir);
                valid
            })
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_terminal(
        &self,
        root: &Path,
        args: &[String],
        secrets: &[(&str, &str)],
        writable_files: Option<&[PathBuf]>,
        files: &[&std::fs::File],
        workstation: Option<&crate::workstation::Run>,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<WorkerOutput, String> {
        use std::os::fd::AsRawFd;

        self.workspace_admission()?;
        let (root, protected) = self.mount_paths(root)?;
        let (bwrap, status) = detect();
        let fds: Vec<_> = files.iter().map(|file| file.as_raw_fd()).collect();
        if self.mode() == Mode::Off || !status.available {
            return Err("terminal state requires a confined worker".into());
        }
        if self.settings.sandbox.workspace.requires_enforcement() && workstation.is_some() {
            // Folder forbids extra host mounts; the workstation home and
            // overlay are such a mount. Callers skip the workstation under a
            // policy, so a workstation here is a programming error to refuse.
            return Err("folder workspace policy does not mount the workstation home".into());
        }
        self.command(
            &bwrap,
            &status,
            &root,
            "/usr/bin/timeout",
            args,
            secrets,
            writable_files,
            "target",
            &fds,
            workstation,
            &|path| check_mount(&protected, path),
        )?
        .output(cancellation, self.resource_permit.as_deref())
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn command<S: AsRef<OsStr>>(
        &self,
        bwrap: &Path,
        status: &Runtime,
        root: &Path,
        program: &str,
        args: &[S],
        secrets: &[(&str, &str)],
        writable_files: Option<&[PathBuf]>,
        target: &str,
        inherited_fds: &[std::os::fd::RawFd],
        workstation: Option<&crate::workstation::Run>,
        check_mount: &impl Fn(&Path) -> Result<(), String>,
    ) -> Result<Invocation, String> {
        use std::io::{Seek, Write};
        use std::os::fd::{AsRawFd, FromRawFd};

        let holds_profile_state = self.holds_profile_state();
        let network = !holds_profile_state
            && !self.settings.network_forbidden()
            && self.settings.sandbox.network == Network::Host;
        let mut command = base_command(bwrap, network);
        if workstation.is_some_and(crate::workstation::Run::overlay) {
            // Wait on the namespace's init directly. Otherwise bwrap's reaper
            // can outlive output() briefly and still hold the reusable upper.
            command.arg("--as-pid-1");
        }
        command.args([
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/tmp/home",
            "--dir",
            CARGO_HOME,
            "--dir",
            RUSTUP_HOME,
        ]);
        let mut bind_ro = |source: &Path, dest: &Path| -> Result<(), String> {
            match source.canonicalize() {
                Ok(source) => {
                    check_mount(&source)?;
                    command.arg("--ro-bind").arg(source).arg(dest);
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(format!("inspect mount {}: {err}", source.display())),
            }
            Ok(())
        };
        for path in SYSTEM_MOUNTS {
            bind_ro(Path::new(path), Path::new(path))?;
        }
        if network {
            bind_ro(Path::new("/etc/resolv.conf"), Path::new("/etc/resolv.conf"))?;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let cargo = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".cargo")));
        let rustup = std::env::var_os("RUSTUP_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".rustup")));
        if let Some(cargo) = &cargo {
            // Do not mount Cargo config or credentials.
            for sub in ["bin", "registry", "git"] {
                bind_ro(&cargo.join(sub), &Path::new(CARGO_HOME).join(sub))?;
            }
        }
        if let Some(rustup) = &rustup {
            for sub in ["toolchains", "settings.toml"] {
                bind_ro(&rustup.join(sub), &Path::new(RUSTUP_HOME).join(sub))?;
            }
        }
        let mut path = vec![Path::new(CARGO_HOME).join("bin")];
        if let Some(host_path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&host_path) {
                if dir.starts_with("/usr") || dir == Path::new("/bin") {
                    path.push(dir);
                } else if dir.file_name() == Some(OsStr::new("bin"))
                    && (dir.join("node").is_file() || dir.join("npm").is_file())
                {
                    // A version-manager Node install has bin/ and lib/node_modules
                    // under one prefix. Do not expose arbitrary PATH directories.
                    if let Some(prefix) = dir.parent().filter(|p| {
                        p.is_absolute() && p.file_name().is_some() && home.as_deref() != Some(*p)
                    }) {
                        bind_ro(&prefix.join("bin"), &dir)?;
                        let modules = prefix.join("lib/node_modules");
                        bind_ro(&modules, &modules)?;
                        path.push(dir);
                    }
                }
            }
        }
        path.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
        if let Some(workstation) = workstation {
            path.insert(0, workstation.home_mount().join(".local/bin"));
            if workstation.overlay() {
                path.insert(1, PathBuf::from("/usr/local/bin"));
                let local = Path::new("/usr/local");
                // Keep the original allowlist and read-only system binaries.
                // Do not expose the host's /opt, home, or controller state.
                check_mount(local)?;
                command
                    .arg("--overlay-src")
                    .arg(local)
                    .arg("--overlay")
                    .arg(workstation.upper().join("local"))
                    .arg(workstation.work())
                    .arg(local)
                    .arg("--bind")
                    .arg(workstation.upper().join("opt"))
                    .arg("/opt");
            }
            command
                .arg("--bind")
                .arg(workstation.home())
                .arg(workstation.home_mount());
            // The inbox may contain hard links to the controller's store.
            // Mode bits alone do not stop the mapped owner from using chmod.
            command
                .arg("--ro-bind")
                .arg(workstation.home().join("inbox"))
                .arg(workstation.home_mount().join("inbox"));
        }
        let cargo_bin = cargo.as_ref().map(|cargo| cargo.join("bin"));
        let program_path = Path::new(program);
        let program = cargo_bin
            .as_ref()
            .and_then(|bin| program_path.strip_prefix(bin).ok())
            .map(|suffix| Path::new(CARGO_HOME).join("bin").join(suffix))
            .unwrap_or_else(|| program_path.to_owned());
        command
            .arg(if writable_files.is_none() {
                "--bind"
            } else {
                "--ro-bind"
            })
            .arg(root)
            .arg(root);
        // Git metadata is controller-owned; worker commands may not plant a
        // future hook or change repository configuration.
        let git = root.join(".git");
        if git
            .symlink_metadata()
            .is_ok_and(|meta| !meta.file_type().is_symlink())
        {
            command.arg("--ro-bind").arg(&git).arg(&git);
            if let Some((common, metadata)) = linked_git_metadata(root, &git) {
                check_mount(&common)?;
                if !metadata.starts_with(&common) {
                    return Err("worktree Git metadata is outside the common Git directory".into());
                }
                command.arg("--ro-bind").arg(&common).arg(&common);
            }
        }
        for file in writable_files.into_iter().flatten() {
            command.arg("--bind").arg(file).arg(file);
        }
        command
            .args([
                "--remount-ro",
                "/",
                "--setenv",
                "HOME",
                workstation
                    .and_then(|ws| ws.home_mount().to_str())
                    .unwrap_or("/tmp/home"),
                "--setenv",
                "TMPDIR",
                "/tmp",
                "--setenv",
                "CARGO_HOME",
                CARGO_HOME,
                "--setenv",
                "RUSTUP_HOME",
                RUSTUP_HOME,
                "--setenv",
                "GIT_OPTIONAL_LOCKS",
                "0",
                "--setenv",
                "GIT_CONFIG_NOSYSTEM",
                "1",
            ])
            .arg("--setenv")
            .arg("PATH")
            .arg(std::env::join_paths(path).map_err(|err| err.to_string())?)
            .arg("--setenv")
            .arg("CARGO_TARGET_DIR")
            .arg(root.join(target));
        if let Some(workstation) = workstation {
            command
                .arg("--setenv")
                .arg("CARGO_HOME")
                .arg(workstation.home_mount().join(".cargo"));
        }
        // The home variables above point at the sandbox's copies of the
        // controller's configured toolchain paths, never at its real home.
        for name in ["LANG", "TERM", "RUSTUP_TOOLCHAIN"] {
            if let Some(value) = std::env::var_os(name) {
                command.arg("--setenv").arg(name).arg(value);
            }
        }
        command.arg("--chdir").arg(root);
        let mut secret_fd = None;
        if !secrets.is_empty() {
            // A private, anonymous file supplies bwrap arguments without
            // putting the secret values in any process's argv.
            let fd =
                unsafe { libc::memfd_create(c"entropy-worker-env".as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
            for (index, (name, value)) in secrets.iter().enumerate() {
                if reserved_env(name) || name.contains('\0') || value.contains('\0') {
                    return Err("invalid or reserved sandbox environment name/value".into());
                }
                write!(file, "--setenv\0ENTROPY_WORKER_VALUE_{index}\0{value}\0")
                    .map_err(|err| err.to_string())?;
            }
            file.rewind().map_err(|err| err.to_string())?;
            command.arg("--args").arg(file.as_raw_fd().to_string());
            secret_fd = Some(file);
        }
        let (status_read, status_write) = std::os::unix::net::UnixStream::pair()
            .map_err(|err| format!("create sandbox status channel: {err}"))?;
        command
            .arg("--json-status-fd")
            .arg(status_write.as_raw_fd().to_string());
        command.arg("--");
        if status.mechanism == "bwrap+landlock" {
            // For the legacy file-only layout, the read-only worktree mount
            // and writable file mounts enforce the narrower write boundary.
            let mut writable = vec![root, Path::new("/tmp")];
            if let Some(workstation) = workstation {
                writable.push(workstation.home_mount());
                if workstation.overlay() {
                    writable.extend([Path::new("/usr/local"), Path::new("/opt")]);
                }
            }
            landlock(&mut command, &writable);
        }
        if !secrets.is_empty() {
            // Export named secrets only after the trusted launcher has run;
            // no caller-selected variable affects dynamic linking or startup
            // of that launcher or of this non-interactive shell.
            command.args([
                "/bin/bash", "--noprofile", "--norc", "-c",
                "while [ \"$1\" != -- ]; do export \"$1=${!2}\"; unset \"$2\"; shift 2; done; shift; exec \"$@\"",
                "entropy-worker-secrets",
            ]);
            for (index, (name, _)) in secrets.iter().enumerate() {
                command
                    .arg(name)
                    .arg(format!("ENTROPY_WORKER_VALUE_{index}"));
            }
            command.arg("--");
        }
        command.arg(program).args(args);
        Ok(Invocation {
            command,
            status_read,
            status_write,
            secret_fd,
            inherited_fds: inherited_fds.to_vec(),
            network_notice: if network {
                "host"
            } else {
                self.settings.isolated_network_notice(holds_profile_state)
            },
        })
    }
}

fn check_mount(protected: &[PathBuf], path: &Path) -> Result<(), String> {
    if protected
        .iter()
        .any(|state| state.starts_with(path) || path.starts_with(state))
    {
        Err(format!(
            "sandbox mount overlaps controller state: {}",
            path.display()
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn linked_git_metadata(root: &Path, git: &Path) -> Option<(PathBuf, PathBuf)> {
    if !git.is_file() || git.metadata().ok()?.len() > 4096 {
        return None;
    }
    let entry = std::fs::read_to_string(git).ok()?;
    let metadata = root
        .join(entry.trim().strip_prefix("gitdir: ")?)
        .canonicalize()
        .ok()?;
    let common_file = metadata.join("commondir");
    if common_file.metadata().ok()?.len() > 4096 {
        return None;
    }
    let relative = std::fs::read_to_string(common_file).ok()?;
    let common = metadata.join(relative.trim()).canonicalize().ok()?;
    // Only mount the standard Git worktrees layout, not arbitrary gitdir
    // references from a model-controlled or enrolled .git file.
    if common.file_name() != Some(OsStr::new(".git"))
        || metadata.parent()? != common.join("worktrees")
        || !common.join("objects").is_dir()
    {
        return None;
    }
    Some((common, metadata))
}

#[cfg(target_os = "linux")]
struct Invocation {
    command: Command,
    status_read: std::os::unix::net::UnixStream,
    status_write: std::os::unix::net::UnixStream,
    secret_fd: Option<std::fs::File>,
    inherited_fds: Vec<std::os::fd::RawFd>,
    network_notice: &'static str,
}

#[cfg(target_os = "linux")]
fn inherit_fds(fds: &[std::os::fd::RawFd]) -> std::io::Result<()> {
    for &fd in fds {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
impl Invocation {
    fn prepare(&mut self) {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let mut fds = std::mem::take(&mut self.inherited_fds);
        fds.push(self.status_write.as_raw_fd());
        fds.extend(self.secret_fd.as_ref().map(AsRawFd::as_raw_fd));
        // Only bwrap inherits these process setup descriptors. It consumes
        // --args and closes its status descriptor before the command exec.
        unsafe {
            self.command.pre_exec(move || inherit_fds(&fds));
        }
    }

    fn spawn(mut self) -> Result<Child, String> {
        use std::io::{BufRead, BufReader};
        self.prepare();
        let mut child = self
            .command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("cannot start bwrap: {err}"))?;
        drop(self.status_write);
        let mut status = String::new();
        let _ = self
            .status_read
            .set_read_timeout(Some(std::time::Duration::from_secs(5)));
        if BufReader::new(self.status_read)
            .read_line(&mut status)
            .is_ok()
            && status.contains("\"child-pid\"")
        {
            return Ok(child);
        }
        let _ = child.kill();
        let _ = child.wait();
        Err("bwrap could not start the language server".into())
    }

    fn output(
        mut self,
        cancellation: Option<&crate::subagents::Cancellation>,
        permit: Option<&crate::resource_guard::Permit>,
    ) -> Result<WorkerOutput, String> {
        use std::io::Read;
        self.prepare();
        let (output, interrupted) = command_output(&mut self.command, cancellation, permit, false)
            .map_err(|err| format!("cannot start bwrap: {err}"))?;
        let out = WorkerOutput {
            output,
            unconfined: None,
            interrupted,
            network_notice: self.network_notice,
        };
        if interrupted.is_some() || (permit.is_some() && out.output.status.code() == Some(124)) {
            return Ok(out);
        }
        let _ = self.status_write.shutdown(std::net::Shutdown::Write);
        let mut data = String::new();
        // Never retry user code based on its exit code or stderr. bwrap
        // reports a child PID on the private channel once setup succeeds.
        if self.status_read.read_to_string(&mut data).is_err()
            || data.lines().any(|line| line.contains("\"exit-code\""))
            || out.output.status.success()
        {
            return Ok(out);
        }
        Err(format!("bwrap cannot start: {}", diagnostic(&out.output)))
    }
}

fn command_output(
    cmd: &mut Command,
    cancellation: Option<&crate::subagents::Cancellation>,
    permit: Option<&crate::resource_guard::Permit>,
    unconfined: bool,
) -> std::io::Result<(Output, Option<&'static str>)> {
    use crate::resource_guard::{HOLD_TIMEOUT, STOP_GRACE_SECONDS};
    if cancellation.is_none() && permit.is_none() {
        return cmd.output().map(|output| (output, None));
    }
    #[cfg(unix)]
    if let Some(reason) = cancellation
        .and_then(crate::subagents::Cancellation::reason)
        .or_else(|| permit.and_then(|permit| permit.before_spawn().err()))
    {
        use std::os::unix::process::ExitStatusExt;
        return Ok((
            Output {
                status: std::process::ExitStatus::from_raw(
                    (if reason == HOLD_TIMEOUT { 124 } else { 125 }) << 8,
                ),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
            (reason != HOLD_TIMEOUT).then_some(reason),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        if permit.is_none() || !unconfined || !cfg!(any(target_os = "linux", target_os = "android"))
        {
            cmd.process_group(0);
        }
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let group = if let Some(permit) = permit {
        let prepare = || {
            let group = crate::resource_guard::process::Group::observe(child.id())?;
            if unconfined {
                wait_stopped(&child)?;
                permit.record_group(&group).map_err(std::io::Error::other)?;
                if unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGCONT) } < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok::<_, std::io::Error>(group)
        };
        match prepare() {
            Ok(group) => Some(group),
            Err(err) => {
                signal_command(&child, true);
                let _ = child.wait();
                return Err(err);
            }
        }
    } else {
        None
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = unconfined;
    let mut reason = None;
    let mut timed_out = false;
    let (mut stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    use std::io::Read;
    std::thread::scope(|scope| {
        let output = scope.spawn(move || {
            let mut buf = Vec::new();
            stdout.read_to_end(&mut buf).map(|_| buf)
        });
        let errors = scope.spawn(move || {
            let mut buf = Vec::new();
            stderr.read_to_end(&mut buf).map(|_| buf)
        });
        let mut terminating = None;
        let mut resource_checked = std::time::Instant::now();
        let status = loop {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if group.is_some() && terminating.is_none() && exited_unreaped(&child)? {
                // Kill background descendants in this group before releasing
                // the slot, even if they closed their inherited output pipes.
                // The unreaped leader still owns the group ID.
                group.as_ref().unwrap().stop()?;
                break child.wait()?;
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let (Some(group), Some(_)) = (&group, terminating) {
                if group.is_empty()? {
                    break child.wait()?;
                }
            }
            // A descendant can still hold the pipes after the shell exits.
            // Keep the child unreaped until both pipes close, so a steer can
            // still kill its process group while there is work left.
            if (permit.is_none() || !cfg!(any(target_os = "linux", target_os = "android")))
                && output.is_finished()
                && errors.is_finished()
            {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
            }
            let now = std::time::Instant::now();
            let canceled = cancellation.and_then(crate::subagents::Cancellation::reason);
            if terminating.is_none() {
                let resource_stop = if permit.is_some() && now >= resource_checked {
                    resource_checked = now + std::time::Duration::from_millis(100);
                    permit.and_then(|permit| permit.stop_reason())
                } else {
                    None
                };
                if let Some(message) = canceled.or(resource_stop) {
                    timed_out = message == HOLD_TIMEOUT;
                    reason = (!timed_out).then_some(message);
                    if permit.is_some() && canceled.is_none() {
                        signal_command(&child, false);
                        terminating =
                            Some(now + std::time::Duration::from_secs(STOP_GRACE_SECONDS));
                    } else {
                        terminating = Some(now);
                    }
                }
            }
            if terminating.is_some_and(|until| now >= until) {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                if let Some(group) = &group {
                    group.stop()?;
                } else {
                    signal_command(&child, true);
                }
                let _ = child.kill();
                break child.wait()?;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        Ok((
            Output {
                status: if timed_out {
                    hold_timeout_status(status)
                } else {
                    status
                },
                stdout: output.join().unwrap()?,
                stderr: errors.join().unwrap()?,
            },
            reason,
        ))
    })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn wait_stopped(child: &Child) -> std::io::Result<()> {
    let mut status = 0;
    loop {
        let result =
            unsafe { libc::waitpid(child.id() as libc::pid_t, &mut status, libc::WUNTRACED) };
        if result >= 0 && libc::WIFSTOPPED(status) {
            return Ok(());
        }
        if result < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(std::io::Error::other(
            "guarded command did not stop before launch",
        ));
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn exited_unreaped(child: &Child) -> std::io::Result<bool> {
    // waitid(WNOWAIT) observes exit without reaping or recycling the PID.
    let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id(),
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result == 0 {
        Ok(unsafe { info.si_pid() } != 0)
    } else {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(err)
        }
    }
}

pub(crate) fn hold_timeout_status(status: std::process::ExitStatus) -> std::process::ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let _ = status;
        std::process::ExitStatus::from_raw(124 << 8)
    }
    #[cfg(not(unix))]
    {
        status
    }
}

fn signal_command(child: &Child, force: bool) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
        // The unreaped child still owns this process-group ID.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), signal);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = (child, force);
}

#[cfg(test)]
mod tests {
    use super::{Mode, Policy, Sandbox, WorkspaceMode};

    fn sandbox_with(workspace: WorkspaceMode, mode: Mode) -> Sandbox {
        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.workspace = workspace;
        sandbox.settings.sandbox.mode = mode;
        sandbox
    }

    #[test]
    fn settings_saved_before_the_workspace_setting_load_as_trusted_local() {
        // A project row saved before the workspace policy existed has no
        // workspace key. It must keep the legacy behaviour, not fail.
        let legacy: Policy = serde_json::from_str(
            r#"{"mode":"required","network":"host","browser_allowlist":["localhost:8888"]}"#,
        )
        .unwrap();
        assert_eq!(legacy.workspace, WorkspaceMode::TrustedLocal);
        let empty: Policy = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.workspace, WorkspaceMode::TrustedLocal);
        assert!(Policy::default().workspace.is_trusted_local());
    }

    #[test]
    fn workspace_modes_parse_and_reject_unknown_values() {
        assert_eq!(
            serde_json::from_str::<WorkspaceMode>(r#""trusted_local""#).unwrap(),
            WorkspaceMode::TrustedLocal
        );
        assert_eq!(
            serde_json::from_str::<WorkspaceMode>(r#""folder""#).unwrap(),
            WorkspaceMode::Folder
        );
        assert_eq!(
            serde_json::from_str::<WorkspaceMode>(r#""managed""#).unwrap(),
            WorkspaceMode::Managed
        );
        assert!(serde_json::from_str::<WorkspaceMode>(r#""unconfined""#).is_err());
        assert!(WorkspaceMode::Folder.requires_enforcement());
        assert!(WorkspaceMode::Managed.requires_enforcement());
        assert!(!WorkspaceMode::TrustedLocal.requires_enforcement());
    }

    #[test]
    fn trusted_local_is_not_serialized_into_stored_settings() {
        let legacy = Policy::default();
        let text = serde_json::to_string(&legacy).unwrap();
        assert!(!text.contains("workspace"), "{text}");
        let folder = Policy {
            workspace: WorkspaceMode::Folder,
            ..Default::default()
        };
        let text = serde_json::to_string(&folder).unwrap();
        assert!(text.contains(r#""workspace":"folder""#), "{text}");
    }

    #[test]
    fn a_policy_run_is_refused_when_the_surface_cannot_enforce_it() {
        // Trusted local never gates on the workspace policy.
        assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off)
            .workspace_admission()
            .is_ok());
        assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::BestEffort)
            .workspace_admission()
            .is_ok());
        // Folder needs a confined worker: sandbox.mode off cannot enforce it.
        let error = sandbox_with(WorkspaceMode::Folder, Mode::Off)
            .workspace_admission()
            .unwrap_err();
        assert!(error.contains("folder workspace policy"), "{error}");
        assert!(sandbox_with(WorkspaceMode::Folder, Mode::Required)
            .workspace_admission()
            .is_ok());
        assert!(sandbox_with(WorkspaceMode::Folder, Mode::BestEffort)
            .workspace_admission()
            .is_ok());
        // Managed is not enforced yet; every managed run is refused.
        for mode in [Mode::Required, Mode::BestEffort, Mode::Off] {
            let error = sandbox_with(WorkspaceMode::Managed, mode)
                .workspace_admission()
                .unwrap_err();
            assert!(error.contains("managed workspace policy"), "{error}");
        }
    }

    #[test]
    fn only_policy_runs_refuse_the_unconfined_fallback() {
        assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off)
            .workspace_unconfined_refusal("bwrap unavailable")
            .is_none());
        let error = sandbox_with(WorkspaceMode::Folder, Mode::BestEffort)
            .workspace_unconfined_refusal("bwrap unavailable")
            .unwrap();
        assert!(error.contains("folder workspace policy"), "{error}");
        assert!(error.contains("bwrap unavailable"), "{error}");
        let error = sandbox_with(WorkspaceMode::Managed, Mode::BestEffort)
            .workspace_unconfined_refusal("bwrap unavailable")
            .unwrap();
        assert!(error.contains("managed workspace policy"), "{error}");
    }
}
