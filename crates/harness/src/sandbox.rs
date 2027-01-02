//! Process isolation for worker commands. Workspace layout and attribution
//! are independent: bubblewrap does not decide which deltas are accepted.

#[cfg(target_os = "linux")]
use crate::platform::WorkerSandbox;
use crate::platform::{PlatformCapabilities, ShellFamily, PHONE_REFUSAL};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

mod policy;
mod process;
mod runtime;
#[cfg(test)]
mod tests;

#[cfg(windows)]
use self::policy::WSL_NOTICE;
pub(crate) use self::policy::{
    narrow_workspace, workspace_access, workspace_grants, EffectiveSandbox, NarrowOp,
    NarrowedPaths, Restriction, WorkerPolicy, WorkspaceAccess, WorkspaceMount, HOST_NOTICE,
};
pub use self::policy::{
    AgentWorkspaceRules, HostGrant, Mode, Network, Policy, ProjectSettings, WorkspaceMode,
    WorkspaceRules, WorkstationSettings, WslOptions,
};
#[cfg(target_os = "linux")]
pub(crate) use self::process::install_output;
#[cfg(windows)]
pub(crate) use self::process::signal_command;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) use self::process::stop_group;
#[cfg(any(target_os = "linux", target_os = "android"))]
use self::process::supervise_group;
#[cfg(target_os = "linux")]
use self::process::Invocation;
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
use self::process::COLLECT_FAULT;
use self::process::{command_output, truncated, SpawnedChild};
pub(crate) use self::process::{hold_timeout_status, stragglers_alive, WorkerOutput};
pub(crate) use self::runtime::SYSTEM_MOUNTS;
#[cfg(target_os = "linux")]
use self::runtime::{base_command, landlock, CARGO_HOME, RUSTUP_HOME};
use self::runtime::{detect, diagnostic};
pub(crate) use self::runtime::{plugin_command, reserved_env};
pub use self::runtime::{runtime, runtime_for, Runtime};
#[derive(Clone, Default)]
pub(crate) struct Sandbox {
    pub trusted_checkout: Option<PathBuf>,
    /// Host-provisioned inputs for this project's verifier only.
    pub verification_inputs: Option<PathBuf>,
    /// Controller-issued session identity, never a caller-supplied host path.
    /// ACP agents persist their session/load data in this isolated HOME.
    pub acp_home_session: Option<String>,
    pub settings: ProjectSettings,
    pub state_dir: Option<PathBuf>,
    /// The project of the run. With controller state and no project, the
    /// specialist restriction applies.
    pub project: Option<String>,
    pub read_only: bool,
    pub environment: Option<crate::environments::Runtime>,
    pub resources: Option<crate::resource_guard::Scope>,
    pub resource_permit: Option<std::sync::Arc<crate::resource_guard::Permit>>,
    pub resource_prepared: bool,
    /// The agent identity of the run, when the caller knows it. Managed
    /// per-agent rules and grants key on this name; `None` applies only
    /// the project-level rules and no grants.
    pub agent: Option<String>,
    /// The private temporary directory of one verification check. A host
    /// command gets it as `TMPDIR`; a confined command has its own `/tmp`.
    pub check_tmp: Option<PathBuf>,
}

/// The effective confinement one confined invocation applies: everything the
/// built `Invocation` decides about the sandboxed run -- the network mode,
/// the writable and readable mounts, and the environment allowlist. Two
/// confined plans describe the same confinement only when all of them are
/// equal, so a cached process may be reused only while the host still
/// produces the same plan: SSH keys, eligible host roots, specialists and
/// other host state can change after the process started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfinedPlan {
    /// The confined run keeps the host network.
    pub network: bool,
    /// Writable mounts, as (sandbox path, host source) pairs.
    pub writable: BTreeSet<(PathBuf, PathBuf)>,
    /// Read-only mounts, as (sandbox path, host source) pairs.
    pub readable: BTreeSet<(PathBuf, PathBuf)>,
    /// The environment allowlist the confined run sees.
    pub env: BTreeMap<String, String>,
}

/// How `Sandbox::spawn` would confine one run right now, computed without
/// launching anything. A cached process may be reused only while the host
/// still produces the same plan: SSH keys, eligible host roots and other
/// host state can change after the process started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnPlan {
    /// The worker sandbox enforces the run, with this effective confinement.
    Confined(ConfinedPlan),
    /// The run escapes confinement for this reason.
    Unconfined(String),
}

impl SpawnPlan {
    /// The reason this run escapes confinement, when it does. The companion
    /// callers that only report an unconfined run use it; a confined run
    /// carries its confinement in the `Confined` variant instead.
    pub fn unconfined_reason(&self) -> Option<&str> {
        match self {
            SpawnPlan::Confined(_) => None,
            SpawnPlan::Unconfined(reason) => Some(reason),
        }
    }
}

/// The outcome of `Sandbox::decide`: the built confined invocation with its
/// effective confinement, ready to spawn, or the unconfined fallback with
/// its canonical root and reason.
enum SpawnDecision {
    #[cfg(target_os = "linux")]
    Confined(Invocation, ConfinedPlan),
    #[cfg(windows)]
    Confined(crate::windows_isolation::ConfinedWorker, ConfinedPlan),
    /// A WSL2 run (Windows milestone W4): the built `wsl.exe` argv with the
    /// outcome it applies. The native surface never serves these runs. The
    /// secret transport rides the launcher's process environment, assembled
    /// at launch; an admission that never launches carries nothing.
    #[cfg(windows)]
    Wsl {
        argv: Vec<String>,
        outcome: WslOutcome,
    },
    Unconfined {
        root: PathBuf,
        reason: String,
    },
}

/// What a WSL2 worker invocation applies: the confinement plan of a
/// bubblewrap run inside the distro, or the reason an admissible run stays
/// unconfined.
#[cfg(windows)]
enum WslOutcome {
    Confined(ConfinedPlan),
    Unconfined(String),
}

/// The host environment a WSL run may forward: the locale and toolchain
/// selectors the unconfined native path already forwards, plus the home.
/// The caller owns it; `projected` hands out the borrowed slice the argv
/// builders take, so no temporary dangles.
#[cfg(windows)]
struct WslEnv {
    forwarded: Vec<(String, String)>,
    home: Option<PathBuf>,
}

#[cfg(windows)]
impl WslEnv {
    fn gather() -> Self {
        Self {
            forwarded: ["LANG", "TERM", "RUSTUP_TOOLCHAIN"]
                .iter()
                .filter_map(|name| {
                    std::env::var_os(name)
                        .map(|value| ((*name).to_string(), value.to_string_lossy().into_owned()))
                })
                .collect(),
            home: std::env::var_os("HOME").map(PathBuf::from),
        }
    }

    fn projected(&self) -> Vec<(&str, &str)> {
        self.forwarded
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }
}

pub(crate) fn worker_checkout(
    controller: &crate::controller::Controller,
    project: &str,
) -> Option<PathBuf> {
    let row = controller.board.project(project).ok()?;
    let root = controller.workspace_root(&row).ok()??;
    trusted_checkout(&controller.dir, project, &root)
}

pub(crate) fn trusted_checkout(state: &Path, project: &str, root: &Path) -> Option<PathBuf> {
    let config = std::fs::read(state.join("trusted-worktrees.json")).ok()?;
    let paths: std::collections::BTreeMap<String, PathBuf> =
        serde_json::from_slice(&config).ok()?;
    let pinned = paths.get(project)?;
    (pinned.is_absolute() && root.canonicalize().ok()? == *pinned && pinned.join(".git").is_dir())
        .then(|| pinned.clone())
}

impl Sandbox {
    pub(crate) fn seed_target(&self, root: &Path, name: &str) -> Result<(), String> {
        if let Some(inputs) = &self.verification_inputs {
            let seed = inputs.join("target");
            if (name == "target" || self.settings.sandbox.mode == Mode::Off)
                && self.pinned_build_tree(root)
                && seed.is_dir()
            {
                // Worker commands reuse their own private build. A verifier
                // checkout must never accept a pre-existing target instead.
                if name == "target" && root.join(name).symlink_metadata().is_ok_and(|m| m.is_dir())
                {
                    return Ok(());
                }
                crate::verifier::target_seed::prepare(&seed, root, name)?;
            }
        }
        Ok(())
    }

    /// Seed the operator's pinned `web/node_modules` into a trusted worker
    /// checkout, beside the private build seed. The copy lets a worker run
    /// its web checks without a network install; it is a real private copy
    /// (never linked to the shared inputs) that later commands reuse as-is.
    ///
    /// Seeding is skipped, without writing, whenever the checkout is not a
    /// trusted linked worktree, the operator inputs carry no real
    /// `web/node_modules` directory, `web/` is not a real directory, the
    /// checkout already owns a private copy, or either web manifest is
    /// missing, a symlink, or differs from the trusted inputs by one byte.
    pub(crate) fn seed_web_modules(&self, root: &Path) -> Result<(), String> {
        let Some(inputs) = &self.verification_inputs else {
            return Ok(());
        };
        if !self.pinned_build_tree(root) {
            return Ok(());
        }
        let seed = inputs.join("web/node_modules");
        if !seed.is_dir() {
            return Ok(());
        }
        // Never seed through a symlinked web/ directory.
        let web = root.join("web");
        if !web.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        // A worker's private copy belongs to the worker: reuse it, never
        // replace it, and never read manifests it may have moved past.
        if web
            .join("node_modules")
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir())
        {
            return Ok(());
        }
        // Only a checkout whose manifests match the trusted inputs byte for
        // byte may adopt the pinned dependency tree.
        for name in ["web/package.json", "web/package-lock.json"] {
            let file = root.join(name);
            let matches = file.symlink_metadata().is_ok_and(|m| m.is_file())
                && std::fs::read(&file).is_ok_and(|data| {
                    std::fs::read(inputs.join(name)).is_ok_and(|expected| data == expected)
                });
            if !matches {
                return Ok(());
            }
        }
        crate::verifier::target_seed::prepare(&seed, &web, "node_modules")?;
        Ok(())
    }

    // Never grant host execution to the enrolled checkout itself. Check the
    // reverse link too: a candidate can write a plausible .git file.
    pub(crate) fn trusted_worktree(&self, root: &Path) -> bool {
        self.settings.sandbox.mode == Mode::Off && self.pinned_build_tree(root)
    }

    // A private copy of the operator's dependency inputs does not require
    // permission to execute on the host. Keep all other pin checks intact.
    fn pinned_build_tree(&self, root: &Path) -> bool {
        let Some(pinned) = &self.trusted_checkout else {
            return false;
        };
        if !cfg!(target_os = "linux")
            || !self.settings.sandbox.workspace.is_trusted_local()
            || self.settings.network_forbidden()
            || self.settings.plan_mode
            || self.read_only
            || self.environment.is_some()
            || self.acp_home_session.is_some()
            || self
                .state_dir
                .as_deref()
                .is_none_or(crate::hosts::has_local_keys)
        {
            return false;
        }
        let git = root.join(".git");
        let Some((common, metadata)) = linked_git_metadata(root, &git) else {
            return false;
        };
        common == pinned.join(".git")
            && git.symlink_metadata().is_ok_and(|m| m.is_file())
            && std::fs::read_to_string(metadata.join("gitdir"))
                .is_ok_and(|back| Path::new(back.trim()) == git)
    }

    pub(crate) fn verification_root(&self) -> Option<&Path> {
        #[cfg(target_os = "linux")]
        if self.mode() == Mode::Required
            && self.settings.sandbox.workspace.is_trusted_local()
            && self.environment.is_none()
            && self.settings.verification_command()
                == crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK
            && self.verification_inputs.is_some()
            && self.confined()
        {
            return self.verification_inputs.as_deref();
        }
        None
    }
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

    /// Why commands must run confined and without network: the project of
    /// this run has specialist profiles, whose memory is in the controller
    /// state, or the controller cannot tell. Read on each call, so a new
    /// specialist applies to the next command.
    pub(crate) fn restriction(&self) -> Option<Restriction> {
        let state = self.state_dir.as_ref()?;
        // The controller makes this directory before the first specialist.
        if !state.join("profile-memory").is_dir() {
            return None;
        }
        match self
            .project
            .as_deref()
            .map(|project| crate::profiles::project_has_specialists(state, project))
        {
            Some(Ok(false)) => None,
            Some(Ok(true)) => Some(Restriction::Specialists),
            Some(Err(_)) | None => Some(Restriction::Unverified),
        }
    }

    pub(crate) fn specialist_restricted(&self) -> bool {
        self.restriction().is_some()
    }

    /// What a command of this project gets, and why it differs from the
    /// saved setting.
    pub(crate) fn effective(&self) -> EffectiveSandbox {
        let saved = &self.settings.sandbox;
        let mut effective = EffectiveSandbox {
            mode: saved.mode,
            network: saved.network,
            reason: None,
            note: None,
        };
        let off = saved.mode == Mode::Off;
        let keys = self
            .state_dir
            .as_deref()
            .is_some_and(crate::hosts::has_local_keys);
        if let Some(restriction) = self.restriction() {
            effective.mode = Mode::Required;
            effective.network = Network::None;
            if saved.mode != Mode::Required || saved.network != Network::None {
                let (reason, note) = match restriction {
                    Restriction::Specialists => (
                        "specialists",
                        "This project has specialist profiles, so commands always run in the sandbox without network.",
                    ),
                    Restriction::Unverified => (
                        "unverified",
                        "The controller cannot check the specialist profiles of this project, so commands run in the sandbox without network.",
                    ),
                };
                effective.reason = Some(reason);
                effective.note = Some(note);
            }
        } else if self.settings.network_forbidden() {
            effective.network = Network::None;
            if saved.mode == Mode::BestEffort {
                effective.mode = Mode::Required;
            }
            if off || saved.mode == Mode::BestEffort || saved.network != Network::None {
                effective.reason = Some(if self.settings.offline {
                    "offline"
                } else {
                    "local_only"
                });
                effective.note = Some(if off {
                    "Offline and local-only projects do not run unconfined commands. With sandbox mode off, commands are refused."
                } else {
                    "Offline and local-only projects run commands only in the sandbox without network."
                });
            }
        } else if keys && saved.mode != Mode::Required {
            if !off {
                effective.mode = Mode::Required;
            }
            effective.reason = Some("ssh_keys");
            effective.note = Some(if off {
                "The controller holds SSH keys and does not run unconfined commands. With sandbox mode off, commands are refused."
            } else {
                "The controller holds SSH keys, so commands run only in the sandbox."
            });
        } else if off && saved.network == Network::None {
            effective.network = Network::Host;
            effective.reason = Some("unconfined");
            effective.note = Some("Sandbox mode off does not restrict the network.");
        }
        effective
    }

    fn mode(&self) -> Mode {
        if self.specialist_restricted() {
            Mode::Required
        } else {
            self.settings.sandbox.mode
        }
    }

    /// Whether a terminal session may back a worker command under this
    /// policy. Only an explicit `Mode::Off` unconfined worker qualifies;
    /// `Required` and `BestEffort` never do, and specialist profiles force
    /// `Required`. The tool surface and the terminal runner share this one
    /// decision, so neither can weaken the policy or fall back implicitly.
    pub(crate) fn terminal_policy_allows(&self) -> bool {
        self.mode() == Mode::Off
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
        check_mount(&protected, &root, &root)?;
        // A checkout below the state directory must not borrow the Git
        // directory of a different checkout there.
        let git = root.join(".git");
        if let Some((common, metadata)) = linked_git_metadata(&root, &git) {
            if protected.iter().any(|state| common.starts_with(state))
                && !std::fs::read_to_string(metadata.join("gitdir"))
                    .is_ok_and(|back| Path::new(back.trim()) == git)
            {
                return Err(format!(
                    "sandbox mount overlaps controller state: {}",
                    common.display()
                ));
            }
        }
        Ok((root, protected))
    }

    fn fallback_reason(&self, reason: String) -> Result<String, String> {
        self.check_fallback(reason, self.mode())
    }

    fn check_fallback(&self, reason: String, mode: Mode) -> Result<String, String> {
        #[cfg(windows)]
        if self.mode() != Mode::Off {
            return Err(format!("worker sandbox required: {reason}"));
        }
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
        if mode == Mode::Required
            || self.settings.network_forbidden()
            || (mode != Mode::Off && std::env::var("ENTROPY_LOCAL_APP").as_deref() == Ok("1"))
        {
            return Err(format!("worker sandbox required: {reason}"));
        }
        Ok(reason)
    }

    /// A run carrying a workspace policy is admitted only when the surface
    /// can enforce it. It never falls back to unconfined execution.
    pub(crate) fn workspace_admission(&self) -> Result<(), String> {
        match self.settings.sandbox.workspace {
            WorkspaceMode::TrustedLocal => Ok(()),
            WorkspaceMode::Folder if self.mode() != Mode::Off => Ok(()),
            WorkspaceMode::Folder => Err(
                "folder workspace policy requires worker sandbox enforcement; sandbox.mode is off"
                    .into(),
            ),
            WorkspaceMode::Managed if self.mode() != Mode::Off => Ok(()),
            WorkspaceMode::Managed => Err(
                "managed workspace policy requires worker sandbox enforcement; sandbox.mode is off"
                    .into(),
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

    /// Resolve the Managed workspace enforcement for one worker command:
    /// the concrete narrowing plan (when an allowlist narrows access) and
    /// the agent's host grants. Non-Managed modes never produce either.
    fn worker_policy(
        &self,
        root: &Path,
        check_mount: &impl Fn(&Path) -> Result<(), String>,
    ) -> Result<WorkerPolicy, String> {
        let mut policy = WorkerPolicy::default();
        if self.settings.sandbox.workspace != WorkspaceMode::Managed {
            return Ok(policy);
        }
        if let Some(access) = workspace_access(&self.settings, self.agent.as_deref())? {
            let mut narrowing = narrow_workspace(root, &access)?;
            if self.settings.plan_mode || self.read_only {
                // A planning or diagnostic invocation never writes: every
                // writable carve-out downgrades to read-only, exactly as the
                // host grants do.
                for op in &mut narrowing.ops {
                    if let NarrowOp::Bind { write, .. } = op {
                        *write = false;
                    }
                }
            }
            check_narrowing(root, &narrowing, check_mount)?;
            policy.narrowing = Some(narrowing);
        }
        let grants = workspace_grants(&self.settings, self.agent.as_deref());
        if grants.is_empty() {
            return Ok(policy);
        }
        let state = self
            .state_dir
            .as_deref()
            .ok_or("managed workspace grants require the controller state directory")?;
        let store = crate::workspace_roots::Store::open(state)?;
        let roots = store.list()?;
        let mut targets = BTreeSet::new();
        for grant in &grants {
            let source = grant
                .source
                .canonicalize()
                .map_err(|err| format!("host grant {}: {err}", grant.source.display()))?;
            if !source.is_dir() {
                return Err(format!(
                    "host grant source {} is not a directory",
                    source.display()
                ));
            }
            if !roots.iter().any(|root| source.starts_with(root)) {
                return Err(format!(
                    "host grant {} is outside the eligible host roots",
                    source.display()
                ));
            }
            check_mount(&source)?;
            if grant.target.starts_with(root) {
                return Err(format!(
                    "host grant target {} is inside the workspace; mounted content would join the Git patch",
                    grant.target.display()
                ));
            }
            if !targets.insert(grant.target.clone()) {
                return Err(format!(
                    "host grant target {} is duplicated",
                    grant.target.display()
                ));
            }
            policy.mounts.push(WorkspaceMount {
                source,
                target: grant.target.clone(),
                // A live host write needs the explicit opt-in and never
                // happens in plan mode.
                write: grant.write && !self.settings.plan_mode && !self.read_only,
            });
        }
        Ok(policy)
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

    /// The admission decision `spawn` would make for one run, computed
    /// without launching anything: the confinement plan, or the refusal that
    /// stops the run. `spawn` and cache-reuse checks share `decide`, so
    /// there is one source of truth for how a run is admitted.
    pub fn admission(
        &self,
        root: &Path,
        program: &str,
        args: &[String],
        secrets: &[(&str, &str)],
    ) -> Result<SpawnPlan, String> {
        Ok(match self.decide(root, program, args, secrets)? {
            #[cfg(target_os = "linux")]
            SpawnDecision::Confined(_, plan) => SpawnPlan::Confined(plan),
            #[cfg(windows)]
            SpawnDecision::Confined(_, plan) => SpawnPlan::Confined(plan),
            #[cfg(windows)]
            SpawnDecision::Wsl {
                outcome: WslOutcome::Confined(plan),
                ..
            } => SpawnPlan::Confined(plan),
            #[cfg(windows)]
            SpawnDecision::Wsl {
                outcome: WslOutcome::Unconfined(reason),
                ..
            } => SpawnPlan::Unconfined(reason),
            SpawnDecision::Unconfined { reason, .. } => SpawnPlan::Unconfined(reason),
        })
    }

    /// Resolve how one run would be confined right now, without spawning:
    /// every admission rule of `spawn` (platform, Docker, workspace policy,
    /// mounts, managed grants, unconfined fallback) runs here.
    fn decide(
        &self,
        root: &Path,
        program: &str,
        args: &[String],
        secrets: &[(&str, &str)],
    ) -> Result<SpawnDecision, String> {
        if PlatformCapabilities::detect().shell_family() == ShellFamily::Unavailable {
            return Err(PHONE_REFUSAL.into());
        }
        if self.environment.is_some() {
            return Err("Streaming subprocesses are not available in Docker environments.".into());
        }
        self.workspace_admission()?;
        let (root, protected) = self.mount_paths(root)?;
        // A WSL2 opt-in replaces the native surface entirely (W4): the run
        // is admitted, confined or refused, inside the distro.
        #[cfg(windows)]
        if let Some(wsl) = self.settings.sandbox.wsl.as_ref() {
            return self.decide_wsl(&root, &protected, program, args, secrets, wsl);
        }
        if self.mode() != Mode::Off {
            let (bwrap, status) = detect();
            #[cfg(windows)]
            let _ = bwrap;
            #[cfg(target_os = "linux")]
            if status.available {
                // Building the invocation runs every mount and managed-grant
                // check without launching anything, and records the effective
                // confinement the invocation applies.
                let (invocation, plan) = self.command(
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
                    &|path| check_mount(&protected, &root, path),
                )?;
                return Ok(SpawnDecision::Confined(invocation, plan));
            }
            // Windows (milestone W3): the native isolation arm, parallel to
            // the bwrap block above. Building it touches no ACL and spawns
            // nothing, so the admission plan stays honest.
            #[cfg(windows)]
            if status.available {
                let (worker, plan) = self.windows_command(
                    &root,
                    program,
                    args,
                    secrets,
                    self.read_only.then_some(&[]),
                    "target",
                    &|path| check_mount(&protected, &root, path),
                )?;
                return Ok(SpawnDecision::Confined(worker, plan));
            }
            #[cfg(not(windows))]
            let reason = status.reason.unwrap_or_else(|| "bwrap unavailable".into());
            #[cfg(windows)]
            let reason = status
                .reason
                .unwrap_or_else(|| "native isolation unavailable".into());
            self.decide_unconfined(root, reason)
        } else {
            self.decide_unconfined(root, "project sandbox.mode is off".into())
        }
    }

    /// The unconfined admission: a workspace policy that cannot run
    /// unconfined is refused; otherwise the fallback rules decide whether the
    /// run escapes confinement at all, and why.
    fn decide_unconfined(&self, root: PathBuf, reason: String) -> Result<SpawnDecision, String> {
        if let Some(refusal) = self.workspace_unconfined_refusal(&reason) {
            return Err(refusal);
        }
        Ok(SpawnDecision::Unconfined {
            reason: self.fallback_reason(reason)?,
            root,
        })
    }

    /// The WSL2 admission for one run (Windows milestone W4). A project that
    /// opted in never falls back to the native surface: the run is confined
    /// inside the distro, or refused. An unconfined WSL run is reserved for
    /// `Mode::Off`; under the usual fallback rules a missing confinement is
    /// refused for Required and BestEffort. A surface that cannot start at
    /// all always refuses.
    #[cfg(windows)]
    fn decide_wsl(
        &self,
        root: &Path,
        protected: &[PathBuf],
        program: &str,
        args: &[String],
        secrets: &[(&str, &str)],
        wsl: &WslOptions,
    ) -> Result<SpawnDecision, String> {
        if self.mode() == Mode::Off {
            crate::wsl::require_surface(wsl.distro.as_deref())?;
            let env = WslEnv::gather();
            let forwarded = env.projected();
            let argv = crate::wsl::unconfined_argv(&Self::wsl_unconfined_input(
                root,
                program,
                args,
                secrets,
                wsl,
                &forwarded,
                env.home.as_deref(),
            ))?;
            return Ok(SpawnDecision::Wsl {
                argv,
                outcome: WslOutcome::Unconfined("project sandbox.mode is off".into()),
            });
        }
        match crate::wsl::probe(wsl.distro.as_deref()) {
            Ok(()) => {
                let policy =
                    self.worker_policy(root, &|path| check_mount(protected, root, path))?;
                let network = self.wsl_network();
                let env = WslEnv::gather();
                let forwarded = env.projected();
                let input = self.wsl_confined_input(
                    root, program, args, secrets, None, "target", wsl, &policy, &forwarded, network,
                );
                let (argv, plan) = crate::wsl::confined_argv(&input)?;
                Ok(SpawnDecision::Wsl {
                    argv,
                    outcome: WslOutcome::Confined(plan),
                })
            }
            // The distro itself cannot start: no WSL run is possible, and a
            // native fallback is exactly what the opt-in forbids.
            Err(crate::wsl::Unavailable::Surface(reason)) => {
                Err(format!("worker sandbox required: WSL2 {reason}"))
            }
            // The distro starts but bubblewrap cannot confine: the usual
            // fallback rules decide, and an admissible run stays inside the
            // distro, unconfined.
            Err(crate::wsl::Unavailable::Confinement(reason)) => {
                if let Some(refusal) = self.workspace_unconfined_refusal(&reason) {
                    return Err(refusal);
                }
                let reason = self.fallback_reason(reason)?;
                let env = WslEnv::gather();
                let forwarded = env.projected();
                let argv = crate::wsl::unconfined_argv(&Self::wsl_unconfined_input(
                    root,
                    program,
                    args,
                    secrets,
                    wsl,
                    &forwarded,
                    env.home.as_deref(),
                ))?;
                Ok(SpawnDecision::Wsl {
                    argv,
                    outcome: WslOutcome::Unconfined(reason),
                })
            }
        }
    }

    /// The network decision of a WSL run, mirroring the native confined
    /// builder: specialist profiles and a forbidden network both force isolation.
    #[cfg(windows)]
    fn wsl_network(&self) -> bool {
        !self.specialist_restricted()
            && !self.settings.network_forbidden()
            && self.settings.sandbox.network == Network::Host
    }

    /// Build the confined input of one WSL worker invocation. Every slice is
    /// borrowed from the caller's scope (the resolved `policy`, the projected
    /// `forwarded` env), so nothing dangles when the input is consumed.
    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    fn wsl_confined_input<'a>(
        &self,
        root: &'a Path,
        program: &'a str,
        args: &'a [String],
        secrets: &'a [(&str, &str)],
        writable_files: Option<&'a [PathBuf]>,
        target: &'a str,
        wsl: &'a WslOptions,
        policy: &'a WorkerPolicy,
        forwarded: &'a [(&str, &str)],
        network: bool,
    ) -> crate::wsl::ConfinedInput<'a> {
        crate::wsl::ConfinedInput {
            distro: wsl.distro.as_deref(),
            root,
            program,
            args,
            network,
            narrowing: policy.narrowing.as_ref(),
            writable_files,
            mounts: &policy.mounts,
            secrets,
            target,
            forwarded,
        }
    }

    /// Build the unconfined input of one WSL worker invocation, borrowing
    /// the projected env and home from the caller's scope.
    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    fn wsl_unconfined_input<'a>(
        root: &'a Path,
        program: &'a str,
        args: &'a [String],
        secrets: &'a [(&str, &str)],
        wsl: &'a WslOptions,
        forwarded: &'a [(&str, &str)],
        home: Option<&'a Path>,
    ) -> crate::wsl::UnconfinedInput<'a> {
        crate::wsl::UnconfinedInput {
            distro: wsl.distro.as_deref(),
            root,
            program,
            args,
            secrets,
            home,
            forwarded,
            target: "target",
        }
    }

    /// Spawn one run and report the plan it actually used: the confinement
    /// recorded while the invocation was built, or the reason the run escapes
    /// confinement. The plan describes the child that was launched, not a
    /// later re-derivation: host state can move on right after the spawn, and
    /// a cache that records the plan must record this one.
    pub fn spawn(
        &self,
        root: &Path,
        program: &str,
        args: &[String],
        secrets: &[(&str, &str)],
    ) -> Result<(SpawnedChild, SpawnPlan), String> {
        self.spawn_inner(root, program, args, secrets, false)
    }

    pub(crate) fn spawn_with_stderr(
        &self,
        root: &Path,
        program: &str,
        args: &[String],
        secrets: &[(&str, &str)],
    ) -> Result<(SpawnedChild, SpawnPlan), String> {
        self.spawn_inner(root, program, args, secrets, true)
    }

    fn spawn_inner(
        &self,
        root: &Path,
        program: &str,
        args: &[String],
        secrets: &[(&str, &str)],
        capture_stderr: bool,
    ) -> Result<(SpawnedChild, SpawnPlan), String> {
        match self.decide(root, program, args, secrets)? {
            #[cfg(target_os = "linux")]
            SpawnDecision::Confined(invocation, plan) => invocation
                .spawn_with_stderr(capture_stderr)
                .map(|child| (child, SpawnPlan::Confined(plan))),
            #[cfg(windows)]
            SpawnDecision::Confined(worker, plan) => worker
                .launch()
                .and_then(|worker| worker.spawn())
                .map(|child| (child, SpawnPlan::Confined(plan))),
            // A WSL2 run spawns the built argv. Like the Linux confined
            // spawn, stderr is dropped unless the caller drains it. The secret references
            // and forwarded values ride the launcher's process environment,
            // gated by the one-way WSLENV list the launcher assembles here
            // at launch: in memory, private to the tree, never an argv and
            // never a file. Stdin stays untouched, so a streaming run
            // keeps it.
            #[cfg(windows)]
            SpawnDecision::Wsl { argv, outcome } => {
                let wsl_env = WslEnv::gather();
                let launcher_env = crate::wsl::launcher_env(secrets, &wsl_env.projected());
                let mut command = crate::wsl::command(&argv, &launcher_env);
                command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(if capture_stderr {
                        Stdio::piped()
                    } else {
                        Stdio::null()
                    });
                let child = command
                    .spawn()
                    .map_err(|err| format!("cannot start WSL worker: {err}"))?;
                // On Windows every spawn arm returns one type; the WSL
                // launcher child is wrapped so the callers see a single
                // shape, exactly as the unconfined arm does.
                let child = crate::windows_isolation::ConfinedChild::from_std(child)
                    .map_err(|err| format!("cannot start WSL worker: {err}"))?;
                let plan = match outcome {
                    WslOutcome::Confined(plan) => SpawnPlan::Confined(plan),
                    WslOutcome::Unconfined(reason) => SpawnPlan::Unconfined(reason),
                };
                Ok((child, plan))
            }
            SpawnDecision::Unconfined { root, reason } => {
                let mut command = Self::unconfined_command(&root, program, args, "target");
                // Its own session, so that the owner of a server can end the
                // processes that the server starts.
                #[cfg(any(target_os = "linux", target_os = "android"))]
                unsafe {
                    use std::os::unix::process::CommandExt;
                    command.pre_exec(|| {
                        if libc::setsid() < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                let child = command
                    .envs(secrets.iter().copied())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(if capture_stderr {
                        Stdio::piped()
                    } else {
                        Stdio::null()
                    })
                    .spawn()
                    .map_err(|err| format!("unconfined: {reason}; run {program}: {err}"))?;
                // On Windows both arms return one type; the unconfined child
                // is wrapped so the callers see a single shape.
                #[cfg(windows)]
                let child = crate::windows_isolation::ConfinedChild::from_std(child)
                    .map_err(|err| format!("unconfined: {reason}; run {program}: {err}"))?;
                Ok((child, SpawnPlan::Unconfined(reason)))
            }
        }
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
        let out = self.run(
            root,
            program,
            &args,
            &[],
            self.read_only.then_some(&[]),
            "target",
        )?;
        // A read-only invocation is an inspection: its caller parses the
        // output, so a cut stream is a failure.
        if self.read_only && (truncated(&out.output.stdout) || truncated(&out.output.stderr)) {
            return Err(format!("the output of {program} is too large to inspect"));
        }
        Ok(out)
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
        self.run_with_fds(
            root,
            program,
            args,
            secrets,
            writable_files,
            target,
            cancellation,
            &[],
        )
    }

    /// `host_fds` stay open in a command that runs without the sandbox.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_with_fds<S: AsRef<OsStr>>(
        &self,
        root: &Path,
        program: &str,
        args: &[S],
        secrets: &[(&str, &str)],
        writable_files: Option<&[PathBuf]>,
        target: &str,
        cancellation: Option<&crate::subagents::Cancellation>,
        host_fds: &[i32],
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
            let restriction = self.restriction();
            if restriction.is_some() {
                settings.sandbox.network = Network::None;
            }
            let policy = self.worker_policy(&root, &|path| check_mount(&protected, &root, path))?;
            let mut output = environment.run(
                &root,
                program,
                args,
                secrets,
                writable_files,
                target,
                &settings,
                cancellation,
                permit,
                &policy,
            )?;
            if restriction.is_some() {
                output.network_notice = settings.isolated_network_notice(restriction);
            }
            return Ok(output);
        }
        // A WSL2 opt-in replaces the native surface entirely (W4). A Docker
        // environment selected for this run stays the more specific choice.
        #[cfg(windows)]
        if let Some(wsl) = self.settings.sandbox.wsl.as_ref() {
            return self.run_wsl(
                &root,
                &protected,
                program,
                args,
                secrets,
                writable_files,
                target,
                cancellation,
                permit,
                wsl,
            );
        }
        let check_mount = |path: &Path| check_mount(&protected, &root, path);

        let trusted = writable_files.is_none() && self.trusted_worktree(&root);
        let mode = if trusted { Mode::Off } else { self.mode() };
        if !host_fds.is_empty() && mode != Mode::Off {
            return Err("The sandbox setting changed. Run the command again.".into());
        }
        let reason = if trusted {
            "operator-authorized trusted local worktree".to_string()
        } else if mode == Mode::Off {
            "project sandbox.mode is off".to_string()
        } else {
            let (bwrap, status) = detect();
            #[cfg(windows)]
            let _ = bwrap;
            #[cfg(target_os = "linux")]
            if status.available {
                let (invocation, _) = self.command(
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
            // Windows (milestone W3): the native isolation arm, parallel to
            // the bwrap block above.
            #[cfg(windows)]
            if status.available {
                let (worker, _) = self.windows_command(
                    &root,
                    program,
                    args,
                    secrets,
                    writable_files,
                    target,
                    &check_mount,
                )?;
                match worker
                    .launch()
                    .and_then(|worker| worker.output(cancellation, permit))
                {
                    Ok(output) => return Ok(output),
                    Err(error) => error,
                }
            } else {
                status
                    .reason
                    .unwrap_or_else(|| "native isolation unavailable".into())
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            status.reason.unwrap_or_else(|| "bwrap unavailable".into())
        };
        if let Some(refusal) = self.workspace_unconfined_refusal(&reason) {
            return Err(refusal);
        }
        let reason = self.check_fallback(reason, mode)?;
        // An explicit opt-out cannot promise filesystem or network isolation.
        // Do not pass ambient controller credentials even in this mode.
        //
        // Windows (milestone W2): only an explicit `Mode::Off` runs here. A
        // POSIX shell invocation becomes a PowerShell script fed on stdin and
        // confined to a Job object, so stop, timeout and cancel kill the whole
        // tree. Required and BestEffort keep refusing exactly as before.
        #[cfg(windows)]
        let script = if self.mode() == Mode::Off {
            crate::windows_exec::shell_invocation(program, args)
        } else {
            None
        };
        #[cfg(windows)]
        let mut command = match &script {
            Some(_) => Self::unconfined_command(
                &root,
                crate::windows_exec::powershell_program(),
                &["-NoProfile", "-NonInteractive", "-Command", "-"],
                target,
            ),
            None => Self::unconfined_command(&root, program, args, target),
        };
        #[cfg(unix)]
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
        if let Some(tmp) = &self.check_tmp {
            command.env("TMPDIR", tmp);
        } else if trusted {
            command.env("TMPDIR", crate::types::scratch_root());
        }
        if trusted {
            if let Some(inputs) = &self.verification_inputs {
                command.env("ENTROPY_WEB_MODULES", inputs.join("web/node_modules"));
                command
                    .env("CARGO_PROFILE_TEST_DEBUG", "0")
                    .env("CARGO_INCREMENTAL", "0");
            }
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if permit.is_some() {
            supervise_group(&mut command);
        }
        #[cfg(unix)]
        if !host_fds.is_empty() {
            use std::os::unix::process::CommandExt;
            let fds = host_fds.to_vec();
            // Clear close-on-exec in the child only.
            unsafe {
                command.pre_exec(move || {
                    for fd in &fds {
                        if libc::fcntl(*fd, libc::F_SETFD, 0) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        #[cfg(not(unix))]
        let _ = host_fds;
        let (output, interrupted) = command_output(
            command.envs(secrets.iter().copied()),
            cancellation,
            permit,
            true,
            #[cfg(windows)]
            script,
            #[cfg(windows)]
            false,
        )
        .map_err(|err| format!("unconfined: {reason}; run {program}: {err}"))?;
        Ok(WorkerOutput {
            output,
            unconfined: Some(reason),
            interrupted,
            network_notice: HOST_NOTICE,
        })
    }

    /// Run one worker command through the project's WSL2 surface (Windows
    /// milestone W4). The confinement is built by `crate::wsl`; the native
    /// PowerShell path never serves these runs, so a missing WSL surface is
    /// a refusal under `Mode::Required` and only an explicit
    /// `Mode::BestEffort` may stay unconfined inside the distro.
    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    fn run_wsl<S: AsRef<OsStr>>(
        &self,
        root: &Path,
        protected: &[PathBuf],
        program: &str,
        args: &[S],
        secrets: &[(&str, &str)],
        writable_files: Option<&[PathBuf]>,
        target: &str,
        cancellation: Option<&crate::subagents::Cancellation>,
        permit: Option<&crate::resource_guard::Permit>,
        wsl: &WslOptions,
    ) -> Result<WorkerOutput, String> {
        let args = args
            .iter()
            .map(|arg| arg.as_ref().to_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or("WSL worker arguments must be valid Unicode".to_string())?;
        if self.mode() == Mode::Off {
            crate::wsl::require_surface(wsl.distro.as_deref())?;
            let env = WslEnv::gather();
            let forwarded = env.projected();
            let argv = crate::wsl::unconfined_argv(&Self::wsl_unconfined_input(
                root,
                program,
                &args,
                secrets,
                wsl,
                &forwarded,
                env.home.as_deref(),
            ))?;
            // The secret references and forwarded values ride the launcher's
            // process environment, gated by the one-way WSLENV list: in
            // memory, private to the tree, never an argv and never a file.
            // Stdin stays untouched.
            let launcher_env = crate::wsl::launcher_env(secrets, &env.projected());
            let mut command = crate::wsl::command(&argv, &launcher_env);
            let result = command_output(
                &mut command,
                cancellation,
                permit,
                true,
                #[cfg(windows)]
                None,
                #[cfg(windows)]
                true,
            );
            let (output, interrupted) = result.map_err(|err| {
                format!("unconfined: project sandbox.mode is off; run {program}: {err}")
            })?;
            return Ok(WorkerOutput {
                output,
                unconfined: Some("project sandbox.mode is off".to_string()),
                interrupted,
                network_notice: WSL_NOTICE,
            });
        }
        let argv = match crate::wsl::probe(wsl.distro.as_deref()) {
            Ok(()) => {
                let policy =
                    self.worker_policy(root, &|path| check_mount(protected, root, path))?;
                let network = self.wsl_network();
                let env = WslEnv::gather();
                let forwarded = env.projected();
                let input = self.wsl_confined_input(
                    root,
                    program,
                    &args,
                    secrets,
                    writable_files,
                    target,
                    wsl,
                    &policy,
                    &forwarded,
                    network,
                );
                let (argv, _) = crate::wsl::confined_argv(&input)?;
                argv
            }
            Err(crate::wsl::Unavailable::Surface(reason)) => {
                return Err(format!("worker sandbox required: WSL2 {reason}"));
            }
            Err(crate::wsl::Unavailable::Confinement(reason)) => {
                if let Some(refusal) = self.workspace_unconfined_refusal(&reason) {
                    return Err(refusal);
                }
                let reason = self.fallback_reason(reason)?;
                let env = WslEnv::gather();
                let forwarded = env.projected();
                let argv = crate::wsl::unconfined_argv(&Self::wsl_unconfined_input(
                    root,
                    program,
                    &args,
                    secrets,
                    wsl,
                    &forwarded,
                    env.home.as_deref(),
                ))?;
                let launcher_env = crate::wsl::launcher_env(secrets, &env.projected());
                let mut command = crate::wsl::command(&argv, &launcher_env);
                let result = command_output(
                    &mut command,
                    cancellation,
                    permit,
                    true,
                    #[cfg(windows)]
                    None,
                    #[cfg(windows)]
                    true,
                );
                let (output, interrupted) =
                    result.map_err(|err| format!("unconfined: {reason}; run {program}: {err}"))?;
                return Ok(WorkerOutput {
                    output,
                    unconfined: Some(reason),
                    interrupted,
                    network_notice: WSL_NOTICE,
                });
            }
        };
        let env = WslEnv::gather();
        let launcher_env = crate::wsl::launcher_env(secrets, &env.projected());
        let mut command = crate::wsl::command(&argv, &launcher_env);
        let result = command_output(
            &mut command,
            cancellation,
            permit,
            false,
            #[cfg(windows)]
            None,
            #[cfg(windows)]
            true,
        );
        let (output, interrupted) =
            result.map_err(|err| format!("cannot start WSL worker: {err}"))?;
        let restriction = self.restriction();
        let network = self.wsl_network();
        Ok(WorkerOutput {
            output,
            unconfined: None,
            interrupted,
            network_notice: if network {
                "host"
            } else {
                self.settings.isolated_network_notice(restriction)
            },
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
            // A policy forbids extra host mounts; the workstation home and
            // overlay are such a mount. Callers skip the workstation under
            // a policy, so a workstation here is a programming error to
            // refuse.
            let mode = match self.settings.sandbox.workspace {
                WorkspaceMode::Folder => "folder",
                WorkspaceMode::Managed => "managed",
                WorkspaceMode::TrustedLocal => unreachable!("a policy was required above"),
            };
            return Err(format!(
                "{mode} workspace policy does not mount the workstation home"
            ));
        }
        let (invocation, _) = self.command(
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
            &|path| check_mount(&protected, &root, path),
        )?;
        invocation.output(cancellation, self.resource_permit.as_deref())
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
    ) -> Result<(Invocation, ConfinedPlan), String> {
        use std::io::{Seek, Write};
        use std::os::fd::{AsRawFd, FromRawFd};

        let restriction = self.restriction();
        let network = restriction.is_none()
            && !self.settings.network_forbidden()
            && self.settings.sandbox.network == Network::Host;
        // The summary of the confinement this invocation applies, recorded
        // while the invocation is built: every decision below reports what
        // it mounts or exports, so the summary can never drift from the
        // built command.
        let mut plan = ConfinedPlan {
            network,
            ..Default::default()
        };
        // Managed workspace enforcement resolves before any mount: the
        // narrowing plan and the host grants are part of the bind layout.
        let policy = self.worker_policy(root, check_mount)?;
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
                    plan.readable.insert((dest.to_path_buf(), source.clone()));
                    command.arg("--ro-bind").arg(source).arg(dest);
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(format!("inspect mount {}: {err}", source.display())),
            }
            Ok(())
        };
        let mut compiler_cache = false;
        if target == ".verify-target" {
            if let Some(inputs) = self.verification_root() {
                bind_ro(
                    &inputs.join("web/node_modules"),
                    Path::new("/tmp/entropy-modules"),
                )?;
                let wrapper = inputs.join("sccache");
                let seed = inputs.join("compiler");
                if wrapper.symlink_metadata().is_ok_and(|m| m.is_file())
                    && seed.symlink_metadata().is_ok_and(|m| m.is_dir())
                {
                    bind_ro(&wrapper, Path::new("/tmp/sccache"))?;
                    bind_ro(&seed, Path::new("/tmp/compiler"))?;
                    compiler_cache = true;
                }
            }
        }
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
                // The overlay layers make /usr/local and /opt writable.
                plan.writable
                    .insert((local.to_path_buf(), workstation.upper().join("local")));
                plan.writable
                    .insert((PathBuf::from("/opt"), workstation.upper().join("opt")));
            }
            let home_mount = workstation.home_mount();
            command
                .arg("--bind")
                .arg(workstation.home())
                .arg(home_mount);
            plan.writable
                .insert((home_mount.to_path_buf(), workstation.home()));
            // The inbox may contain hard links to the controller's store.
            // Mode bits alone do not stop the mapped owner from using chmod.
            let inbox = workstation.home().join("inbox");
            let inbox_mount = home_mount.join("inbox");
            command.arg("--ro-bind").arg(&inbox).arg(&inbox_mount);
            plan.readable.insert((inbox_mount, inbox));
        }
        if let Some(id) = &self.acp_home_session {
            let state = self
                .state_dir
                .as_ref()
                .ok_or("Missing ACP state directory.")?;
            let homes = crate::platform::private_dir(state, "acp-homes", true)?;
            let home = crate::platform::private_dir(&homes, id, true)?;
            let target = Path::new("/tmp/home");
            command.arg("--bind").arg(&home).arg(target);
            plan.writable.insert((target.to_owned(), home));
        }
        let cargo_bin = cargo.as_ref().map(|cargo| cargo.join("bin"));
        let program_path = Path::new(program);
        let program = cargo_bin
            .as_ref()
            .and_then(|bin| program_path.strip_prefix(bin).ok())
            .map(|suffix| Path::new(CARGO_HOME).join("bin").join(suffix))
            .unwrap_or_else(|| program_path.to_owned());
        let root_writable = writable_files.is_none() && policy.narrowing.is_none();
        command
            .arg(if root_writable { "--bind" } else { "--ro-bind" })
            .arg(root)
            .arg(root);
        let root_mount = (root.to_path_buf(), root.to_path_buf());
        if root_writable {
            plan.writable.insert(root_mount);
        } else {
            plan.readable.insert(root_mount);
        }
        let mut sealed_masks: Vec<PathBuf> = Vec::new();
        if let Some(narrowing) = &policy.narrowing {
            // The narrowed root is read-only. Apply the resolved decisions
            // in order: masks hide denied paths, binds re-materialize the
            // allowed ones. The masks stay writable until every mount point
            // exists; they are sealed read-only just before the chdir.
            for op in &narrowing.ops {
                match op {
                    NarrowOp::Mask(path) => {
                        command.arg("--tmpfs").arg(path);
                        sealed_masks.push(path.clone());
                        plan.readable.insert((path.clone(), path.clone()));
                    }
                    NarrowOp::Bind { path, write } => {
                        command
                            .arg(if *write { "--bind" } else { "--ro-bind" })
                            .arg(path)
                            .arg(path);
                        let bind = (path.clone(), path.clone());
                        if *write {
                            plan.writable.insert(bind);
                        } else {
                            plan.readable.insert(bind);
                        }
                    }
                }
            }
            // The build target directory is a worker artifact area, not
            // workspace content; it stays writable under any narrowing.
            let target_dir = root.join(target);
            if target_dir.exists() {
                command.arg("--bind").arg(&target_dir).arg(&target_dir);
                plan.writable.insert((target_dir.clone(), target_dir));
            }
        }
        // Git metadata is controller-owned; worker commands may not plant a
        // future hook or change repository configuration.
        let git = root.join(".git");
        if git
            .symlink_metadata()
            .is_ok_and(|meta| !meta.file_type().is_symlink())
        {
            command.arg("--ro-bind").arg(&git).arg(&git);
            plan.readable.insert((git.clone(), git.clone()));
            if let Some((common, metadata)) = linked_git_metadata(root, &git) {
                check_mount(&common)?;
                if !metadata.starts_with(&common) {
                    return Err("worktree Git metadata is outside the common Git directory".into());
                }
                command.arg("--ro-bind").arg(&common).arg(&common);
                plan.readable.insert((common.clone(), common.clone()));
            }
        }
        for file in writable_files.into_iter().flatten() {
            command.arg("--bind").arg(file).arg(file);
            plan.writable.insert((file.clone(), file.clone()));
        }
        for mount in &policy.mounts {
            command
                .arg(if mount.write { "--bind" } else { "--ro-bind" })
                .arg(&mount.source)
                .arg(&mount.target);
            let bind = (mount.target.clone(), mount.source.clone());
            if mount.write {
                plan.writable.insert(bind);
            } else {
                plan.readable.insert(bind);
            }
        }
        // Record the environment allowlist exactly as the invocation sets
        // it: the confined run sees only these variables.
        if compiler_cache {
            // Private socket in the invocation's tmpfs. The seed is only
            // written by a trusted host build, never by a candidate.
            for (key, value) in [
                ("SCCACHE_DIR", "/tmp/compiler"),
                ("SCCACHE_SERVER_UDS", "/tmp/cache.sock"),
                ("SCCACHE_LOCAL_RW_MODE", "READ_ONLY"),
                ("SCCACHE_CACHE_SIZE", "4G"),
                ("SCCACHE_IGNORE_SERVER_IO_ERROR", "1"),
            ] {
                command.args(["--setenv", key, value]);
                plan.env.insert(key.into(), value.into());
            }
        }
        plan.env.insert(
            "HOME".to_string(),
            workstation
                .and_then(|ws| ws.home_mount().to_str())
                .unwrap_or("/tmp/home")
                .to_string(),
        );
        plan.env.insert("TMPDIR".to_string(), "/tmp".to_string());
        plan.env
            .insert("CARGO_HOME".to_string(), CARGO_HOME.to_string());
        plan.env
            .insert("RUSTUP_HOME".to_string(), RUSTUP_HOME.to_string());
        plan.env
            .insert("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string());
        plan.env
            .insert("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string());
        plan.env.insert(
            "PATH".to_string(),
            std::env::join_paths(&path)
                .map_err(|err| err.to_string())?
                .to_string_lossy()
                .into_owned(),
        );
        plan.env.insert(
            "CARGO_TARGET_DIR".to_string(),
            root.join(target).to_string_lossy().into_owned(),
        );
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
            // Offline builds use the mounted cache, but installed tools must
            // still go to the agent's writable, persistent home.
            let cargo_home = workstation.home_mount().join(".cargo");
            let key = if network {
                "CARGO_HOME"
            } else {
                "CARGO_INSTALL_ROOT"
            };
            plan.env
                .insert(key.into(), cargo_home.to_string_lossy().into_owned());
            command.arg("--setenv").arg(key).arg(cargo_home);
        }
        if !network {
            // Keep the mounted registry and git cache visible. The persistent
            // home may have no index and cannot fetch one without a network.
            plan.env.insert("CARGO_NET_OFFLINE".into(), "true".into());
            command.args(["--setenv", "CARGO_NET_OFFLINE", "true"]);
        }
        if target == "target" && self.verification_inputs.is_some() && self.pinned_build_tree(root)
        {
            for (name, value) in [
                ("CARGO_PROFILE_TEST_DEBUG", "0"),
                ("CARGO_INCREMENTAL", "0"),
            ] {
                plan.env.insert(name.into(), value.into());
                command.args(["--setenv", name, value]);
            }
        }
        // The home variables above point at the sandbox's copies of the
        // controller's configured toolchain paths, never at its real home.
        for name in ["LANG", "TERM", "RUSTUP_TOOLCHAIN"] {
            if let Some(value) = std::env::var_os(name) {
                plan.env
                    .insert(name.to_string(), value.to_string_lossy().into_owned());
                command.arg("--setenv").arg(name).arg(value);
            }
        }
        // Every mount point now exists. Seal the masking tmpfs read-only so
        // denied paths can be neither read nor created inside them; the
        // allowed re-binds are separate mount points and stay usable.
        for path in sealed_masks.iter().rev() {
            command.arg("--remount-ro").arg(path);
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
                // The wrapper below exports the named secrets inside the
                // sandbox; the confined run sees their values too.
                plan.env.insert((*name).to_string(), (*value).to_string());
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
            // A narrowed Managed workspace replaces the whole-root write
            // permission with the concrete allowlisted paths.
            let build_dir = root.join(target);
            let mut writable: Vec<&Path> = vec![Path::new("/tmp")];
            match &policy.narrowing {
                Some(plan) => {
                    for path in plan.writable() {
                        // Landlock path-beneath rules only take directory
                        // paths on this kernel. A writable file's parent
                        // directory covers it; the read-only mounts still
                        // enforce the narrower boundary.
                        if path.is_dir() {
                            writable.push(path);
                        } else if let Some(parent) = path.parent() {
                            writable.push(parent);
                        }
                    }
                    if build_dir.exists() {
                        writable.push(build_dir.as_path());
                    }
                }
                None => writable.push(root),
            }
            // Opt-in write grants are writable outside the workspace root
            // too; the Landlock rules must cover them in every case.
            writable.extend(
                policy
                    .mounts
                    .iter()
                    .filter(|mount| mount.write)
                    .map(|mount| mount.target.as_path()),
            );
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
        Ok((
            Invocation {
                command,
                status_read,
                status_write,
                secret_fd,
                inherited_fds: inherited_fds.to_vec(),
                network_notice: if network {
                    "host"
                } else {
                    self.settings.isolated_network_notice(restriction)
                },
            },
            plan,
        ))
    }

    /// Build the confined invocation for one Windows worker run (milestone
    /// W3): the grants, the environment allowlist and the command line,
    /// without applying an ACL or launching anything. The decisions mirror
    /// the Linux `command` builder; the platform primitives differ because
    /// Windows has no mount namespace, so the boundary is made of ACEs.
    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    fn windows_command<S: AsRef<OsStr>>(
        &self,
        root: &Path,
        program: &str,
        args: &[S],
        secrets: &[(&str, &str)],
        writable_files: Option<&[PathBuf]>,
        target: &str,
        check_mount: &impl Fn(&Path) -> Result<(), String>,
    ) -> Result<(crate::windows_isolation::ConfinedWorker, ConfinedPlan), String> {
        use crate::windows_isolation::{ConfinedWorker, GrantItem, Walk};
        // The command line is UTF-16; arguments that are not valid UTF-8 go
        // over lossily, exactly as the shell translation already requires.
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.as_ref().to_string_lossy().into_owned())
            .collect();
        let restriction = self.restriction();
        let network = restriction.is_none()
            && !self.settings.network_forbidden()
            && self.settings.sandbox.network == Network::Host;
        // The summary of the confinement this invocation applies, recorded
        // while it is built, exactly as the Linux builder does.
        let mut plan = ConfinedPlan {
            network,
            ..Default::default()
        };
        let policy = self.worker_policy(root, check_mount)?;
        // A POSIX shell invocation becomes a PowerShell script fed on stdin,
        // as the unconfined path does; any other program runs directly.
        let script = crate::windows_exec::shell_invocation(program, &args);
        let (launch, script_text, deadline) = match &script {
            Some(script) => (
                vec![
                    crate::windows_exec::powershell_program().to_string(),
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-Command".to_string(),
                    "-".to_string(),
                ],
                Some(script.text.clone()),
                script.deadline,
            ),
            None => (
                std::iter::once(program.to_string())
                    .chain(args.iter().cloned())
                    .collect::<Vec<_>>(),
                None,
                None,
            ),
        };
        // A read-only invocation never writes, whatever the caller listed.
        // The spawn and output entry points express this as
        // `read_only.then_some(&[])`; applying the same downgrade here keeps
        // every entry point honest, including the ones that do not convert.
        let writable_files = if self.read_only {
            const NO_FILES: &[PathBuf] = &[];
            Some(NO_FILES)
        } else {
            writable_files
        };
        let root_writable = writable_files.is_none() && policy.narrowing.is_none();
        let private =
            std::env::temp_dir().join(format!("entropy-container-{}", uuid::Uuid::new_v4()));
        let home = private.join("home");
        // Every grant names this launch's unique container SID, so no later
        // or concurrent run inherits it and cleanup revokes exactly these.
        // Windows already grants packaged applications access to system
        // binaries. Never rewrite system or caller-selected executable ACLs.
        let mut grants: Vec<GrantItem> = Vec::new();
        grants.push(GrantItem::allow(private.clone(), true, Walk::None));
        if policy.narrowing.is_none() {
            // Git metadata stays read-only inside the root, so the worker can
            // commit but cannot plant a future hook.
            grants.push(GrantItem {
                path: root.to_path_buf(),
                decision: crate::windows_isolation::Decision::Allow {
                    write: root_writable,
                },
                walk: Walk::Full,
                skip: Some(root.join(".git")),
            });
            let git = root.join(".git");
            if git.exists() {
                grants.push(GrantItem::allow(git, false, Walk::Full));
            }
            let mount = (root.to_path_buf(), root.to_path_buf());
            if root_writable {
                plan.writable.insert(mount);
            } else {
                plan.readable.insert(mount);
            }
        } else {
            // The narrowed root is read-only; the operations carve out the
            // allowed reads and writes. A mask strips and denies its subtree
            // with an inheritable deny-read ACE; traversal stays allowed, so
            // the re-binds that follow a mask remain reachable and an
            // explicit allow beats the inherited deny. The ops apply in
            // order, exactly as the Linux mounts do.
            grants.push(GrantItem::allow(root.to_path_buf(), false, Walk::Full));
            plan.readable
                .insert((root.to_path_buf(), root.to_path_buf()));
            if let Some(narrowing) = &policy.narrowing {
                for op in &narrowing.ops {
                    match op {
                        NarrowOp::Mask(path) => {
                            grants.push(GrantItem::mask(path.clone()));
                            plan.readable.insert((path.clone(), path.clone()));
                        }
                        NarrowOp::Bind { path, write } => {
                            grants.push(GrantItem::allow(path.clone(), *write, Walk::Full));
                            let bind = (path.clone(), path.clone());
                            if *write {
                                plan.writable.insert(bind);
                            } else {
                                plan.readable.insert(bind);
                            }
                        }
                    }
                }
            }
            let git = root.join(".git");
            if git.is_dir() {
                grants.push(GrantItem::allow(git.clone(), false, Walk::Full));
                plan.readable.insert((git.clone(), git.clone()));
            }
        }
        // The build target directory is a worker artifact area, not
        // workspace content; it stays writable under any narrowing.
        let target_dir = root.join(target);
        plan.env.insert(
            "CARGO_TARGET_DIR".to_string(),
            target_dir.to_string_lossy().into_owned(),
        );
        if target_dir.exists() {
            grants.push(GrantItem::allow(target_dir.clone(), true, Walk::Full));
            plan.writable
                .insert((target_dir.clone(), target_dir.clone()));
        }
        for file in writable_files.into_iter().flatten() {
            grants.push(GrantItem::allow(file.clone(), true, Walk::None));
            plan.writable.insert((file.clone(), file.clone()));
        }
        for mount in &policy.mounts {
            // The mount target appears at its absolute path: a junction when
            // it does not exist yet, then both ends granted.
            if !mount.target.exists() {
                let status = std::process::Command::new("cmd.exe")
                    .args(["/c", "mklink", "/J"])
                    .arg(&mount.target)
                    .arg(&mount.source)
                    .status()
                    .map_err(|err| {
                        format!("create mount point {}: {err}", mount.target.display())
                    })?;
                if !status.success() {
                    return Err(format!(
                        "mklink /J {} {}",
                        mount.target.display(),
                        mount.source.display()
                    ));
                }
            }
            grants.push(GrantItem::allow(
                mount.target.clone(),
                mount.write,
                Walk::None,
            ));
            grants.push(GrantItem::allow(
                mount.source.clone(),
                mount.write,
                Walk::Full,
            ));
            let bind = (mount.target.clone(), mount.source.clone());
            if mount.write {
                plan.writable.insert(bind);
            } else {
                plan.readable.insert(bind);
            }
        }
        // The worker sees a private profile: never the controller's home,
        // AppData or temp, and no cargo credentials.
        let mut env = Vec::new();
        let mut record = |name: &str, value: String| {
            env.push((name.to_string(), value.clone()));
            plan.env.insert(name.to_string(), value);
        };
        if let Some(value) = std::env::var_os("PATH") {
            record("PATH", value.to_string_lossy().into_owned());
        }
        if let Some(value) = std::env::var_os("SystemRoot") {
            record("SystemRoot", value.to_string_lossy().into_owned());
        }
        record("USERPROFILE", home.to_string_lossy().into_owned());
        record("HOME", home.to_string_lossy().into_owned());
        record(
            "APPDATA",
            home.join("AppData").to_string_lossy().into_owned(),
        );
        record(
            "LOCALAPPDATA",
            home.join("AppData/Local").to_string_lossy().into_owned(),
        );
        record("TEMP", private.to_string_lossy().into_owned());
        record("TMP", private.to_string_lossy().into_owned());
        record("TMPDIR", private.to_string_lossy().into_owned());
        record("GIT_OPTIONAL_LOCKS", "0".to_string());
        record("GIT_CONFIG_NOSYSTEM", "1".to_string());
        // The home variables above point at the private copy, never at the
        // controller's real profile.
        for name in ["LANG", "TERM", "RUSTUP_TOOLCHAIN"] {
            if let Some(value) = std::env::var_os(name) {
                record(name, value.to_string_lossy().into_owned());
            }
        }
        for (name, value) in secrets {
            if reserved_env(name)
                || name.contains('\0')
                || name.contains('=')
                || value.contains('\0')
            {
                return Err("invalid or reserved sandbox environment name/value".into());
            }
            record(name, (*value).to_string());
        }
        let network_notice = if network {
            "host"
        } else {
            self.settings.isolated_network_notice(restriction)
        };
        let (program, args) = launch
            .split_first()
            .expect("the launch always has a program");
        Ok((
            ConfinedWorker::new(
                (*program).to_string(),
                args.to_vec(),
                script_text,
                root.to_path_buf(),
                env,
                grants,
                network,
                network_notice,
                deadline,
                Some(private),
            ),
            plan,
        ))
    }
}

/// Check every path that a narrowed workspace mounts, just before the mount.
/// The walk saw real files and directories only; a path that now resolves
/// elsewhere changed after the walk.
fn check_narrowing(
    root: &Path,
    narrowing: &NarrowedPaths,
    check_mount: &impl Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    for op in &narrowing.ops {
        let (NarrowOp::Mask(path) | NarrowOp::Bind { path, .. }) = op;
        if path.canonicalize().ok().as_ref() != Some(path) {
            return Err(format!(
                "managed workspace path changed or is a symbolic link: {}",
                path.display()
            ));
        }
        check_mount(path)?;
    }
    // The build directory gets a writable mount of its own.
    for name in ["target", ".verify-target"] {
        if root
            .join(name)
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return Err(format!(
                "managed workspace cannot mount {name}: it is a symbolic link"
            ));
        }
    }
    Ok(())
}

/// Directories below the state directory that hold project checkouts.
const CHECKOUT_AREAS: [&str; 2] = ["scratch", "projects"];

/// Whether `relative`, below a state directory, is inside one checkout.
fn in_checkout_area(relative: &Path) -> bool {
    let mut parts = relative.components();
    matches!(parts.next(), Some(std::path::Component::Normal(area))
        if CHECKOUT_AREAS.iter().any(|name| area == *name))
        && matches!(parts.next(), Some(std::path::Component::Normal(_)))
}

/// Refuse a mount that would expose controller state. `path` and `root` are
/// canonical. Below the state directory, a run can mount only its own
/// checkout and the Git directory that this checkout is linked to.
fn check_mount(protected: &[PathBuf], root: &Path, path: &Path) -> Result<(), String> {
    let own = || {
        path.starts_with(root)
            || linked_git_metadata(root, &root.join(".git"))
                .is_some_and(|(common, _)| common == path)
    };
    if protected.iter().any(|state| {
        state.starts_with(path)
            || path
                .strip_prefix(state)
                .is_ok_and(|relative| !(in_checkout_area(relative) && own()))
    }) {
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

#[cfg(all(test, target_os = "linux"))]
mod output_tests;

#[cfg(all(test, target_os = "linux"))]
mod narrow_link_tests;

#[cfg(all(test, target_os = "linux"))]
mod state_area_tests;

#[cfg(all(test, target_os = "linux"))]
mod web_seed_tests;
