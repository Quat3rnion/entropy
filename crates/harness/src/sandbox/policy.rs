use super::*;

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

pub(super) fn compile_pattern(pattern: &str) -> Result<crate::glob_pattern::GlobPattern, String> {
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

pub(super) fn allowed(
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
pub(super) struct Level {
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
pub(super) struct Entry {
    path: PathBuf,
    write: bool,
    dirty: bool,
    subtree: Option<Box<Level>>,
}

/// Classify one directory level and everything below it in one pass.
/// `prefix` is `dir`'s workspace-relative path with a trailing slash.
pub(super) fn classify(
    dir: &Path,
    prefix: &str,
    access: &WorkspaceAccess,
) -> Result<Level, String> {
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
pub(super) fn emit_level(dir: &Path, level: &Level, ops: &mut Vec<NarrowOp>) {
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
pub(super) fn emit_entries<'a>(entries: impl Iterator<Item = &'a Entry>, ops: &mut Vec<NarrowOp>) {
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
pub(super) const WSL_NOTICE: &str = "unconfined; network isolation is not enforced. This command ran without the sandbox in the WSL distribution, with network access. It can change real systems";

/// What the model reads after a command that ran without the sandbox.
pub(crate) const HOST_NOTICE: &str = "unconfined; network isolation is not enforced. This command ran on the host as the controller user, with network access. It can change real systems";
