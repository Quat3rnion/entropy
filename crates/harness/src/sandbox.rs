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

/// Per-project rules for the Managed workspace mode: read and write
/// allowlists plus per-agent narrowing and host grants.
///
/// A nonempty allowlist narrows the existing workspace access; an empty
/// allowlist leaves it unrestricted. Rules never broaden sandbox
/// authority: a path is writable only when both the read and the write
/// allowlist admit it (deny wins), and a read-only host grant never
/// becomes writable through a write rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceRules {
    /// Project-wide read allowlist of workspace-relative globs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    /// Project-wide write allowlist of workspace-relative globs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
    /// Per-agent narrowing and host grants, keyed by agent name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentWorkspaceRules>,
}

impl WorkspaceRules {
    pub(crate) fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Compile every glob and reject invalid grant shapes before the rules
    /// are stored.
    pub(crate) fn validate(&self) -> Result<(), String> {
        for (scope, patterns) in [
            ("workspace read", &self.read),
            ("workspace write", &self.write),
        ] {
            for pattern in patterns {
                compile_pattern(pattern)
                    .map_err(|err| format!("{scope} glob {pattern:?}: {err}"))?;
            }
        }
        let mut agents: Vec<_> = self.agents.iter().collect();
        agents.sort_by_key(|(name, _)| *name);
        for (name, agent) in agents {
            for (scope, patterns) in [("read", &agent.read), ("write", &agent.write)] {
                for pattern in patterns {
                    compile_pattern(pattern)
                        .map_err(|err| format!("agent {name} {scope} glob {pattern:?}: {err}"))?;
                }
            }
            let mut targets = BTreeSet::new();
            for grant in &agent.grants {
                grant
                    .validate()
                    .map_err(|err| format!("agent {name} host grant: {err}"))?;
                if !targets.insert(&grant.target) {
                    return Err(format!(
                        "agent {name} host grant target {} is duplicated",
                        grant.target.display()
                    ));
                }
            }
        }
        Ok(())
    }
}

fn compile_pattern(pattern: &str) -> Result<crate::glob_pattern::GlobPattern, String> {
    crate::glob_pattern::GlobPattern::new(pattern)
        .map_err(|err| format!("{err} {}", crate::glob_pattern::SYNTAX))
}

/// Per-agent narrowing and host grants inside a project's rules. Every
/// list narrows the project-level rules; it never broadens them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentWorkspaceRules {
    /// Agent read allowlist. Empty inherits the project rule.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    /// Agent write allowlist. Empty inherits the project rule.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
    /// Host directory mounts for this agent. They default to read-only;
    /// a live host write needs an explicit `write` opt-in.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<HostGrant>,
}

/// One host directory mounted into a sandboxed worker command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostGrant {
    /// Host directory to mount. It must fall under an eligible host root.
    pub source: PathBuf,
    /// Absolute mount point inside the sandbox, outside the workspace so
    /// mounted content never joins the Git patch.
    pub target: PathBuf,
    /// Explicit opt-in for live host writes. The default is read-only.
    #[serde(default)]
    pub write: bool,
}

impl HostGrant {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !self.source.is_absolute() {
            return Err("source must be an absolute path".into());
        }
        if !self.target.is_absolute() {
            return Err("target must be an absolute path".into());
        }
        // The workspace-overlap check compares path components, so a target
        // such as /elsewhere/../workspace/x must not slip past it.
        for path in [&self.source, &self.target] {
            if path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            }) {
                return Err("grant paths must not contain . or .. components".into());
            }
        }
        Ok(())
    }
}

/// The effective read/write narrowing for one agent under a Managed
/// workspace. Project and agent allowlists intersect: every nonempty list
/// narrows, and a write requires the read permission too (deny wins).
pub(crate) struct WorkspaceAccess {
    project_read: Vec<crate::glob_pattern::GlobPattern>,
    project_write: Vec<crate::glob_pattern::GlobPattern>,
    agent_read: Vec<crate::glob_pattern::GlobPattern>,
    agent_write: Vec<crate::glob_pattern::GlobPattern>,
}

impl WorkspaceAccess {
    pub(crate) fn can_read(&self, relative: &str) -> bool {
        allowed(&self.project_read, &self.agent_read, relative)
    }

    pub(crate) fn can_write(&self, relative: &str) -> bool {
        self.can_read(relative) && allowed(&self.project_write, &self.agent_write, relative)
    }

    /// The write-list permission alone, for callers that already know the
    /// path is readable. Avoids re-running the read matchlists per file.
    fn write_allowed(&self, relative: &str) -> bool {
        allowed(&self.project_write, &self.agent_write, relative)
    }
}

fn allowed(
    allow: &[crate::glob_pattern::GlobPattern],
    narrow: &[crate::glob_pattern::GlobPattern],
    relative: &str,
) -> bool {
    (allow.is_empty() || allow.iter().any(|glob| glob.matches(relative)))
        && (narrow.is_empty() || narrow.iter().any(|glob| glob.matches(relative)))
}

/// The narrowing that applies to one agent, or `None` when the workspace
/// policy is not Managed or no allowlist narrows access. Callers treat
/// `None` as the unchanged Folder-style baseline.
pub(crate) fn workspace_access(
    settings: &ProjectSettings,
    agent: Option<&str>,
) -> Result<Option<WorkspaceAccess>, String> {
    if settings.sandbox.workspace != WorkspaceMode::Managed {
        return Ok(None);
    }
    let rules = &settings.sandbox.workspace_rules;
    let agent_rules = agent.and_then(|name| rules.agents.get(name));
    let compile = |patterns: &[String]| -> Result<Vec<_>, String> {
        patterns
            .iter()
            .map(|pattern| compile_pattern(pattern))
            .collect()
    };
    let project_read = compile(&rules.read)?;
    let project_write = compile(&rules.write)?;
    let agent_read = compile(agent_rules.map_or(&[][..], |agent| agent.read.as_slice()))?;
    let agent_write = compile(agent_rules.map_or(&[][..], |agent| agent.write.as_slice()))?;
    if project_read.is_empty()
        && project_write.is_empty()
        && agent_read.is_empty()
        && agent_write.is_empty()
    {
        return Ok(None);
    }
    Ok(Some(WorkspaceAccess {
        project_read,
        project_write,
        agent_read,
        agent_write,
    }))
}

/// The host grants configured for one agent. They exist only under the
/// Managed mode and only inside the running agent's own section.
pub(crate) fn workspace_grants(settings: &ProjectSettings, agent: Option<&str>) -> Vec<HostGrant> {
    if settings.sandbox.workspace != WorkspaceMode::Managed {
        return Vec::new();
    }
    agent
        .and_then(|name| settings.sandbox.workspace_rules.agents.get(name))
        .map_or_else(Vec::new, |agent| agent.grants.clone())
}

/// One mount decision of a narrowed Managed workspace, in the order the
/// sandbox applies it. A `Mask` hides a path with a tmpfs and wipes any
/// earlier bind inside it, so the re-binds of allowed paths always follow
/// the mask of their parent.
#[derive(Debug)]
pub(crate) enum NarrowOp {
    /// Hide this path from the worker (tmpfs).
    Mask(PathBuf),
    /// Bind this path into the sandbox, read-write only with the write
    /// allowlist's explicit permission.
    Bind { path: PathBuf, write: bool },
}

/// The concrete sandbox path decisions a narrowed Managed workspace needs.
#[derive(Debug, Default)]
pub(crate) struct NarrowedPaths {
    pub ops: Vec<NarrowOp>,
}

impl NarrowedPaths {
    /// The read-write paths for the Landlock write boundary.
    pub(crate) fn writable(&self) -> Vec<&Path> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                NarrowOp::Bind { path, write: true } => Some(path.as_path()),
                _ => None,
            })
            .collect()
    }
}

/// One resolved host directory mount for a worker command.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceMount {
    pub source: PathBuf,
    pub target: PathBuf,
    /// True only with an explicit write opt-in, outside plan mode.
    pub write: bool,
}

/// The resolved Managed workspace enforcement for one worker command.
/// `narrowing` present means the workspace root is read-only and the
/// listed operations carve out the allowed reads and writes.
#[derive(Debug, Default)]
pub(crate) struct WorkerPolicy {
    pub narrowing: Option<NarrowedPaths>,
    pub mounts: Vec<WorkspaceMount>,
}

/// Walk the workspace and resolve the allowlists into mount decisions.
/// `.git` is always re-bound read-only so the worker can still commit; a
/// directory without a single readable file is masked away entirely.
pub(crate) fn narrow_workspace(
    root: &Path,
    access: &WorkspaceAccess,
) -> Result<NarrowedPaths, String> {
    let tree = classify(root, "", access)?;
    let mut plan = NarrowedPaths::default();
    emit_level(root, &tree, &mut plan.ops);
    Ok(plan)
}

/// One classified directory level plus the flags its parent needs. The
/// whole tree is classified in a single bottom-up pass, so every file is
/// inspected exactly once and the masking decisions below reuse the
/// precomputed levels instead of walking the subtree again.
struct Level {
    entries: Vec<Entry>,
    /// True when at least one entry at this level is denied.
    denied: bool,
    /// True when some file at or below this level is denied or
    /// write-allowlisted, so the subtree needs a mask and re-binds.
    dirty: bool,
    /// True when at least one file at or below this level is readable.
    readable: bool,
}

/// One allowed entry of a classified level. `write` is the explicit
/// read-write opt-in. `dirty` marks a directory whose subtree needs inner
/// operations; it carries that subtree's precomputed classification.
struct Entry {
    path: PathBuf,
    write: bool,
    dirty: bool,
    subtree: Option<Box<Level>>,
}

/// Classify one directory level and everything below it in one pass.
/// `prefix` is `dir`'s workspace-relative path with a trailing slash.
fn classify(dir: &Path, prefix: &str, access: &WorkspaceAccess) -> Result<Level, String> {
    let found = std::fs::read_dir(dir)
        .map_err(|err| format!("read workspace for the managed policy: {err}"))?;
    let mut level = Level {
        entries: Vec::new(),
        denied: false,
        dirty: false,
        readable: false,
    };
    for entry in found {
        let entry = entry.map_err(|err| err.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|err| format!("inspect {}: {err}", path.display()))?;
        // Git metadata is controller-owned; it stays visible so the worker
        // can still commit its deltas.
        if name == ".git" && !kind.is_symlink() {
            level.entries.push(Entry {
                path,
                write: false,
                dirty: false,
                subtree: None,
            });
            continue;
        }
        let relative = format!("{prefix}{name}");
        // Never mount through a link: the host resolves it, so the mount
        // would expose its target. A link in a visible directory resolves
        // inside the sandbox, where only the admitted paths exist.
        if kind.is_symlink() {
            if access.can_read(&relative) {
                level.readable = true;
            } else {
                level.denied = true;
                level.dirty = true;
            }
            continue;
        }
        if kind.is_dir() {
            let child = classify(&path, &format!("{relative}/"), access)?;
            if !child.readable {
                // No readable file below: the whole directory is denied. An
                // empty denied subtree is clean, so it does not make this
                // level dirty.
                level.denied = true;
                level.dirty |= child.dirty;
                continue;
            }
            level.readable = true;
            level.dirty |= child.dirty;
            level.entries.push(Entry {
                path,
                write: false,
                dirty: child.dirty,
                subtree: Some(Box::new(child)),
            });
            continue;
        }
        if access.can_read(&relative) {
            let write = access.write_allowed(&relative);
            level.readable = true;
            level.dirty |= write;
            level.entries.push(Entry {
                path,
                write,
                dirty: false,
                subtree: None,
            });
        } else {
            level.denied = true;
            level.dirty = true;
        }
    }
    Ok(level)
}

/// Emit the masking decisions for one classified level, which is currently
/// fully visible. When any entry is denied, `dir` is masked and only the
/// allowed entries are re-bound. When no entry at this level is denied the
/// level itself stays visible through the read-only root, but entries that
/// need action are still re-bound: a write-allowlisted file gets its
/// read-write bind and a dirty subtree recurses after its bind and mask.
fn emit_level(dir: &Path, level: &Level, ops: &mut Vec<NarrowOp>) {
    if level.denied {
        ops.push(NarrowOp::Mask(dir.to_path_buf()));
        emit_entries(level.entries.iter(), ops);
        return;
    }
    let needed: Vec<&Entry> = level
        .entries
        .iter()
        .filter(|entry| entry.write || entry.dirty)
        .collect();
    emit_entries(needed.into_iter(), ops);
}

/// `dir` was just masked: re-bind its allowed entries and recurse into
/// the dirty ones, using their precomputed classifications. A dirty
/// directory is materialized with a bind, then masked again so only its
/// allowed entries remain visible.
fn emit_entries<'a>(entries: impl Iterator<Item = &'a Entry>, ops: &mut Vec<NarrowOp>) {
    for entry in entries {
        ops.push(NarrowOp::Bind {
            path: entry.path.clone(),
            write: entry.write,
        });
        if entry.dirty {
            ops.push(NarrowOp::Mask(entry.path.clone()));
            let subtree = entry
                .subtree
                .as_ref()
                .expect("a dirty entry always carries its subtree");
            emit_entries(subtree.entries.iter(), ops);
        }
    }
}

/// Per-project opt-in for WSL2 worker execution (Windows milestone W4).
/// When present, worker commands run inside the selected WSL distro under
/// bubblewrap, and the native PowerShell surface is never used as a
/// fallback. Omitted by every project that did not opt in, on every
/// platform.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WslOptions {
    /// The distro passed to `wsl.exe -d`. None runs the distro WSL already
    /// defaults to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distro: Option<String>,
}

impl WslOptions {
    /// Validate the selected distro name before a run depends on it.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if let Some(distro) = &self.distro {
            if distro.trim().is_empty()
                || distro.chars().count() > 100
                || distro.chars().any(char::is_control)
            {
                return Err(
                    "wsl.distro must be 1 to 100 characters without control characters.".into(),
                );
            }
        }
        Ok(())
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
    /// Read/write rules and host grants for the Managed mode. Meaningless
    /// without `workspace: managed`; stored settings of older projects are
    /// unaffected.
    #[serde(default, skip_serializing_if = "WorkspaceRules::is_empty")]
    pub workspace_rules: WorkspaceRules,
    /// Opt-in WSL2 worker execution (Windows only). Omitted preserves the
    /// native execution surface of projects saved before this setting
    /// existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl: Option<WslOptions>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectSettings {
    pub offline: bool,
    pub local_only: bool,
    pub plan_mode: bool,
    pub auto_triage: bool,
    /// The background sweep starts every Ready card while capacity allows.
    /// On by default, also for projects saved before this setting existed.
    pub auto_dispatch: bool,
    /// Retry a card automatically when the code knows its run failed for a
    /// cause that another attempt can correct. Off by default.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_retry: bool,
    /// Controller-owned: the board event sequence at which `auto_retry` was
    /// last turned on. Earlier blocks are not retried.
    #[doc(hidden)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_retry_mark: Option<i64>,
    /// New untitled operator chats get a title from the configured naming
    /// model. Opt-out: on by default, also for projects saved before this
    /// setting existed.
    pub session_naming_enabled: bool,
    /// Ignore the saved turn, time and cost limits for task card runs.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unlimited_run_budget: bool,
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

/// Two settings are equal when a run is admitted the same way. The automatic
/// retry switch only unblocks cards, so it does not count: a change of it
/// keeps triage claims, review admissions and queued phases valid.
impl PartialEq for ProjectSettings {
    fn eq(&self, other: &Self) -> bool {
        let admission = |settings: &Self| {
            let mut settings = settings.clone();
            settings.auto_retry = false;
            settings.auto_retry_mark = None;
            serde_json::to_value(settings).ok()
        };
        admission(self) == admission(other)
    }
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self {
            offline: false,
            local_only: false,
            plan_mode: false,
            auto_triage: true,
            auto_dispatch: true,
            auto_retry: false,
            auto_retry_mark: None,
            session_naming_enabled: true,
            unlimited_run_budget: false,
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
    pub(crate) fn auto_triage_enabled(&self) -> bool {
        self.auto_triage || self.auto_dispatch
    }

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

    pub(crate) fn isolated_network_notice(&self, restriction: Option<Restriction>) -> &'static str {
        match (self.offline, self.local_only, restriction) {
            (true, true, _) => "none (offline and local-only); host loopback is not reachable",
            (true, false, _) => "none (offline); host loopback is not reachable",
            (false, true, _) => "none (local-only); host loopback is not reachable",
            (false, false, Some(Restriction::Specialists)) => "none; host loopback is not reachable. This project has specialist profiles, so commands always run in the sandbox without network. An operator can do network work in a project without specialists",
            (false, false, Some(Restriction::Unverified)) => "none; host loopback is not reachable. The controller cannot check the specialist profiles of this project, so commands run in the sandbox without network",
            (false, false, None) => "none; host loopback is not reachable",
        }
    }
}

/// The sandbox that commands of a project get.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct EffectiveSandbox {
    pub mode: Mode,
    pub network: Network,
    /// Why this differs from the saved setting.
    pub reason: Option<&'static str>,
    pub note: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Restriction {
    Specialists,
    /// The project is unknown or the profile store cannot be read.
    Unverified,
}

#[cfg(windows)]
const WSL_NOTICE: &str = "unconfined; network isolation is not enforced. This command ran without the sandbox in the WSL distribution, with network access. It can change real systems";

/// What the model reads after a command that ran without the sandbox.
pub(crate) const HOST_NOTICE: &str = "unconfined; network isolation is not enforced. This command ran on the host as the controller user, with network access. It can change real systems";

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

pub(crate) struct WorkerOutput {
    pub output: Output,
    pub unconfined: Option<String>,
    pub interrupted: Option<&'static str>,
    pub network_notice: &'static str,
}

/// The child type `Sandbox::spawn` returns. On Unix it is the std process;
/// on Windows the confined launch needs raw CreateProcessW, and std offers
/// no way to build a Child from raw handles, so a shim covers the surface
/// the ACP, language-server and MCP callers use.
#[cfg(not(windows))]
type SpawnedChild = Child;
#[cfg(windows)]
type SpawnedChild = crate::windows_isolation::ConfinedChild;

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
fn probe_windows(path: PathBuf) -> (PathBuf, Runtime) {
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
        match self.decide(root, program, args, secrets)? {
            #[cfg(target_os = "linux")]
            SpawnDecision::Confined(invocation, plan) => invocation
                .spawn()
                .map(|child| (child, SpawnPlan::Confined(plan))),
            #[cfg(windows)]
            SpawnDecision::Confined(worker, plan) => worker
                .launch()
                .and_then(|worker| worker.spawn())
                .map(|child| (child, SpawnPlan::Confined(plan))),
            // A WSL2 run spawns the built argv. Like the Linux confined
            // spawn, stderr is dropped so a failed confinement cannot
            // deadlock a caller that never reads it. The secret references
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
                    .stderr(Stdio::null());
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
                    .stderr(Stdio::null())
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

#[cfg(any(target_os = "linux", target_os = "android"))]
fn supervise_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    // Stop the group leader if the controller dies before group registration.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(std::io::Error::other("controller exited"));
            }
            Ok(())
        });
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn install_output(
    command: &mut Command,
    cancellation: Option<&crate::subagents::Cancellation>,
    permit: &crate::resource_guard::Permit,
) -> Result<Output, String> {
    supervise_group(command);
    let (output, interrupted) = command_output(command, cancellation, Some(permit), true)
        .map_err(|e| format!("Installer failed: {e}"))?;
    if let Some(reason) = interrupted.or_else(|| permit.stop_reason()) {
        return Err(reason.to_owned());
    }
    Ok(output)
}

/// Test seam: end the collection of the next command on this thread, once its
/// output pipes are closed, with a panic (true) or an error (false).
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
thread_local! {
    static COLLECT_FAULT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Process groups that did not empty when they were stopped. Settlement must
/// not close an attempt while one of them has a member.
#[cfg(any(target_os = "linux", target_os = "android"))]
static STRAGGLERS: std::sync::Mutex<Vec<crate::resource_guard::process::Group>> =
    std::sync::Mutex::new(Vec::new());

/// Stop a group within `limit`; remember it when it does not empty.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn stop_group(
    group: crate::resource_guard::process::Group,
    limit: std::time::Duration,
) -> bool {
    if group.stop_within(limit).is_ok() {
        return true;
    }
    STRAGGLERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(group);
    false
}

/// True while a process that could not be stopped is still alive.
pub(crate) fn stragglers_alive() -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut groups = STRAGGLERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        groups.retain(|group| !group.is_empty().unwrap_or(false));
        !groups.is_empty()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    false
}

/// A spawned command. Every way out of its collection that did not reap it,
/// an error or a panic, ends its process group and reaps it. A confined
/// command's launcher runs with `--die-with-parent`, so its death ends the
/// processes inside. Windows uses its Job object instead.
#[cfg(not(windows))]
struct Spawned {
    child: Child,
    collected: bool,
}

#[cfg(not(windows))]
impl std::ops::Deref for Spawned {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}

#[cfg(not(windows))]
impl std::ops::DerefMut for Spawned {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

#[cfg(not(windows))]
impl Drop for Spawned {
    fn drop(&mut self) {
        if self.collected {
            return;
        }
        // The unreaped leader still owns the group ID. Wait for the members
        // to end; failures are ignored because a drop must not panic.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Ok(group) = crate::resource_guard::process::Group::observe(self.child.id()) {
            stop_group(group, std::time::Duration::from_secs(30));
        }
        signal_command(&self.child, true);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command_output(
    cmd: &mut Command,
    cancellation: Option<&crate::subagents::Cancellation>,
    permit: Option<&crate::resource_guard::Permit>,
    unconfined: bool,
    #[cfg(windows)] script: Option<crate::windows_exec::Script>,
    #[cfg(windows)] job_tree: bool,
) -> std::io::Result<(Output, Option<&'static str>)> {
    #[cfg(not(windows))]
    use crate::resource_guard::{HOLD_TIMEOUT, STOP_GRACE_SECONDS};
    // The PowerShell script path needs the full spawn-and-poll machinery:
    // the script is fed on stdin and the tree is confined to a Job object.
    // `job_tree` marks the other tree-kill surface (WSL launcher runs): the
    // Job makes stop, timeout and cancel end the launcher deterministically,
    // and WSL then tears the distro-side session tree down with it.
    let idle = cancellation.is_none() && permit.is_none();
    #[cfg(windows)]
    let idle = idle && script.is_none();
    // Even without a permit or cancellation token, inherited pipes can
    // outlive the command. Use the group-aware collector where available.
    if idle && cfg!(windows) {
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
    #[cfg(windows)]
    let deadline = script.as_ref().and_then(|script| script.deadline);
    #[cfg(windows)]
    let job = match (script.is_some(), job_tree) {
        (true, _) | (false, true) => Some(crate::windows_exec::Job::create()?),
        (false, false) => None,
    };
    #[cfg(windows)]
    let stdin = if script.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    #[cfg(not(windows))]
    let stdin = Stdio::null();
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    #[cfg(windows)]
    if let Some(job) = &job {
        use std::os::windows::io::AsRawHandle;
        if let Err(err) = job.assign(AsRawHandle::as_raw_handle(&child)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        if let Some(script) = &script {
            // The script only runs once PowerShell reads it, so the Job already
            // owns the whole tree before any command can start.
            crate::windows_exec::write_script(&mut child, &script.text);
        }
    }
    #[cfg(not(windows))]
    let mut child = Spawned {
        child,
        collected: false,
    };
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
                // `wait_stopped` can have reaped the child: do not signal again.
                #[cfg(not(windows))]
                {
                    child.collected = true;
                }
                return Err(err);
            }
        }
    } else {
        None
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = unconfined;
    // The Windows poll machinery lives in windows_exec::collect so the
    // confined worker path and the unconfined script path share one
    // implementation; the Unix loop below stays as it was.
    #[cfg(windows)]
    return crate::windows_exec::collect(&mut child, cancellation, permit, deadline, job);
    #[cfg(not(windows))]
    {
        let mut reason = None;
        let mut timed_out = false;
        let (mut stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        std::thread::scope(|scope| {
            // Owned here, so that a way out ends the command before the scope
            // waits for the pipe readers.
            let mut child = child;
            let output = scope.spawn(move || bounded(&mut stdout));
            let errors = scope.spawn(move || bounded(&mut stderr));
            let mut terminating = None;
            let mut resource_checked = std::time::Instant::now();
            let status = loop {
                #[cfg(all(test, any(target_os = "linux", target_os = "android")))]
                if output.is_finished() && errors.is_finished() {
                    if let Some(panic) = COLLECT_FAULT.take() {
                        assert!(!panic, "injected collection panic");
                        return Err(std::io::Error::other("injected collection error"));
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "android"))]
                if terminating.is_none() && exited_unreaped(&child)? {
                    // Kill background descendants in this group before releasing
                    // the slot, even if they closed their inherited output pipes.
                    // The unreaped leader still owns the group ID.
                    if let Some(group) = &group {
                        group.stop()?;
                    } else {
                        signal_command(&child, true);
                    }
                    break child.wait()?;
                }
                #[cfg(any(target_os = "linux", target_os = "android"))]
                if let (Some(group), Some(_)) = (&group, terminating) {
                    if group.is_empty()? {
                        break child.wait()?;
                    }
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                if output.is_finished() && errors.is_finished() {
                    if let Some(status) = child.try_wait()? {
                        break status;
                    }
                }
                let now = std::time::Instant::now();
                #[cfg(windows)]
                if let Some(deadline) = deadline {
                    if terminating.is_none() && now >= deadline {
                        // The `timeout` wrapper's wall-clock limit. Ending the job
                        // kills the whole tree with this exit code, matching the
                        // coreutils convention the Unix wrapper already produces.
                        if let Some(job) = &job {
                            job.terminate(crate::windows_exec::TIMEOUT_EXIT_CODE);
                        }
                        let _ = child.kill();
                        break child.wait()?;
                    }
                }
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
                    #[cfg(windows)]
                    if let Some(job) = &job {
                        // Stop and cancel end the whole tree here, not just the
                        // shell process. The exit code is irrelevant; the caller
                        // reports the cancellation reason.
                        job.terminate(1);
                    }
                    let _ = child.kill();
                    break child.wait()?;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            };
            child.collected = true;
            #[cfg(windows)]
            if let Some(job) = &mut job {
                // Closing the last job handle ends any descendant still alive, so
                // the reader threads below see their pipes close.
                job.close();
            }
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
}

/// What one output stream keeps from its start and from its end.
#[cfg(not(windows))]
const STREAM_HALF: usize = 4 * 1024 * 1024;

/// The start of the marker of a cut stream. The first byte after the newline
/// is not valid UTF-8, so a strict parser cannot accept a cut stream.
const TRUNCATED: &[u8] = b"\n\xff[output truncated: ";

fn truncated(stream: &[u8]) -> bool {
    stream
        .windows(TRUNCATED.len())
        .any(|window| window == TRUNCATED)
}

/// Read a stream to its end, keeping a bounded head and tail. The rest is
/// drained, so the writer does not block.
#[cfg(not(windows))]
fn bounded(reader: &mut impl std::io::Read) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::new();
    Read::take(&mut *reader, STREAM_HALF as u64).read_to_end(&mut head)?;
    let mut tail = std::collections::VecDeque::new();
    let mut omitted = 0;
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        tail.extend(&chunk[..read]);
        if tail.len() > STREAM_HALF {
            let excess = tail.len() - STREAM_HALF;
            tail.drain(..excess);
            omitted += excess;
        }
    }
    let mut tail = Vec::from(tail);
    if omitted == 0 {
        head.append(&mut tail);
        return Ok(head);
    }
    // Cut at line ends where possible, so that no line appears in part and
    // the redaction of a secret sees the whole value.
    if let Some(end) = head.iter().rposition(|byte| *byte == b'\n') {
        if head.len() - end <= chunk.len() {
            omitted += head.len() - end - 1;
            head.truncate(end + 1);
        }
    }
    if let Some(start) = tail
        .iter()
        .take(chunk.len())
        .position(|byte| *byte == b'\n')
    {
        omitted += start + 1;
        tail.drain(..=start);
    }
    head.extend_from_slice(TRUNCATED);
    head.extend_from_slice(format!("{omitted} bytes omitted]\n").as_bytes());
    head.append(&mut tail);
    Ok(head)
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

pub(crate) fn signal_command(child: &Child, force: bool) {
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
    use super::{
        AgentWorkspaceRules, HostGrant, Mode, Policy, ProjectSettings, Sandbox, WorkspaceMode,
        WorkspaceRules,
    };

    #[cfg(target_os = "linux")]
    #[test]
    fn unmetered_shell_exit_closes_inherited_pipes_without_late_output() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args([
            "-c",
            "(sleep 2; printf late; printf late >&2) & printf out; printf err >&2; exit 7",
        ]);
        let token = crate::subagents::Cancellation::detached();
        for cancellation in [Some(&token), None] {
            let (out, reason) = super::command_output(&mut cmd, cancellation, None, true).unwrap();
            assert_eq!(reason, None);
            assert_eq!(out.status.code(), Some(7));
            assert_eq!(out.stdout, b"out");
            assert_eq!(out.stderr, b"err");
        }
    }

    /// Live members of the process group `leader`.
    #[cfg(target_os = "linux")]
    fn group_members(leader: i32) -> Vec<i32> {
        std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| {
                let pid: i32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                let mut parts = stat.rsplit_once(") ")?.1.split_whitespace();
                let live = !matches!(parts.next()?, "Z" | "X");
                (live && parts.nth(1)?.parse() == Ok(leader)).then_some(pid)
            })
            .collect()
    }

    /// A shell that closes its pipes and keeps a background writer alive.
    #[cfg(target_os = "linux")]
    fn abandoned_writer(panic: bool) {
        let dir = crate::types::scratch_root().join(format!("reap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cmd = std::process::Command::new("sh");
        cmd.args([
            "-c",
            "echo $$ > leader; (while :; do echo x >> log; sleep 0.02; done) >/dev/null 2>&1 & exec >/dev/null 2>&1; wait",
        ])
        .current_dir(&dir);
        super::COLLECT_FAULT.set(Some(panic));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::command_output(&mut cmd, None, None, true)
        }));
        assert!(match &result {
            Err(_) => panic,
            Ok(result) => !panic && result.is_err(),
        });
        let leader = std::fs::read_to_string(dir.join("leader"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let left = group_members(leader);
        // Clean up before the assertion, so that a failure leaves nothing.
        unsafe { libc::kill(-leader, libc::SIGKILL) };
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(left.is_empty(), "still alive: {left:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_collection_error_leaves_no_live_process_of_the_command() {
        abandoned_writer(false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_collection_panic_leaves_no_live_process_of_the_command() {
        abandoned_writer(true);
    }

    fn sandbox_with(workspace: WorkspaceMode, mode: Mode) -> Sandbox {
        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.workspace = workspace;
        sandbox.settings.sandbox.mode = mode;
        sandbox
    }

    #[test]
    fn terminal_policy_only_admits_explicit_unconfined_workers() {
        // Only Mode::Off qualifies for a terminal session. Required and
        // BestEffort are never admitted, and profile state forces Required
        // even when the setting says off, so neither can weaken the policy.
        assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off).terminal_policy_allows());
        assert!(!sandbox_with(WorkspaceMode::TrustedLocal, Mode::Required).terminal_policy_allows());
        assert!(
            !sandbox_with(WorkspaceMode::TrustedLocal, Mode::BestEffort).terminal_policy_allows()
        );
        let state =
            std::env::temp_dir().join(format!("entropy-terminal-policy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(state.join("profile-memory")).unwrap();
        let mut sandbox = sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off);
        sandbox.state_dir = Some(state.clone());
        assert!(!sandbox.terminal_policy_allows());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn the_specialist_restriction_fails_closed() {
        let state =
            std::env::temp_dir().join(format!("entropy-specialist-scope-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(state.join("profile-memory")).unwrap();
        let mut sandbox = sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off);
        sandbox.state_dir = Some(state.clone());
        sandbox.project = Some("plain".into());
        assert!(sandbox.specialist_restricted(), "no profile store");
        std::fs::write(state.join("profiles.db"), "not a database".repeat(100)).unwrap();
        assert_eq!(
            sandbox.restriction(),
            Some(super::Restriction::Unverified),
            "unreadable profile store"
        );
        assert_eq!(sandbox.effective().reason, Some("unverified"));
        assert!(!sandbox
            .settings
            .isolated_network_notice(sandbox.restriction())
            .contains("has specialist"));
        std::fs::remove_file(state.join("profiles.db")).unwrap();
        crate::profiles::ProfileStore::open(&state.join("profiles.db")).unwrap();
        assert!(!sandbox.specialist_restricted());
        assert!(sandbox.terminal_policy_allows());
        sandbox.project = None;
        assert!(sandbox.specialist_restricted(), "unknown project");
        assert!(!sandbox.terminal_policy_allows());
        // A terminal that decided for the host before the change must not
        // hand its state to a sandboxed command.
        let root = state.with_extension("root");
        std::fs::create_dir_all(&root).unwrap();
        let refused = sandbox.run_with_fds(&root, "true", &[""], &[], None, "target", None, &[2]);
        assert!(refused.is_err_and(|error| error.contains("setting changed")));
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(state).unwrap();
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
        // The same holds for the WSL2 opt-in: no key means the native
        // surface, on every platform.
        assert_eq!(legacy.wsl, None);
        assert_eq!(empty.wsl, None);
    }

    #[test]
    fn wsl_options_round_trip_and_stay_out_of_stored_settings_when_off() {
        let off = Policy::default();
        let text = serde_json::to_string(&off).unwrap();
        assert!(!text.contains("wsl"), "{text}");
        let on = Policy {
            wsl: Some(super::WslOptions {
                distro: Some("Ubuntu-24.04".to_string()),
            }),
            ..Default::default()
        };
        let text = serde_json::to_string(&on).unwrap();
        assert!(
            text.contains(r#""wsl":{"distro":"Ubuntu-24.04"}"#),
            "{text}"
        );
        let restored: Policy = serde_json::from_str(&text).unwrap();
        assert_eq!(restored, on);
        // An opt-in without a distro selection runs the default distro.
        let default_distro = Policy {
            wsl: Some(super::WslOptions { distro: None }),
            ..Default::default()
        };
        let text = serde_json::to_string(&default_distro).unwrap();
        assert!(text.contains(r#""wsl":{}"#), "{text}");
        let restored: Policy = serde_json::from_str(&text).unwrap();
        assert_eq!(restored, default_distro);
        // Unknown fields are still rejected.
        assert!(serde_json::from_str::<Policy>(r#"{"wsl":{"nope":true}}"#).is_err());
    }

    #[test]
    fn wsl_distro_names_are_validated_before_a_run_depends_on_them() {
        let ok = super::WslOptions {
            distro: Some("Ubuntu-24.04".to_string()),
        };
        assert!(ok.validate().is_ok());
        let none = super::WslOptions { distro: None };
        assert!(none.validate().is_ok());
        for distro in ["", "   ", "U\u{0007}buntu", &"x".repeat(101)] {
            let bad = super::WslOptions {
                distro: Some(distro.to_string()),
            };
            assert!(bad.validate().is_err(), "{distro:?} must be refused");
        }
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
        // Managed needs a confined worker too: sandbox.mode off cannot
        // enforce it, while an enforcing surface admits the run.
        let error = sandbox_with(WorkspaceMode::Managed, Mode::Off)
            .workspace_admission()
            .unwrap_err();
        assert!(error.contains("managed workspace policy"), "{error}");
        assert!(sandbox_with(WorkspaceMode::Managed, Mode::Required)
            .workspace_admission()
            .is_ok());
        assert!(sandbox_with(WorkspaceMode::Managed, Mode::BestEffort)
            .workspace_admission()
            .is_ok());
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

    fn managed_settings(rules: WorkspaceRules) -> ProjectSettings {
        let mut settings = ProjectSettings::default();
        settings.sandbox.workspace = WorkspaceMode::Managed;
        settings.sandbox.workspace_rules = rules;
        settings
    }

    #[test]
    fn workspace_rules_round_trip_and_reject_unknown_and_invalid_shapes() {
        let text = r#"{
            "read": ["src/**"],
            "write": [],
            "agents": {
                "scout": {
                    "read": [],
                    "write": ["src/kept.rs"],
                    "grants": [
                        {"source": "/srv/data", "target": "/mnt/data", "write": true}
                    ]
                }
            }
        }"#;
        let rules: WorkspaceRules = serde_json::from_str(text).unwrap();
        assert!(rules.validate().is_ok());
        let encoded = serde_json::to_string(&rules).unwrap();
        let decoded: WorkspaceRules = serde_json::from_str(&encoded).unwrap();
        assert_eq!(rules, decoded);
        // Unknown keys are rejected instead of silently ignored.
        assert!(serde_json::from_str::<WorkspaceRules>(r#"{"nope": []}"#).is_err());
        assert!(serde_json::from_str::<AgentWorkspaceRules>(r#"{"read": [], "nope": 1}"#).is_err());
        // A relative grant source is invalid.
        assert!(HostGrant {
            source: std::path::PathBuf::from("data"),
            target: std::path::PathBuf::from("/mnt/data"),
            write: false,
        }
        .validate()
        .is_err());
        assert!(HostGrant {
            source: std::path::PathBuf::from("/srv/data"),
            target: std::path::PathBuf::from("mnt/data"),
            write: false,
        }
        .validate()
        .is_err());
        // A .. component could hide a target inside the workspace.
        assert!(HostGrant {
            source: std::path::PathBuf::from("/srv/data"),
            target: std::path::PathBuf::from("/mnt/../workspace/data"),
            write: false,
        }
        .validate()
        .is_err());
        // An empty rules object is the default and never serialized into
        // stored settings.
        let empty = WorkspaceRules::default();
        assert!(empty.is_empty());
        let policy = Policy::default();
        assert!(!serde_json::to_string(&policy)
            .unwrap()
            .contains("workspace_rules"));
        let managed = Policy {
            workspace: WorkspaceMode::Managed,
            workspace_rules: rules,
            ..Default::default()
        };
        let text = serde_json::to_string(&managed).unwrap();
        assert!(text.contains("workspace_rules"), "{text}");
    }

    #[test]
    fn managed_without_allowlists_keeps_the_unnarrowed_baseline() {
        // Managed with no rules is the Folder baseline: whole workspace,
        // no narrowing. There is no access object to enforce.
        assert!(
            super::workspace_access(&managed_settings(WorkspaceRules::default()), None)
                .unwrap()
                .is_none()
        );
        // An agent section without allowlists does not narrow either.
        let rules = WorkspaceRules {
            agents: [(
                "scout".to_owned(),
                AgentWorkspaceRules {
                    grants: vec![HostGrant {
                        source: "/srv/data".into(),
                        target: "/mnt/data".into(),
                        write: false,
                    }],
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        assert!(
            super::workspace_access(&managed_settings(rules), Some("scout"))
                .unwrap()
                .is_none()
        );
        // Folder and trusted local never produce a narrowing object.
        let mut settings = managed_settings(WorkspaceRules {
            read: vec!["src/**".to_owned()],
            ..Default::default()
        });
        settings.sandbox.workspace = WorkspaceMode::Folder;
        assert!(super::workspace_access(&settings, None).unwrap().is_none());
    }

    #[test]
    fn managed_access_narrows_and_deny_wins_over_write_grants() {
        let rules = WorkspaceRules {
            read: vec!["src/**".to_owned()],
            write: vec!["src/kept.rs".to_owned()],
            ..Default::default()
        };
        let access = super::workspace_access(&managed_settings(rules), None)
            .unwrap()
            .expect("allowlists must produce an access object");
        assert!(access.can_read("src/kept.rs"));
        assert!(access.can_read("src/nested/deep.rs"));
        assert!(!access.can_read("outside.txt"));
        // The write allowlist narrows further: a readable path is not
        // writable unless the write allowlist matches too (deny wins).
        assert!(access.can_write("src/kept.rs"));
        assert!(!access.can_write("src/other.rs"));
        assert!(!access.can_write("outside.txt"));
        // A per-agent section narrows further and never broadens.
        let rules = WorkspaceRules {
            read: vec!["src/**".to_owned()],
            agents: [(
                "scout".to_owned(),
                AgentWorkspaceRules {
                    read: vec!["src/kept.rs".to_owned()],
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let access = super::workspace_access(&managed_settings(rules), Some("scout"))
            .unwrap()
            .expect("agent allowlists must produce an access object");
        assert!(access.can_read("src/kept.rs"));
        assert!(!access.can_read("src/other.rs"));
        // Without the agent identity the agent section does not apply.
        let access = super::workspace_access(
            &managed_settings(WorkspaceRules {
                read: vec!["src/**".to_owned()],
                agents: [(
                    "scout".to_owned(),
                    AgentWorkspaceRules {
                        read: vec!["src/kept.rs".to_owned()],
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            }),
            None,
        )
        .unwrap()
        .expect("project allowlists still narrow");
        assert!(access.can_read("src/other.rs"));
    }

    #[test]
    fn managed_grants_come_only_from_the_running_agents_section() {
        let rules = WorkspaceRules {
            agents: [(
                "scout".to_owned(),
                AgentWorkspaceRules {
                    grants: vec![HostGrant {
                        source: "/srv/data".into(),
                        target: "/mnt/data".into(),
                        write: false,
                    }],
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let settings = managed_settings(rules);
        assert_eq!(super::workspace_grants(&settings, Some("scout")).len(), 1);
        assert!(super::workspace_grants(&settings, Some("other")).is_empty());
        assert!(super::workspace_grants(&settings, None).is_empty());
    }

    #[test]
    fn the_narrowing_plan_masks_denied_paths_and_keeps_allowed_writes() {
        let repo = crate::fixture::DisposableRepo::new("sandbox-narrow-plan");
        repo.write("src/kept.rs", "kept\n");
        repo.write("src/hidden.rs", "hidden\n");
        repo.write("outside.txt", "outside\n");
        std::fs::create_dir_all(repo.path("empty-dir")).unwrap();
        let rules = WorkspaceRules {
            read: vec!["src/**".to_owned()],
            write: vec!["src/kept.rs".to_owned()],
            ..Default::default()
        };
        let access = super::workspace_access(&managed_settings(rules), None)
            .unwrap()
            .expect("allowlists must produce an access object");
        let root = repo.root.canonicalize().unwrap();
        let plan = super::narrow_workspace(&root, &access).unwrap();
        let relative = |path: &std::path::Path| {
            let rel = path.strip_prefix(&root).unwrap();
            if rel.as_os_str().is_empty() {
                std::path::PathBuf::from(".")
            } else {
                rel.to_path_buf()
            }
        };
        let describe = |op: &super::NarrowOp| match op {
            super::NarrowOp::Mask(path) => (format!("mask:{}", relative(path).display()), false),
            super::NarrowOp::Bind { path, write } => {
                (format!("bind:{}", relative(path).display()), *write)
            }
        };
        let ops: Vec<_> = plan.ops.iter().map(|op| describe(op)).collect();
        let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
        // The whole workspace is masked first; only the allowed entries are
        // re-bound inside it.
        assert_eq!(ops.first().unwrap().0, "mask:.", "ops: {names:?}");
        // Git metadata stays visible so the worker can commit.
        assert!(names.contains(&"bind:.git".to_owned()), "{names:?}");
        // The allowed directory is materialized, then masked again so only
        // its allowed entries survive.
        let src_bind = names.iter().position(|n| n == "bind:src").unwrap();
        let src_mask = names.iter().position(|n| n == "mask:src").unwrap();
        assert!(src_bind < src_mask, "{names:?}");
        // The denied files are never re-bound; the empty directory with no
        // readable file stays masked away.
        assert!(!names.contains(&"bind:outside.txt".to_owned()), "{names:?}");
        assert!(!names.contains(&"bind:empty-dir".to_owned()), "{names:?}");
        // The readable-but-write-denied file is re-bound read-only inside
        // the masked directory.
        assert!(
            names.contains(&"bind:src/hidden.rs".to_owned()),
            "{names:?}"
        );
        assert!(ops
            .iter()
            .all(|(name, write)| !write || name == "bind:src/kept.rs"));
        // Only the write-allowlisted file is bound read-write, and it is
        // the last decision for that directory.
        let writable = plan.writable();
        assert_eq!(
            writable.iter().map(|p| relative(p)).collect::<Vec<_>>(),
            vec![std::path::PathBuf::from("src/kept.rs")]
        );
        // A workspace with no narrowing produces no plan.
        let settings = managed_settings(WorkspaceRules::default());
        let access = super::workspace_access(&settings, None).unwrap();
        assert!(access.is_none());
    }

    /// A fixture whose top level holds only `.git` plus the caller's files,
    /// so no top-level entry is denied and the nested rules carry the test.
    fn nested_fixture(label: &str) -> crate::fixture::DisposableRepo {
        let repo = crate::fixture::DisposableRepo::new(label);
        for name in ["app.rs", "parser.rs", "config.rs"] {
            std::fs::remove_file(repo.path(name)).unwrap();
        }
        repo
    }

    fn describe_ops(plan: &super::NarrowedPaths, root: &std::path::Path) -> Vec<(String, bool)> {
        let relative = |path: &std::path::Path| {
            let rel = path.strip_prefix(root).unwrap();
            if rel.as_os_str().is_empty() {
                std::path::PathBuf::from(".")
            } else {
                rel.to_path_buf()
            }
        };
        plan.ops
            .iter()
            .map(|op| match op {
                super::NarrowOp::Mask(path) => {
                    (format!("mask:{}", relative(path).display()), false)
                }
                super::NarrowOp::Bind { path, write } => {
                    (format!("bind:{}", relative(path).display()), *write)
                }
            })
            .collect()
    }

    /// t_0646e16b: a writable carve-out inside a nested directory must be
    /// re-bound read-write even when no top-level entry is denied. The old
    /// early return skipped every writable re-bind below a clean level.
    #[test]
    fn nested_writes_are_rebound_without_a_top_level_denial() {
        let repo = nested_fixture("sandbox-nested-writes");
        repo.write("src/kept.rs", "kept\n");
        repo.write("src/hidden.rs", "hidden\n");
        let rules = WorkspaceRules {
            read: vec!["src/**".to_owned()],
            write: vec!["src/kept.rs".to_owned()],
            ..Default::default()
        };
        let access = super::workspace_access(&managed_settings(rules), None)
            .unwrap()
            .expect("allowlists must produce an access object");
        let root = repo.root.canonicalize().unwrap();
        let plan = super::narrow_workspace(&root, &access).unwrap();
        let ops = describe_ops(&plan, &root);
        let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
        // The clean top level is not masked; the dirty directory is bound,
        // masked again, and its allowed entries are re-bound inside it.
        assert!(!names.contains(&"mask:.".to_owned()), "{names:?}");
        let src_bind = names
            .iter()
            .position(|n| n == "bind:src")
            .expect("the dirty directory must be re-bound");
        let src_mask = names
            .iter()
            .position(|n| n == "mask:src")
            .expect("the dirty directory must be masked");
        assert!(src_bind < src_mask, "{names:?}");
        // The write-allowlisted file is re-bound read-write, the readable
        // one read-only.
        assert!(
            ops.iter()
                .any(|(name, write)| name == "bind:src/kept.rs" && *write),
            "{names:?}"
        );
        assert!(
            ops.iter()
                .any(|(name, write)| name == "bind:src/hidden.rs" && !*write),
            "{names:?}"
        );
        assert_eq!(
            plan.writable()
                .iter()
                .map(|p| p.strip_prefix(&root).unwrap().to_path_buf())
                .collect::<Vec<_>>(),
            vec![std::path::PathBuf::from("src/kept.rs")]
        );
    }

    /// t_0646e16b: nested read denials below a clean top level must still
    /// hide their files. The old early return skipped the recursion.
    #[test]
    fn nested_denials_are_enforced_without_a_top_level_denial() {
        let repo = nested_fixture("sandbox-nested-denials");
        repo.write("src/visible.rs", "visible\n");
        repo.write("src/secret.rs", "secret\n");
        repo.write("src/deep/x.rs", "deep\n");
        let rules = WorkspaceRules {
            read: vec!["src/visible.rs".to_owned(), "src/deep/**".to_owned()],
            // A write list that matches no readable file keeps every
            // readable file read-only, isolating the read-denial aspect.
            write: vec!["src/never.rs".to_owned()],
            ..Default::default()
        };
        let access = super::workspace_access(&managed_settings(rules), None)
            .unwrap()
            .expect("allowlists must produce an access object");
        let root = repo.root.canonicalize().unwrap();
        let plan = super::narrow_workspace(&root, &access).unwrap();
        let ops = describe_ops(&plan, &root);
        let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
        assert!(!names.contains(&"mask:.".to_owned()), "{names:?}");
        assert!(
            names.contains(&"bind:src/visible.rs".to_owned()),
            "{names:?}"
        );
        assert!(names.contains(&"bind:src/deep".to_owned()), "{names:?}");
        // The denied file is never re-bound inside the masked directory.
        assert!(
            !names.contains(&"bind:src/secret.rs".to_owned()),
            "{names:?}"
        );
        assert!(!names.contains(&"mask:src/deep".to_owned()), "{names:?}");
        assert!(plan.writable().is_empty());
    }

    /// t_0646e16b: a top-level write allowlist with no top-level denial
    /// still gets its read-write re-bind. The old early return dropped it.
    #[test]
    fn top_level_allowed_writes_are_rebound_without_a_denial() {
        let repo = nested_fixture("sandbox-top-write");
        repo.write("top.txt", "top\n");
        repo.write("notes/a.md", "notes\n");
        let rules = WorkspaceRules {
            read: vec!["top.txt".to_owned(), "notes/**".to_owned()],
            write: vec!["top.txt".to_owned()],
            ..Default::default()
        };
        let access = super::workspace_access(&managed_settings(rules), None)
            .unwrap()
            .expect("allowlists must produce an access object");
        let root = repo.root.canonicalize().unwrap();
        let plan = super::narrow_workspace(&root, &access).unwrap();
        let ops = describe_ops(&plan, &root);
        let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
        assert!(
            ops.iter()
                .any(|(name, write)| name == "bind:top.txt" && *write),
            "{names:?}"
        );
        assert_eq!(
            plan.writable()
                .iter()
                .map(|p| p.strip_prefix(&root).unwrap().to_path_buf())
                .collect::<Vec<_>>(),
            vec![std::path::PathBuf::from("top.txt")]
        );
        // Untouched clean entries stay visible through the read-only root.
        assert!(!names.contains(&"bind:notes".to_owned()), "{names:?}");
    }

    /// t_0646e16b: the resolved nested carve-outs reach the public
    /// confinement plan that `spawn` and the cache-reuse checks share.
    #[test]
    fn the_public_confinement_plan_carries_nested_write_carveouts() {
        let repo = nested_fixture("sandbox-admission-nested");
        repo.write("src/kept.rs", "kept\n");
        repo.write("src/hidden.rs", "hidden\n");
        let rules = WorkspaceRules {
            read: vec!["src/**".to_owned()],
            write: vec!["src/kept.rs".to_owned()],
            ..Default::default()
        };
        let mut sandbox = sandbox_with(WorkspaceMode::Managed, Mode::Required);
        sandbox.settings.sandbox.workspace_rules = rules;
        let root = repo.root.canonicalize().unwrap();
        let plan = match sandbox.admission(&root, "/bin/true", &[], &[]) {
            Ok(super::SpawnPlan::Confined(plan)) => plan,
            other => panic!("the confined fixture must confine the run: {other:?}"),
        };
        let kept = root.join("src/kept.rs");
        let hidden = root.join("src/hidden.rs");
        assert!(
            plan.writable.contains(&(kept.clone(), kept.clone())),
            "{:?}",
            plan.writable
        );
        // The readable-but-write-denied file stays on the read-only side.
        assert!(
            plan.readable.contains(&(hidden.clone(), hidden.clone())),
            "{:?}",
            plan.readable
        );
        assert!(!plan.writable.contains(&(hidden.clone(), hidden)));
    }

    /// t_e0e61d43: a planning or diagnostic invocation never writes. The
    /// writable carve-outs of a Managed policy downgrade to read-only for
    /// those invocations, exactly as the host grants do; ordinary runs keep
    /// their intended writable behavior.
    #[test]
    fn planning_and_read_only_invocations_downgrade_write_carveouts() {
        let repo = nested_fixture("sandbox-readonly-narrow");
        repo.write("src/kept.rs", "kept\n");
        repo.write("src/hidden.rs", "hidden\n");
        let rules = WorkspaceRules {
            read: vec!["src/**".to_owned()],
            write: vec!["src/kept.rs".to_owned()],
            ..Default::default()
        };
        let root = repo.root.canonicalize().unwrap();
        let kept = root.join("src/kept.rs");
        let check_mount = |_path: &std::path::Path| -> Result<(), String> { Ok(()) };

        // Outside planning the write carve-out stays writable.
        let mut sandbox = sandbox_with(WorkspaceMode::Managed, Mode::Required);
        sandbox.settings.sandbox.workspace_rules = rules.clone();
        let policy = sandbox.worker_policy(&root, &check_mount).unwrap();
        let writable: Vec<_> = policy
            .narrowing
            .as_ref()
            .unwrap()
            .writable()
            .into_iter()
            .map(|path| path.to_path_buf())
            .collect();
        assert_eq!(writable, vec![kept.clone()]);

        // A planning invocation downgrades the carve-out to read-only.
        sandbox.settings.plan_mode = true;
        let policy = sandbox.worker_policy(&root, &check_mount).unwrap();
        let narrowing = policy.narrowing.as_ref().unwrap();
        assert!(narrowing.writable().is_empty());
        let ops = describe_ops(narrowing, &root);
        assert!(
            ops.iter()
                .any(|(name, write)| name == "bind:src/kept.rs" && !*write),
            "{ops:?}"
        );

        // A read-only diagnostic invocation downgrades the same way.
        let mut diagnostics = sandbox_with(WorkspaceMode::Managed, Mode::Required);
        diagnostics.settings.sandbox.workspace_rules = rules;
        diagnostics.read_only = true;
        let policy = diagnostics.worker_policy(&root, &check_mount).unwrap();
        assert!(policy.narrowing.as_ref().unwrap().writable().is_empty());
    }

    /// t_e0e61d43: the public confinement plan of a read-only invocation
    /// keeps the writable carve-outs on the read-only side.
    #[test]
    fn a_read_only_invocation_keeps_write_carveouts_read_only_in_the_public_plan() {
        let repo = nested_fixture("sandbox-admission-readonly");
        repo.write("src/kept.rs", "kept\n");
        repo.write("src/hidden.rs", "hidden\n");
        let rules = WorkspaceRules {
            read: vec!["src/**".to_owned()],
            write: vec!["src/kept.rs".to_owned()],
            ..Default::default()
        };
        let mut sandbox = sandbox_with(WorkspaceMode::Managed, Mode::Required);
        sandbox.settings.sandbox.workspace_rules = rules;
        sandbox.read_only = true;
        let root = repo.root.canonicalize().unwrap();
        let plan = match sandbox.admission(&root, "/bin/true", &[], &[]) {
            Ok(super::SpawnPlan::Confined(plan)) => plan,
            other => panic!("the confined fixture must confine the run: {other:?}"),
        };
        let kept = root.join("src/kept.rs");
        assert!(
            !plan.writable.contains(&(kept.clone(), kept.clone())),
            "{:?}",
            plan.writable
        );
        assert!(
            plan.readable.contains(&(kept.clone(), kept)),
            "{:?}",
            plan.readable
        );
    }

    // ---- t_614: single-pass workspace walk equivalence and timing ----

    /// Deterministic generator for reproducible random trees.
    struct WalkRng(u64);

    impl WalkRng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn projection(ops: &[super::NarrowOp], root: &std::path::Path) -> Vec<(String, bool)> {
        let relative = |path: &std::path::Path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        ops.iter()
            .map(|op| match op {
                super::NarrowOp::Mask(path) => (format!("mask:{}", relative(path)), false),
                super::NarrowOp::Bind { path, write } => {
                    (format!("bind:{}", relative(path)), *write)
                }
            })
            .collect()
    }

    /// The pre-fusion walk, kept verbatim as the equivalence baseline and
    /// the RED timing reference: every directory level ran two separate
    /// recursive walks (`readable_subtree` plus `clean_subtree`), and each
    /// dirty level was walked again while its ops were emitted.
    mod naive_walk {
        use crate::sandbox::{NarrowOp, WorkspaceAccess};
        use std::path::{Path, PathBuf};

        pub fn narrow(root: &Path, access: &WorkspaceAccess) -> Result<Vec<NarrowOp>, String> {
            let mut ops = Vec::new();
            enforce_directory(root, access, "", &mut ops)?;
            Ok(ops)
        }

        fn enforce_directory(
            dir: &Path,
            access: &WorkspaceAccess,
            prefix: &str,
            ops: &mut Vec<NarrowOp>,
        ) -> Result<(), String> {
            let (allowed, denied) = classify_entries(dir, access, prefix)?;
            if denied {
                ops.push(NarrowOp::Mask(dir.to_path_buf()));
                return rebind_allowed(access, prefix, &allowed, ops);
            }
            let needed: Vec<_> = allowed
                .iter()
                .filter(|(_, write, dirty)| *write || *dirty)
                .cloned()
                .collect();
            if needed.is_empty() {
                return Ok(());
            }
            rebind_allowed(access, prefix, &needed, ops)
        }

        fn rebind_allowed(
            access: &WorkspaceAccess,
            prefix: &str,
            allowed: &[(PathBuf, bool, bool)],
            ops: &mut Vec<NarrowOp>,
        ) -> Result<(), String> {
            for (path, write, dirty) in allowed {
                ops.push(NarrowOp::Bind {
                    path: path.clone(),
                    write: *write,
                });
                if *dirty {
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("");
                    let child_prefix = format!("{prefix}{name}/");
                    ops.push(NarrowOp::Mask(path.clone()));
                    let (allowed, _denied) = classify_entries(path, access, &child_prefix)?;
                    rebind_allowed(access, &child_prefix, &allowed, ops)?;
                }
            }
            Ok(())
        }

        fn classify_entries(
            dir: &Path,
            access: &WorkspaceAccess,
            prefix: &str,
        ) -> Result<(Vec<(PathBuf, bool, bool)>, bool), String> {
            let entries = std::fs::read_dir(dir)
                .map_err(|err| format!("read workspace for the managed policy: {err}"))?;
            let mut allowed = Vec::new();
            let mut denied = false;
            for entry in entries {
                let entry = entry.map_err(|err| err.to_string())?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = entry.path();
                if name == ".git" {
                    allowed.push((path, false, false));
                    continue;
                }
                let relative = format!("{prefix}{name}");
                let kind = entry
                    .file_type()
                    .map_err(|err| format!("inspect {}: {err}", path.display()))?;
                if kind.is_dir() {
                    if !readable_subtree(&path, &format!("{relative}/"), access) {
                        denied = true;
                        continue;
                    }
                    let dirty = !clean_subtree(&path, &format!("{relative}/"), access);
                    allowed.push((path, false, dirty));
                    continue;
                }
                if access.can_read(&relative) {
                    // A link is never bound.
                    if !kind.is_symlink() {
                        allowed.push((path, access.can_write(&relative), false));
                    }
                } else {
                    denied = true;
                }
            }
            Ok((allowed, denied))
        }

        fn readable_subtree(dir: &Path, prefix: &str, access: &WorkspaceAccess) -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return false;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == ".git" {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    if readable_subtree(&entry.path(), &format!("{prefix}{name}/"), access) {
                        return true;
                    }
                    continue;
                }
                if access.can_read(&format!("{prefix}{name}")) {
                    return true;
                }
            }
            false
        }

        fn clean_subtree(dir: &Path, prefix: &str, access: &WorkspaceAccess) -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return true;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == ".git" {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    if !clean_subtree(&entry.path(), &format!("{prefix}{name}/"), access) {
                        return false;
                    }
                    continue;
                }
                let relative = format!("{prefix}{name}");
                if !access.can_read(&relative)
                    || (!kind.is_symlink() && access.can_write(&relative))
                {
                    return false;
                }
            }
            true
        }
    }

    fn access_for(rules: WorkspaceRules) -> super::WorkspaceAccess {
        super::workspace_access(&managed_settings(rules), None)
            .unwrap()
            .expect("a nonempty allowlist must produce an access object")
    }

    const RANDOM_DIR_NAMES: [&str; 4] = ["a", "b", "c", "x"];
    const RANDOM_FILE_NAMES: [&str; 4] = ["r0.rs", "r1.rs", "w.rs", "s.rs"];

    fn make_symlink(target: &str, link: &std::path::Path) {
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(target, link);
        #[cfg(not(unix))]
        let _ = (target, link);
    }

    fn grow_random_tree(dir: &std::path::Path, rng: &mut WalkRng, depth: u32) {
        let files = 1 + rng.below(4) as usize;
        for _ in 0..files {
            let name = RANDOM_FILE_NAMES[rng.below(RANDOM_FILE_NAMES.len() as u64) as usize];
            std::fs::write(dir.join(name), "x\n").unwrap();
        }
        if depth > 0 {
            let branches = rng.below(3) as usize;
            for _ in 0..branches {
                let name = RANDOM_DIR_NAMES[rng.below(RANDOM_DIR_NAMES.len() as u64) as usize];
                let child = dir.join(name);
                std::fs::create_dir_all(&child).unwrap();
                grow_random_tree(&child, rng, depth - 1);
            }
        }
        match rng.below(10) {
            0 => {
                // Git metadata stays controller-owned at every level.
                std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
                std::fs::write(dir.join(".git/index"), "x").unwrap();
            }
            1 => std::fs::create_dir_all(dir.join("empty")).unwrap(),
            2 => {
                make_symlink("r0.rs", &dir.join("link"));
            }
            3 => {
                // A symlink to a directory is classified by its path.
                make_symlink("a", &dir.join("dirlink"));
            }
            _ => {}
        }
    }

    /// Grow a tree of readable (`r*.rs`), writable (`w.rs`) and denied
    /// (`s.rs`) files so every directory ends up dirty and the recursion
    /// paths are exercised.
    fn grow_dirty_tree(dir: &std::path::Path, depth: u32) -> std::io::Result<()> {
        for index in 0..8 {
            std::fs::write(dir.join(format!("r{index}.rs")), "x\n")?;
        }
        std::fs::write(dir.join("w.rs"), "x\n")?;
        std::fs::write(dir.join("s.rs"), "x\n")?;
        if depth > 0 {
            for branch in 0..3 {
                let child = dir.join(format!("d{branch}"));
                std::fs::create_dir_all(&child)?;
                grow_dirty_tree(&child, depth - 1)?;
            }
        }
        Ok(())
    }

    fn median_walk(
        root: &std::path::Path,
        access: &super::WorkspaceAccess,
        reps: usize,
    ) -> std::time::Duration {
        let mut times: Vec<std::time::Duration> = (0..reps)
            .map(|_| {
                let start = std::time::Instant::now();
                super::narrow_workspace(root, access).unwrap();
                start.elapsed()
            })
            .collect();
        times.sort();
        times[reps / 2]
    }

    #[test]
    fn m614_single_pass_walk_matches_the_two_pass_reference() {
        let read_sets: &[&[&str]] = &[
            &["r*.rs", "w.rs"],
            &["r0.rs"],
            &["a/**", "x/**"],
            &["**/r*.rs", "**/w.rs"],
            &["**"],
        ];
        let write_sets: &[&[&str]] = &[&["w.rs"], &["r0.rs", "w.rs"], &["**"], &["s.rs"]];
        let mut rng = WalkRng(0x614);
        for case in 0..200 {
            let root =
                crate::types::scratch_root().join(format!("m614-equiv-{case}-{:#x}", rng.next()));
            std::fs::create_dir_all(&root).unwrap();
            grow_random_tree(&root, &mut rng, 3);
            let rules = WorkspaceRules {
                read: read_sets[rng.below(read_sets.len() as u64) as usize]
                    .iter()
                    .map(|pattern| (*pattern).to_owned())
                    .collect(),
                write: write_sets[rng.below(write_sets.len() as u64) as usize]
                    .iter()
                    .map(|pattern| (*pattern).to_owned())
                    .collect(),
                ..Default::default()
            };
            let access = access_for(rules);
            let root = root.canonicalize().unwrap();
            let expected = naive_walk::narrow(&root, &access).unwrap();
            let plan = super::narrow_workspace(&root, &access).unwrap();
            assert_eq!(
                projection(&plan.ops, &root),
                projection(&expected, &root),
                "case {case} diverged from the two-pass reference"
            );
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn m614_workspace_walk_timing_small_and_large() {
        let rules = WorkspaceRules {
            read: vec!["r*.rs".to_owned(), "w.rs".to_owned()],
            write: vec!["w.rs".to_owned()],
            ..Default::default()
        };
        let access = access_for(rules);
        let base =
            crate::types::scratch_root().join(format!("m614-timing-{:#x}", WalkRng(7).next()));
        let small = base.join("small");
        let large = base.join("large");
        std::fs::create_dir_all(&small).unwrap();
        std::fs::create_dir_all(&large).unwrap();
        grow_dirty_tree(&small, 1).unwrap();
        grow_dirty_tree(&large, 5).unwrap();
        let canonical = |path: &std::path::Path| path.canonicalize().unwrap();
        let (small, large) = (canonical(&small), canonical(&large));
        // Equivalence first: the plans must agree at both sizes.
        let expected_small = naive_walk::narrow(&small, &access).unwrap();
        let plan_small = super::narrow_workspace(&small, &access).unwrap();
        assert_eq!(
            projection(&plan_small.ops, &small),
            projection(&expected_small, &small)
        );
        let expected_large = naive_walk::narrow(&large, &access).unwrap();
        let plan_large = super::narrow_workspace(&large, &access).unwrap();
        assert_eq!(
            projection(&plan_large.ops, &large),
            projection(&expected_large, &large)
        );
        let reps = 3;
        let small_new = median_walk(&small, &access, reps);
        let large_new = median_walk(&large, &access, reps);
        let mut large_old_times: Vec<std::time::Duration> = (0..reps)
            .map(|_| {
                let start = std::time::Instant::now();
                naive_walk::narrow(&large, &access).unwrap();
                start.elapsed()
            })
            .collect();
        large_old_times.sort();
        let large_old = large_old_times[reps / 2];
        println!(
            "m614 walk median of {reps}: small single-pass {:?} ({} ops), large single-pass {:?} ({} ops), large two-pass reference {:?}",
            small_new,
            plan_small.ops.len(),
            large_new,
            plan_large.ops.len(),
            large_old
        );
        std::fs::remove_dir_all(&base).unwrap();
    }
}

/// Regression coverage for the private `web/node_modules` seed that trusted
/// linked worker commands receive before their workspace snapshot: a pinned
/// project, a linked worker worktree, and matching operator inputs.
#[cfg(all(test, target_os = "linux"))]
mod web_seed_tests {
    use super::{Mode, Sandbox};
    use crate::fixture::DisposableRepo;
    use crate::types::scratch_root;
    use std::os::unix::fs::{symlink, MetadataExt};
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    const MANIFEST: &str = "{\n  \"name\": \"web-app\",\n  \"private\": true\n}\n";
    const LOCK: &str = "{\n  \"lockfileVersion\": 3,\n  \"name\": \"web-app\"\n}\n";
    const DEPENDENCY: &str = "seeded dependency bytes\n";

    struct Fixture {
        /// Controller state and the pinned project: never read back, kept
        /// alive only for their drop cleanup. The worktree is what is seeded.
        _state: DisposableRepo,
        _project: DisposableRepo,
        inputs: DisposableRepo,
        worktree: PathBuf,
        sandbox: Sandbox,
    }

    impl Fixture {
        fn seed(&self) -> Result<(), String> {
            self.sandbox.seed_web_modules(&self.worktree)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.worktree).ok();
        }
    }

    fn fixture() -> Fixture {
        let state = DisposableRepo::new("web-seed-state");
        let project = DisposableRepo::new("web-seed-project");
        project.write("web/package.json", MANIFEST);
        project.write("web/package-lock.json", LOCK);
        project.git(&["add", "web"]);
        project.git(&["commit", "-q", "-m", "web manifests"]);
        let pinned = project.root.canonicalize().unwrap();
        state.write(
            "trusted-worktrees.json",
            &serde_json::json!({"trusted": pinned}).to_string(),
        );

        let inputs = DisposableRepo::new("web-seed-inputs");
        inputs.write("web/package.json", MANIFEST);
        inputs.write("web/package-lock.json", LOCK);
        inputs.write("web/node_modules/pkg/index.js", DEPENDENCY);
        std::fs::create_dir_all(inputs.path("web/node_modules/.bin")).unwrap();
        symlink("../pkg/index.js", inputs.path("web/node_modules/.bin/tool")).unwrap();

        let worktree = scratch_root().join(format!("web-seed-worker-{}", Uuid::new_v4()));
        let added = project.git(&[
            "worktree",
            "add",
            "--detach",
            worktree.to_str().unwrap(),
            "HEAD",
        ]);
        assert!(
            added.status.success(),
            "worktree add: {}",
            String::from_utf8_lossy(&added.stderr)
        );

        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.mode = Mode::Off;
        sandbox.state_dir = Some(state.root.clone());
        sandbox.trusted_checkout =
            crate::sandbox::trusted_checkout(&state.root, "trusted", &project.root);
        sandbox.verification_inputs = Some(inputs.root.clone());
        assert!(
            sandbox.trusted_checkout.is_some(),
            "the fixture must pin the project"
        );
        assert!(
            sandbox.trusted_worktree(&worktree),
            "fixture must be trusted"
        );
        Fixture {
            _state: state,
            _project: project,
            inputs,
            worktree,
            sandbox,
        }
    }

    #[test]
    fn confined_worker_gets_private_dependencies_without_host_execution() {
        let mut fixture = fixture();
        fixture.sandbox.settings.sandbox.mode = Mode::Required;
        fixture.inputs.write("target/debug/deps/fixture", "cached");
        let root = &fixture.worktree;
        assert!(!fixture.sandbox.trusted_worktree(root));
        fixture.sandbox.seed_target(root, "target").unwrap();
        fixture.seed().unwrap();
        let private = root.join("target/debug/deps/fixture");
        assert_eq!(std::fs::read_to_string(&private).unwrap(), "cached");
        std::fs::write(&private, "worker").unwrap();
        fixture.sandbox.seed_target(root, "target").unwrap();
        assert_eq!(std::fs::read_to_string(&private).unwrap(), "worker");
        assert_eq!(fixture.inputs.read("target/debug/deps/fixture"), "cached");
        assert!(root.join("web/node_modules/pkg/index.js").is_file());
        assert!(!fixture.sandbox.trusted_worktree(root));
        fixture.sandbox.seed_target(root, ".verify-target").unwrap();
        assert!(!root.join(".verify-target").exists());
    }

    #[test]
    fn seeds_a_private_copy_that_later_commands_reuse() {
        let fixture = fixture();
        fixture.seed().expect("seed");

        let copied = fixture.worktree.join("web/node_modules/pkg/index.js");
        let copied_meta = std::fs::symlink_metadata(&copied).unwrap();
        // A real private copy: a separate inode, never a hardlink to the seed.
        assert_eq!(copied_meta.nlink(), 1);
        assert_ne!(
            copied_meta.ino(),
            std::fs::symlink_metadata(fixture.inputs.path("web/node_modules/pkg/index.js"))
                .unwrap()
                .ino()
        );
        assert_eq!(std::fs::read(&copied).unwrap(), DEPENDENCY.as_bytes());

        // The .bin link is recreated as a link and never followed.
        let tool = fixture.worktree.join("web/node_modules/.bin/tool");
        let link = std::fs::symlink_metadata(&tool).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(&tool).unwrap(),
            Path::new("../pkg/index.js")
        );

        // The seed is untouched and no staging tree is left behind.
        assert_eq!(
            std::fs::read(fixture.inputs.path("web/node_modules/pkg/index.js")).unwrap(),
            DEPENDENCY.as_bytes()
        );
        let leftovers: Vec<String> = std::fs::read_dir(fixture.worktree.join("web"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".seed-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // A later command reuses the private copy: untouched, no error.
        let before = std::fs::symlink_metadata(&copied).unwrap();
        fixture.seed().expect("reuse");
        let after = std::fs::symlink_metadata(&copied).unwrap();
        assert_eq!(before.ino(), after.ino());
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    }

    #[test]
    fn never_seeds_an_untrusted_context() {
        let fixture = fixture();

        // A plain directory is not a trusted linked worktree.
        let plain = scratch_root().join(format!("web-seed-plain-{}", Uuid::new_v4()));
        std::fs::create_dir_all(plain.join("web")).unwrap();
        std::fs::write(plain.join("web/package.json"), MANIFEST).unwrap();
        std::fs::write(plain.join("web/package-lock.json"), LOCK).unwrap();
        assert!(fixture.sandbox.seed_web_modules(&plain).is_ok());
        assert!(!plain.join("web/node_modules").exists());
        std::fs::remove_dir_all(&plain).unwrap();

        // Without operator inputs there is nothing to seed from.
        let mut no_inputs = fixture.sandbox.clone();
        no_inputs.verification_inputs = None;
        assert!(no_inputs.seed_web_modules(&fixture.worktree).is_ok());
        assert!(!fixture.worktree.join("web/node_modules").exists());
    }

    #[test]
    fn never_seeds_when_a_manifest_does_not_match_the_inputs() {
        let fixture = fixture();
        let manifest = fixture.worktree.join("web/package.json");
        let lock = fixture.worktree.join("web/package-lock.json");

        // Drifted bytes: no seed and no write.
        std::fs::write(&manifest, format!("{MANIFEST}drift\n")).unwrap();
        assert!(fixture.seed().is_ok());
        assert!(!fixture.worktree.join("web/node_modules").exists());

        // A symlinked manifest is not a regular file: no traversal, no seed.
        std::fs::remove_file(&manifest).unwrap();
        symlink(fixture.inputs.path("web/package.json"), &manifest).unwrap();
        assert!(fixture.seed().is_ok());
        assert!(!fixture.worktree.join("web/node_modules").exists());

        // A missing lockfile cannot match: no seed.
        std::fs::remove_file(&manifest).unwrap();
        std::fs::write(&manifest, MANIFEST).unwrap();
        std::fs::remove_file(&lock).unwrap();
        assert!(fixture.seed().is_ok());
        assert!(!fixture.worktree.join("web/node_modules").exists());
    }

    #[test]
    fn never_seeds_through_a_symlinked_web_or_a_broken_seed() {
        let fixture = fixture();
        let web = fixture.worktree.join("web");

        // A symlinked web/ is never written through.
        let outside = scratch_root().join(format!("web-seed-outside-{}", Uuid::new_v4()));
        std::fs::create_dir_all(outside.join("web")).unwrap();
        std::fs::write(outside.join("web/package.json"), MANIFEST).unwrap();
        std::fs::write(outside.join("web/package-lock.json"), LOCK).unwrap();
        std::fs::remove_dir_all(&web).unwrap();
        symlink(&outside, &web).unwrap();
        assert!(fixture.seed().is_ok());
        assert!(!outside.join("node_modules").exists());
        assert!(!web.join("node_modules").exists());
        std::fs::remove_dir_all(&outside).unwrap();

        // Restore a real web/ and remove the seed directory entirely.
        std::fs::remove_file(&web).unwrap();
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("package.json"), MANIFEST).unwrap();
        std::fs::write(web.join("package-lock.json"), LOCK).unwrap();
        let seed = fixture.inputs.path("web/node_modules");
        std::fs::remove_dir_all(&seed).unwrap();
        assert!(fixture.seed().is_ok());
        assert!(!web.join("node_modules").exists());

        // A symlinked seed directory is refused rather than followed.
        let real = scratch_root().join(format!("web-seed-real-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&real).unwrap();
        symlink(&real, &seed).unwrap();
        let error = fixture.seed().unwrap_err();
        assert!(error.contains("not a directory"), "{error}");
        assert!(!web.join("node_modules").exists());
        std::fs::remove_dir_all(&real).unwrap();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod output_tests;

#[cfg(all(test, target_os = "linux"))]
mod narrow_link_tests;

#[cfg(all(test, target_os = "linux"))]
mod state_area_tests;
