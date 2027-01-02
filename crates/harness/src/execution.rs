//! Managed child processes and workspace modes.
//!
//! Shared tree is the default. Broad writers either run in an isolated Git
//! worktree or in an exclusive window; confined writers may touch only their
//! claimed paths. This is the Linux isolation decision recorded in
//! docs/evidence/M1.4-isolation.md.

use crate::attribution::AttributionError;
use crate::sandbox::Sandbox;
use crate::types::{scratch_root, ClaimError, FileClaim, Revision};
use crate::workspace::Workspace;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use uuid::Uuid;

mod snapshot;
pub(crate) use snapshot::change_time_trusted;

/// The most paths the quarantine notice names.
const NOTICE_PATHS: usize = 50;

/// Whether metadata describes a regular file with no hardlink aliases.
/// The link count is a Unix-only check; Windows std cannot report it.
#[cfg(unix)]
fn regular_unaliased(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.is_file() && meta.nlink() == 1
}

/// Whether metadata describes a regular file (Windows has no link count).
#[cfg(not(unix))]
fn regular_unaliased(meta: &std::fs::Metadata) -> bool {
    meta.is_file()
}

/// How a workspace is laid out for a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceMode {
    SharedTree,
    CardWorktree { project: String, card: String },
}

impl Default for WorkspaceMode {
    fn default() -> Self {
        Self::SharedTree
    }
}

/// Guard that removes a Git worktree when it goes out of scope.
#[derive(Debug)]
pub struct WorktreeGuard {
    pub root: PathBuf,
    main_repo: PathBuf,
    registered: bool,
}

impl WorktreeGuard {
    pub(crate) fn detached(main_repo: &Path) -> Result<Self, String> {
        let root = scratch_root().join(format!("delegated-{}", Uuid::new_v4()));
        Self::detached_at(main_repo, root, "HEAD")
    }

    pub(crate) fn detached_at(main_repo: &Path, root: PathBuf, base: &str) -> Result<Self, String> {
        Self::detached_at_with(main_repo, root, base, false)
    }

    pub(crate) fn detached_at_local(
        main_repo: &Path,
        root: PathBuf,
        base: &str,
    ) -> Result<Self, String> {
        Self::detached_at_with(main_repo, root, base, true)
    }

    fn detached_at_with(
        main_repo: &Path,
        root: PathBuf,
        base: &str,
        local: bool,
    ) -> Result<Self, String> {
        add_worktree(
            main_repo,
            || {
                let mut command = checkout_git(main_repo).map_err(|e| e.to_string())?;
                if local {
                    local_git_checkout(&mut command);
                }
                Ok(command)
            },
            None,
            &root,
            base,
        )
        .map_err(|error| format!("Could not open a detached worktree: {error}"))?;
        Ok(Self {
            root,
            main_repo: main_repo.into(),
            registered: true,
        })
    }

    pub(crate) fn remove_detached(main_repo: &Path, root: &Path) {
        if root.exists() {
            drop(Self {
                root: root.into(),
                main_repo: main_repo.into(),
                registered: true,
            });
        }
    }

    pub(crate) fn retain(mut self) {
        self.root.clear();
    }

    /// Create a worktree at `base_branch` (default HEAD). The worktree gets
    /// its own branch `entropy/<card>` so commits there never move the base.
    pub fn create(
        main_repo: &Path,
        project: &str,
        card: &str,
        base_branch: Option<&str>,
    ) -> Result<Self, ClaimError> {
        let root = scratch_root().join(format!("wt-{project}-{card}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)
            .map_err(|e| ClaimError::Io(format!("create worktree dir: {e}")))?;
        let base = base_branch
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("HEAD");
        // The worktree branch derives from the card id, which the controller
        // generates; fall back to a random name if an unsafe char slips in.
        let unsafe_name = card.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '~' | '^' | ':' | '?' | '*' | '[' | '\\' | ';' | '&' | '|' | '$' | '`'
                )
        });
        let branch = if unsafe_name {
            format!("entropy/{}", Uuid::new_v4())
        } else {
            format!("entropy/{card}")
        };
        add_worktree(
            main_repo,
            || checkout_git(main_repo).map_err(|e| format!("git worktree configuration: {e}")),
            Some(&branch),
            &root,
            base,
        )
        .map_err(|error| ClaimError::Io(format!("git worktree add: {error}")))?;
        Ok(Self {
            root,
            main_repo: main_repo.to_path_buf(),
            registered: true,
        })
    }
}

/// Run one Git command that reads or changes the list of worktrees of `repo`.
/// Git has no lock for that list, so such a command fails when another one has
/// written only a part of an entry. The turn is one for each repository in this
/// process. `run` only runs Git: it must not take a turn or another lock.
pub(crate) fn worktree_turn<T>(repo: &Path, run: impl FnOnce() -> T) -> T {
    static TURNS: LazyLock<Mutex<HashMap<PathBuf, &'static Mutex<()>>>> =
        LazyLock::new(Default::default);
    let key = common_git_dir(repo);
    let turn: &Mutex<()> = TURNS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_insert_with(|| Box::leak(Box::default()));
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    run()
}

/// The Git directory that all worktrees of a repository share.
fn common_git_dir(repo: &Path) -> PathBuf {
    let found = controller_git()
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(repo)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            repo.join(String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']))
        });
    let found = found.as_deref().unwrap_or(repo);
    found.canonicalize().unwrap_or_else(|_| found.to_path_buf())
}

const ADD_TRIES: u64 = 10;

/// Add a worktree of `repo` at `path` and `base`, on the new `branch` or
/// detached. `git` gives a Git command with the checkout configuration. The turn
/// covers the checkout of the files too: Git removes a half-made worktree only
/// while its own `add` runs. The error is that of Git.
pub(crate) fn add_worktree(
    repo: &Path,
    git: impl Fn() -> Result<Command, String>,
    branch: Option<&str>,
    path: &Path,
    base: &str,
) -> Result<(), String> {
    let output = |command: &mut Command| command.output().map_err(|e| e.to_string());
    let resolve = |name: &str| -> Result<Option<String>, String> {
        let found = output(git()?.args(["rev-parse", "--verify", "--quiet", name]))?;
        Ok(found
            .status
            .success()
            .then(|| String::from_utf8_lossy(&found.stdout).trim().to_string()))
    };
    let reference = branch.map(|branch| format!("refs/heads/{branch}"));
    worktree_turn(repo, || {
        for attempt in 1..=ADD_TRIES {
            // Only a branch that this call makes can be removed again.
            let made = match &reference {
                Some(reference) if resolve(reference)?.is_none() => {
                    resolve(&format!("{base}^{{commit}}"))?.map(|tip| (reference, tip))
                }
                _ => None,
            };
            let mut command = git()?;
            command.args(["worktree", "add"]);
            match branch {
                Some(branch) => command.args(["-b", branch]),
                None => command.arg("--detach"),
            };
            let added = output(command.arg("--").arg(path).arg(base))?;
            if added.status.success() {
                return Ok(());
            }
            let error = String::from_utf8_lossy(&added.stderr).into_owned();
            // The half-written entry of another process. Git made the branch
            // before it read the list.
            if !(error.contains("failed to read") && error.contains("/commondir")) {
                return Err(error);
            }
            if let Some((reference, tip)) = made {
                output(git()?.args(["update-ref", "-d", reference, &tip]))?;
            }
            if attempt == ADD_TRIES {
                return Err(error);
            }
            std::thread::sleep(std::time::Duration::from_millis(20 * attempt));
        }
        unreachable!("the last attempt returns")
    })
}

/// Read actual local objects, never replacement history or lazy fetch.
pub(crate) fn local_git_objects(command: &mut Command) {
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "submodule.recurse=false",
        ]);
}

pub(crate) fn local_git_checkout(command: &mut Command) {
    local_git_objects(command);
    command.args([
        "-c",
        "core.sparseCheckout=false",
        "-c",
        "index.sparse=false",
    ]);
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        if self.root.as_os_str().is_empty() {
            return;
        }
        if self.registered {
            let _ = worktree_turn(&self.main_repo, || {
                controller_git()
                    .args(["worktree", "remove", "--force", "--"])
                    .arg(&self.root)
                    .current_dir(&self.main_repo)
                    .output()
            });
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Remove a directory that the controller owns. Symbolic links are removed,
/// never followed. A missing directory is not an error.
pub(crate) fn remove_private_dir(root: &Path) -> std::io::Result<()> {
    // Only a real directory: never the target of a link.
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return std::fs::remove_file(root),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    if std::fs::remove_dir_all(root).is_ok() {
        return Ok(());
    }
    // A test can leave read-only directories. Restore owner access and retry.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut directories = vec![root.to_path_buf()];
        while let Some(dir) = directories.pop() {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    directories.push(entry.path());
                }
            }
        }
    }
    match std::fs::remove_dir_all(root) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Removes the `target` directory of a card worktree when the attempt ends.
/// The worktree, its branch and its source files stay. Removal is best-effort.
pub(crate) struct CardBuildOutput(Option<PathBuf>);

impl CardBuildOutput {
    /// Arm only for a linked worktree that the controller recorded for this
    /// card (`recorded`) and that is not the enrolled project checkout.
    pub(crate) fn new(directory: &Path, recorded: Option<&str>, enrolled: &Path) -> Self {
        let owned = recorded.is_some_and(|path| Path::new(path) == directory)
            && directory
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("wt-"))
            && directory
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_dir())
            && directory
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file())
            && matches!(
                (directory.canonicalize(), enrolled.canonicalize()),
                (Ok(tree), Ok(project)) if tree != project
            );
        Self(owned.then(|| directory.to_path_buf()))
    }

    /// The run waits and resumes in this worktree: keep its build output.
    pub(crate) fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for CardBuildOutput {
    fn drop(&mut self) {
        let Some(worktree) = self.0.take() else {
            return;
        };
        let target = worktree.join("target");
        if !target.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return;
        }
        // A project can track files under this name. Those are source.
        let tracked = controller_git()
            .current_dir(&worktree)
            .args(["ls-files", "-z", "--", "target"])
            .output();
        let result = match tracked {
            Ok(out) if out.status.success() && out.stdout.is_empty() => {
                remove_private_dir(&target).map_err(|error| error.to_string())
            }
            Ok(out) if out.status.success() => return,
            Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = result {
            eprintln!(
                "Could not remove the card build output {}: {error}",
                target.display()
            );
        }
    }
}

/// How a child process is contained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// Shared tree; only claimed paths may change.
    Confined,
    /// Shared tree with a global exclusive window for a broad writer.
    Exclusive,
    /// Run in a separate worktree and apply only claimed paths back.
    IsolatedWorktree,
    /// Mount the workspace read-only, except for files claimed by this owner.
    Bubblewrap,
}

impl fmt::Display for Isolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Confined => "confined",
            Self::Exclusive => "exclusive",
            Self::IsolatedWorktree => "isolated-worktree",
            Self::Bubblewrap => "bubblewrap",
        };
        write!(f, "{name}")
    }
}

static EXCLUSIVE: Mutex<()> = Mutex::new(());

/// Controller-side Git operations must not run repository callbacks. Worker
/// Git tools run inside the sandbox; these commands provision or tear down
/// the filesystem that those tools will see.
pub(crate) fn controller_git() -> Command {
    use crate::platform::{Git, PlatformCapabilities};

    let mut command = if PlatformCapabilities::detect().git() == Git::Bundled {
        let mut cmd = Command::new(
            std::env::var_os("ENTROPY_ANDROID_GIT").unwrap_or_else(|| "/nonexistent/git".into()),
        );
        cmd.env_clear();
        if let Some(path) = std::env::var_os("ENTROPY_ANDROID_GIT_HOME") {
            let home = PathBuf::from(path);
            cmd.env("HOME", &home)
                .env("PATH", home.join("bin"))
                .env("GIT_EXEC_PATH", home.join("bin"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_ATTR_NOSYSTEM", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_CONFIG_COUNT", "0")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_ASKPASS", home.join("bin/git-askpass"))
                .env("GIT_SSL_CAINFO", home.join("ca.pem"))
                .env("GIT_TEMPLATE_DIR", home.join("empty"));
            cmd.arg("-c")
                .arg(format!("core.hooksPath={}", home.join("empty").display()));
        }
        cmd.args([
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.file.allow=always",
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.sslVerify=true",
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=30",
            "-c",
            "submodule.recurse=false",
            "-c",
            "core.symlinks=false",
            "-c",
            "core.quotePath=true",
            "-c",
            "credential.useHttpPath=true",
            "-c",
            "user.name=Entropy",
            "-c",
            "user.email=entropy@localhost",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ]);
        cmd
    } else {
        let mut cmd = Command::new("git");
        cmd.args(["-c", "core.hooksPath=/dev/null"]);
        cmd
    };
    command.args(["-c", "core.fsmonitor=false"]);
    command
}

pub(crate) fn checkout_git(root: &Path) -> std::io::Result<Command> {
    // Worktree checkout can invoke a configured filter for a tracked
    // .gitattributes entry even with all hooks disabled. Neutralize all
    // available drivers; later worker commands can use them in the sandbox.
    let filters = controller_git()
        .current_dir(root)
        .args([
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.",
        ])
        .output()?;
    if !filters.status.success() && filters.status.code() != Some(1) {
        return Err(std::io::Error::other(
            "could not inspect Git checkout filters",
        ));
    }
    let mut command = controller_git();
    let mut names = std::collections::BTreeSet::new();
    for key in filters
        .stdout
        .split(|byte| *byte == 0)
        .filter(|key| !key.is_empty())
    {
        let key = std::str::from_utf8(key).map_err(std::io::Error::other)?;
        if let Some((driver, _)) = key.rsplit_once('.') {
            names.insert(driver);
        }
    }
    for driver in names {
        for (key, value) in [
            ("process", ""),
            ("smudge", ""),
            ("clean", ""),
            ("required", "false"),
        ] {
            command.arg("-c").arg(format!("{driver}.{key}={value}"));
        }
    }
    command.current_dir(root);
    Ok(command)
}

#[derive(Debug, Clone)]
pub struct ProcessOutcome {
    pub isolation: Isolation,
    pub exit_status: i32,
    pub stdout: String,
    pub stderr: String,
    pub applied_paths: Vec<String>,
    pub denied_paths: Vec<String>,
    pub revision: Revision,
    pub unconfined: Option<String>,
    pub terminal_footer: String,
    /// Set when the resource guard authoritatively expired this command's
    /// hold: the permit's deadline was reached and the guard stopped the
    /// command. The permit decides, never the numeric exit status, because a
    /// command can exit 124 on its own and the `timeout` wrapper also exits
    /// 124. `Some(seconds)` reports the approximate seconds the command ran
    /// under its hold before the guard stopped it.
    pub resource_hold_expired: Option<u64>,
}

/// A child process whose writes are checked against the workspace claims.
pub struct ManagedProcess<'a> {
    pub ws: &'a Workspace,
    pub card_id: &'a str,
    pub owner: &'a str,
    pub allowed: Vec<String>,
    pub isolation: Isolation,
    /// Base branch for an isolated worktree; defaults to HEAD.
    pub worktree_base: Option<String>,
    secret_env: HashMap<String, String>,
    sandbox: Sandbox,
    budget: snapshot::Budget,
    cancellation: Option<&'a crate::subagents::Cancellation>,
    #[cfg(target_os = "linux")]
    terminal: Option<(
        &'a crate::terminal::Terminal,
        &'a str,
        u64,
        Option<&'a crate::workstation::Run>,
    )>,
    #[cfg(windows)]
    terminal: Option<(&'a crate::terminal::Terminal, &'a str, u64)>,
}

impl<'a> ManagedProcess<'a> {
    pub fn new(ws: &'a Workspace, card_id: &'a str, owner: &'a str) -> Self {
        Self {
            ws,
            card_id,
            owner,
            allowed: Vec::new(),
            isolation: Isolation::Confined,
            worktree_base: None,
            secret_env: HashMap::new(),
            sandbox: Sandbox::default(),
            budget: snapshot::Budget::default(),
            cancellation: None,
            #[cfg(target_os = "linux")]
            terminal: None,
            #[cfg(windows)]
            terminal: None,
        }
    }

    pub fn allow_path(mut self, path: &str) -> Self {
        self.allowed.push(path.to_string());
        self
    }

    pub(crate) fn with_cancellation(
        mut self,
        cancellation: Option<&'a crate::subagents::Cancellation>,
    ) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub(crate) fn with_secret_env(mut self, name: &str, value: String) -> Self {
        self.secret_env.insert(name.into(), value);
        self
    }

    pub(crate) fn with_sandbox(mut self, sandbox: Sandbox) -> Self {
        self.sandbox = sandbox;
        self
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn with_terminal(
        mut self,
        terminal: Option<&'a crate::terminal::Terminal>,
        command: &'a str,
        timeout: u64,
        workstation: Option<&'a crate::workstation::Run>,
    ) -> Self {
        self.terminal = terminal.map(|terminal| (terminal, command, timeout, workstation));
        self
    }

    /// Attach a terminal session on Windows, where the session runs inside a
    /// ConPTY pseudoconsole and carries no workstation overlay.
    #[cfg(windows)]
    pub(crate) fn with_terminal(
        mut self,
        terminal: Option<&'a crate::terminal::Terminal>,
        command: &'a str,
        timeout: u64,
    ) -> Self {
        self.terminal = terminal.map(|terminal| (terminal, command, timeout));
        self
    }

    pub(crate) fn redact_output(&self, output: &str) -> String {
        if self.secret_env.is_empty() {
            return output.to_string();
        }
        let mut values: Vec<_> = self
            .secret_env
            .values()
            .filter(|value| !value.is_empty())
            .collect();
        values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
        let mut output = output.to_string();
        for value in values {
            output = output.replace(value, "[REDACTED]");
        }
        crate::traces::TraceStore::redact(&output)
    }

    pub fn with_isolation(mut self, isolation: Isolation) -> Self {
        self.isolation = isolation;
        self
    }

    pub fn with_worktree_base(mut self, base: Option<String>) -> Self {
        self.worktree_base = base;
        self
    }

    fn writable_files(
        &self,
        root: &Path,
        before: &snapshot::Snapshot,
    ) -> Result<Vec<PathBuf>, ClaimError> {
        let root = root
            .canonicalize()
            .map_err(|e| ClaimError::Io(format!("resolve workspace: {e}")))?;
        let mut files = Vec::new();
        for path in &self.allowed {
            if !before.contains_key(path) {
                return Err(ClaimError::Io(format!(
                    "bubblewrap: {path} is not a regular workspace file in the snapshot"
                )));
            }
            let claim = self
                .ws
                .claim_state(path)?
                .ok_or_else(|| ClaimError::NotFound(path.clone()))?;
            if claim.owner != self.owner {
                return Err(ClaimError::Conflict {
                    path: path.clone(),
                    owner: claim.owner,
                });
            }
            let file = root.join(path);
            let canonical = file
                .canonicalize()
                .map_err(|e| ClaimError::Io(format!("resolve {path}: {e}")))?;
            let metadata = canonical
                .metadata()
                .map_err(|e| ClaimError::Io(format!("inspect {path}: {e}")))?;
            if file.as_os_str() != canonical.as_os_str() || !regular_unaliased(&metadata) {
                return Err(ClaimError::Io(format!(
                    "bubblewrap: {path} must be a regular file without symlink or hardlink aliases"
                )));
            }
            files.push(file);
        }
        Ok(files)
    }

    /// Settle one changed path: apply it when it is allowed, else rewind it.
    #[allow(clippy::too_many_arguments)]
    fn reconcile(
        &self,
        actual_root: &Path,
        path: &Path,
        before: Option<&snapshot::FileState>,
        after: Option<&snapshot::FileState>,
        quarantine: &mut snapshot::Quarantine,
        applied: &mut Vec<String>,
        denied: &mut Vec<String>,
    ) -> Result<(), AttributionError> {
        let shared = self.isolation != Isolation::IsolatedWorktree;
        let root = &self.ws.root;
        let name = path.to_string_lossy();
        let claimed = after.is_some()
            && self
                .allowed
                .iter()
                .any(|allowed| Path::new(allowed) == path);
        // Move the current content away before the rewind, so that a change
        // made after the second snapshot is kept too.
        let held = match before {
            Some(original) if shared => {
                let held = quarantine
                    .take(root, path)
                    .map_err(|error| quarantine.keep(path, original, error))?;
                quarantine.restore(root, path, original)?;
                held
            }
            _ => None,
        };
        let source = held.clone().unwrap_or_else(|| actual_root.join(path));
        let content = if claimed
            && std::fs::symlink_metadata(&source).is_ok_and(|meta| meta.is_file())
        {
            Some(std::fs::read(&source).map_err(|e| ClaimError::Io(format!("read {name}: {e}")))?)
        } else {
            None
        };
        // Only the content that the second snapshot saw can be applied.
        let content = content.filter(|bytes| {
            after.is_some_and(|state| state.matches(bytes))
                && !self
                    .secret_env
                    .values()
                    .filter(|value| !value.is_empty())
                    .any(|value| {
                        name.contains(value)
                            || bytes
                                .windows(value.len())
                                .any(|chunk| chunk == value.as_bytes())
                    })
        });
        match content {
            Some(bytes) => {
                let content = String::from_utf8(bytes)
                    .map_err(|e| ClaimError::Io(format!("read {name}: {e}")))?;
                self.ws
                    .apply_command_output(self.card_id, &name, self.owner, &content)?;
                if let Some(held) = held {
                    quarantine.discard(path, &held);
                }
                applied.push(name.into_owned());
            }
            None => {
                denied.push(name.into_owned());
                // In an isolated worktree the child's changes are dropped with
                // the guard; the shared tree is never rewritten.
                if shared && before.is_none() {
                    quarantine.take(root, path)?;
                }
            }
        }
        Ok(())
    }

    /// Run the command, keeping only allowed changes and recording them as
    /// attributed deltas. In a shared tree, disallowed changes are restored
    /// to their exact pre-command bytes. Another writer can have made such a
    /// change, so the replaced content is first moved to a private quarantine.
    pub fn run(&self, program: &str, args: &[&str]) -> Result<ProcessOutcome, AttributionError> {
        self.run_with_network_notice(program, args)
            .map(|(outcome, _)| outcome)
    }

    pub(crate) fn run_with_network_notice(
        &self,
        program: &str,
        args: &[&str],
    ) -> Result<(ProcessOutcome, &'static str), AttributionError> {
        let guard = if self.isolation == Isolation::Exclusive {
            Some(EXCLUSIVE.lock().unwrap_or_else(PoisonError::into_inner))
        } else {
            None
        };

        let run_root = if self.isolation == Isolation::IsolatedWorktree {
            Some(WorktreeGuard::create(
                &self.ws.root,
                "project",
                self.card_id,
                self.worktree_base.as_deref(),
            )?)
        } else {
            None
        };
        let actual_root = run_root
            .as_ref()
            .map(|g| g.root.as_path())
            .unwrap_or(&self.ws.root);

        self.sandbox
            .assert_root(actual_root)
            .map_err(ClaimError::Io)?;
        // Take the workspace snapshot only after the queue wait. An edit
        // made while the command waits is not a change made by this command.
        let sandbox = self
            .sandbox
            .prepare_command(program, args)
            .map_err(ClaimError::Io)?;
        sandbox
            .seed_target(actual_root, "target")
            .map_err(ClaimError::Io)?;
        sandbox
            .seed_web_modules(actual_root)
            .map_err(ClaimError::Io)?;
        // Only a command that can leave changes in the shared tree adds to the
        // quarantine. Name the project before the command can change `.git`.
        let project = snapshot::project_tag(&self.ws.root);
        if self.isolation != Isolation::IsolatedWorktree && !self.sandbox.read_only {
            snapshot::admit(self.sandbox.state_dir.as_deref(), &project)?;
        }
        // An isolated worktree is never rewound, so it needs no originals.
        let state = self.sandbox.state_dir.as_deref();
        let before = if self.isolation == Isolation::IsolatedWorktree {
            Arc::new(snapshot::take(actual_root, None, None)?)
        } else {
            snapshot::before(actual_root, state, self.budget)?
        };
        let writable_files = if self.isolation == Isolation::Bubblewrap {
            Some(self.writable_files(actual_root, &before)?)
        } else {
            None
        };
        let secrets = self
            .secret_env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        let execute = || {
            sandbox
                .run_interruptible(
                    actual_root,
                    program,
                    args,
                    &secrets,
                    writable_files.as_deref(),
                    "target",
                    self.cancellation,
                )
                .map(|output| (output, String::new()))
        };
        // The permit was granted inside prepare_command above; time the run so
        // an authoritative hold expiry can report how long the command actually
        // held the slot before the guard stopped it.
        let hold_started = std::time::Instant::now();
        #[cfg(target_os = "linux")]
        let (child, mut terminal_footer) =
            if let Some((terminal, command, timeout, workstation)) = self.terminal {
                terminal.run(
                    &sandbox,
                    actual_root,
                    command,
                    timeout,
                    &secrets,
                    writable_files.as_deref(),
                    workstation,
                    self.cancellation,
                )
            } else {
                execute()
            }
            .map_err(ClaimError::Io)?;
        #[cfg(windows)]
        let (child, mut terminal_footer) =
            if let Some((terminal, command, timeout)) = self.terminal {
                terminal.run(
                    &sandbox,
                    actual_root,
                    command,
                    timeout,
                    &secrets,
                    writable_files.as_deref(),
                    self.cancellation,
                )
            } else {
                execute()
            }
            .map_err(ClaimError::Io)?;
        #[cfg(not(any(target_os = "linux", windows)))]
        let (child, mut terminal_footer) = execute().map_err(ClaimError::Io)?;
        // Authoritative resource expiry: the permit decides, never the exit
        // status. A command can exit 124 on its own and the `timeout` wrapper
        // also exits 124, so neither number can establish a guard stop.
        let hold_seconds = hold_started.elapsed().as_secs();
        let resource_hold_expired = sandbox
            .resource_permit
            .as_ref()
            .is_some_and(|permit| permit.timed_out())
            .then_some(hold_seconds);
        let exit_status = child.output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&child.output.stdout);
        let stderr = String::from_utf8_lossy(&child.output.stderr);
        let mut quarantine = snapshot::Quarantine::new(state, &project);
        let shared = self.isolation != Isolation::IsolatedWorktree;
        let after = match std::fs::symlink_metadata(actual_root) {
            // A removed root has no files left: all of them are restored.
            Err(error) if shared && error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(actual_root)
                    .map_err(|e| ClaimError::Io(format!("restore the workspace: {e}")))
            }
            Ok(meta) if shared && !meta.is_dir() => Err(ClaimError::Io(
                "the command replaced the workspace directory".into(),
            )),
            _ => Ok(()),
        }
        .and_then(|()| snapshot::take(actual_root, None, Some(&before)));
        let after = match after {
            Ok(after) => after,
            Err(error) if shared => {
                let kept = before
                    .files()
                    .map(|(path, original)| {
                        quarantine.keep(path, original, ClaimError::Io("not rewound".into()))
                    })
                    .last();
                let kept = kept.map(|kept| format!(". {kept}")).unwrap_or_default();
                return Err(ClaimError::Io(format!(
                    "{error}. The earlier files are in {}{kept}",
                    quarantine.dir().display()
                ))
                .into());
            }
            Err(error) => return Err(error.into()),
        };

        let mut applied = Vec::new();
        let mut denied = Vec::new();
        let mut failures = Vec::new();
        for path in snapshot::changes(&before, &after) {
            if let Err(error) = self.reconcile(
                actual_root,
                &path,
                before.get(&path),
                after.get(&path),
                &mut quarantine,
                &mut applied,
                &mut denied,
            ) {
                failures.push(error);
            }
        }
        if shared {
            for path in snapshot::newly_linked(&before, &after) {
                let original = before.get(&path).expect("a linked path existed");
                if let Err(error) = quarantine.unshare(&self.ws.root, &path, original) {
                    failures.push(error.into());
                }
            }
        }
        applied.sort();
        denied.sort();
        quarantine.kept.sort();
        let kept = (!quarantine.kept.is_empty()).then(|| {
            let mut names = quarantine
                .kept
                .iter()
                .take(NOTICE_PATHS)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            if quarantine.kept.len() > NOTICE_PATHS {
                names.push_str(&format!(
                    " and {} more",
                    quarantine.kept.len() - NOTICE_PATHS
                ));
            }
            self.redact_output(&format!(
                "Entropy kept the replaced content of these paths in {} (removed after 30 days): \
                 {names}",
                quarantine.dir().display()
            ))
        });
        if quarantine.kept.is_empty() {
            quarantine.remove_empty();
        }
        if failures.len() == 1 && kept.is_none() {
            return Err(failures.remove(0));
        }
        if !failures.is_empty() {
            let mut message = failures
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            if let Some(kept) = &kept {
                message = format!("{message}. {kept}");
            }
            return Err(ClaimError::Io(message).into());
        }
        if let Some(kept) = &kept {
            terminal_footer.push_str(&format!("\n[{kept}]"));
        }

        let revision = crate::types::file_revision(
            &self.ws.root,
            self.allowed.first().map(String::as_str).unwrap_or("app.rs"),
        )
        .unwrap_or_default();
        drop(guard);
        if let Some(reason) = child.interrupted {
            let message = match &kept {
                Some(kept) => format!("{reason}. {kept}"),
                None => reason.into(),
            };
            return Err(ClaimError::Io(message).into());
        }
        let outcome = ProcessOutcome {
            isolation: self.isolation,
            exit_status,
            stdout: self.redact_output(stdout.as_ref()),
            stderr: self.redact_output(stderr.as_ref()),
            applied_paths: applied
                .into_iter()
                .map(|path| self.redact_output(&path))
                .collect(),
            denied_paths: denied
                .into_iter()
                .map(|path| self.redact_output(&path))
                .collect(),
            revision,
            unconfined: child.unconfined,
            terminal_footer,
            resource_hold_expired,
        };
        Ok((outcome, child.network_notice))
    }
}

/// Claims held for a workspace, exposed for operator inspection. 6.07: a
/// failed storage read is reported, never as an empty list.
pub fn claimed_paths(ws: &Workspace) -> Result<Vec<FileClaim>, ClaimError> {
    ws.claims()
}

/// Regression coverage for the trial 17 loss: a trusted linked worker must
/// see its private web dependency tree before the first managed command's
/// snapshot, keep it across commands, and never have it write back or be
/// deleted by the denial path.
#[cfg(all(test, target_os = "linux"))]
mod web_seed_tests {
    use super::{Isolation, ManagedProcess};
    use crate::fixture::DisposableRepo;
    use crate::sandbox::{Mode, Sandbox};
    use crate::types::scratch_root;
    use crate::workspace::Workspace;
    use std::os::unix::fs::{symlink, MetadataExt};
    use std::path::Path;
    use uuid::Uuid;

    const MANIFEST: &str = "{\n  \"name\": \"web-app\",\n  \"private\": true\n}\n";
    const LOCK: &str = "{\n  \"lockfileVersion\": 3,\n  \"name\": \"web-app\"\n}\n";
    const DEPENDENCY: &str = "seeded dependency bytes\n";

    #[test]
    fn a_trusted_worker_keeps_its_private_web_seed_across_commands() {
        let state = DisposableRepo::new("web-seed-run-state");
        let project = DisposableRepo::new("web-seed-run-project");
        project.write("web/package.json", MANIFEST);
        project.write("web/package-lock.json", LOCK);
        project.git(&["add", "web"]);
        project.git(&["commit", "-q", "-m", "web manifests"]);
        let pinned = project.root.canonicalize().unwrap();
        state.write(
            "trusted-worktrees.json",
            &serde_json::json!({"trusted": pinned}).to_string(),
        );
        let inputs = DisposableRepo::new("web-seed-run-inputs");
        inputs.write("web/package.json", MANIFEST);
        inputs.write("web/package-lock.json", LOCK);
        inputs.write("web/node_modules/pkg/index.js", DEPENDENCY);
        std::fs::create_dir_all(inputs.path("web/node_modules/.bin")).unwrap();
        symlink("../pkg/index.js", inputs.path("web/node_modules/.bin/tool")).unwrap();
        let worktree = scratch_root().join(format!("web-seed-run-worker-{}", Uuid::new_v4()));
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

        let ws = Workspace::new(worktree.clone());
        let first = ManagedProcess::new(&ws, "card", "owner")
            .with_sandbox(sandbox.clone())
            .with_isolation(Isolation::Confined)
            .run(
                "sh",
                &["-c", "set -e\ncat web/node_modules/pkg/index.js > /dev/null\nprintf tampered > web/node_modules/pkg/index.js\nprintf fresh > web/node_modules/pkg/extra.js\ntest -L web/node_modules/.bin/tool\n"],
            )
            .expect("run");

        assert_eq!(first.exit_status, 0, "{}", first.stderr);
        assert!(first.applied_paths.is_empty());
        // The seeded tree is visible to the command (it is part of the
        // snapshot baseline), the .bin link is invisible to it, and the
        // command's writes to the private copy are denied, not applied.
        assert_eq!(
            first.denied_paths,
            [
                "web/node_modules/pkg/extra.js",
                "web/node_modules/pkg/index.js"
            ]
        );
        let copied = worktree.join("web/node_modules/pkg/index.js");
        assert_eq!(std::fs::read(&copied).unwrap(), DEPENDENCY.as_bytes());
        assert!(!worktree.join("web/node_modules/pkg/extra.js").exists());
        let tool = worktree.join("web/node_modules/.bin/tool");
        let link = std::fs::symlink_metadata(&tool).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(&tool).unwrap(),
            Path::new("../pkg/index.js")
        );

        // The next managed command reuses the private copy without
        // rewriting it and without a single attributed change.
        let before = std::fs::symlink_metadata(&copied).unwrap();
        let second = ManagedProcess::new(&ws, "card", "owner")
            .with_sandbox(sandbox)
            .with_isolation(Isolation::Confined)
            .run(
                "sh",
                &[
                    "-c",
                    "test -f web/node_modules/pkg/index.js && test -L web/node_modules/.bin/tool",
                ],
            )
            .expect("run");
        assert_eq!(second.exit_status, 0, "{}", second.stderr);
        assert!(second.applied_paths.is_empty());
        assert!(second.denied_paths.is_empty());
        let after = std::fs::symlink_metadata(&copied).unwrap();
        assert_eq!(before.ino(), after.ino());
        std::fs::remove_dir_all(&worktree).ok();
    }
}

/// Regression coverage for authoritative resource-hold expiry: the permit
/// decides, never the numeric exit status. A command that exits 124 on its own
/// is an ordinary failure; a command the guard stops at its hold limit is an
/// authoritative expiry. This is the managed-shell counterpart of the verifier
/// rule that exit 124 alone cannot establish a guard timeout.
#[cfg(all(test, target_os = "linux"))]
mod hold_expiry_tests {
    use super::ManagedProcess;
    use crate::fixture::DisposableRepo;
    use crate::resource_guard::{Scope, Store};
    use crate::sandbox::{Mode, Sandbox};
    use crate::workspace::Workspace;
    use std::sync::Arc;

    /// An unconfined sandbox holding one explicit `build` ticket with a fixed
    /// hold limit, mirroring the verifier's hold-expiry fixture.
    fn hold_sandbox(hold: u64) -> Sandbox {
        let dir =
            crate::types::scratch_root().join(format!("hold-expiry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::open(&dir).unwrap());
        let scope = Scope::new(store, "fixture", None, None).explicit("build", false, Some(hold));
        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.mode = Mode::Off;
        sandbox.resources = Some(scope);
        sandbox
    }

    #[test]
    fn a_plain_exit_124_is_not_reported_as_an_expired_hold() {
        let repo = DisposableRepo::new("hold-expiry-plain");
        let ws = Workspace::new(repo.root.clone());
        // A roomy hold: the command ends on its own long before the limit.
        let outcome = ManagedProcess::new(&ws, "card", "owner")
            .with_sandbox(hold_sandbox(60))
            .run("sh", &["-c", "exit 124"])
            .expect("run");
        assert_eq!(outcome.exit_status, 124);
        assert!(
            outcome.resource_hold_expired.is_none(),
            "a command's own exit 124 must never be reported as a guard hold expiry"
        );
    }

    #[test]
    fn an_expired_resource_hold_is_reported_from_the_permit() {
        let repo = DisposableRepo::new("hold-expiry-real");
        let ws = Workspace::new(repo.root.clone());
        // The hold is 1s but the command would run 5s: the guard must stop it
        // and the permit, not the rewritten exit code, reports the expiry.
        let outcome = ManagedProcess::new(&ws, "card", "owner")
            .with_sandbox(hold_sandbox(1))
            .run("sh", &["-c", "sleep 5"])
            .expect("run");
        assert!(
            outcome.resource_hold_expired.is_some(),
            "an expired hold must be reported authoritatively from the permit"
        );
    }
}

#[cfg(test)]
mod quarantine_tests;
#[cfg(test)]
mod worktree_turn_tests;

#[cfg(test)]
mod budget_tests {
    use super::ManagedProcess;
    use crate::fixture::DisposableRepo;
    use crate::workspace::Workspace;

    #[test]
    fn a_workspace_over_the_budget_is_refused_before_the_command_runs() {
        let repo = DisposableRepo::new("snapshot-budget");
        let ws = Workspace::new(repo.root.clone());
        for (bytes, entries) in [(1, 1000), (1 << 30, 1)] {
            let mut process = ManagedProcess::new(&ws, "card", "owner");
            process.budget = super::snapshot::Budget { bytes, entries };
            let error = process
                .run("sh", &["-c", "printf ran > ran"])
                .expect_err("over budget");
            assert!(error.to_string().contains("too large"), "{error}");
            assert!(!repo.path("ran").exists());
        }
    }
}

#[cfg(all(test, unix))]
mod displaced_tests;

#[cfg(test)]
mod hardening_tests {
    use super::{Isolation, ManagedProcess, WorktreeGuard, EXCLUSIVE};
    use crate::fixture::DisposableRepo;
    use crate::workspace::Workspace;

    #[test]
    fn reconcile_ignores_empty_secret_env_without_panicking() {
        let repo = DisposableRepo::new("m1-4-empty-secret");
        let ws = Workspace::new(repo.root.clone());
        ws.claim("app.rs", "A").unwrap();

        let outcome = ManagedProcess::new(&ws, "card-A", "A")
            .allow_path("app.rs")
            .with_secret_env("EMPTY_SECRET", String::new())
            .run("sh", &["-c", "printf 'updated\\n' > app.rs"])
            .unwrap();

        assert_eq!(outcome.exit_status, 0, "{outcome:?}");
        assert!(
            outcome.applied_paths.contains(&"app.rs".to_string()),
            "{outcome:?}"
        );
        assert!(outcome.denied_paths.is_empty());
        assert_eq!(repo.read("app.rs"), "updated\n");
    }

    #[test]
    fn exclusive_isolation_recovers_from_poisoned_mutex() {
        let _ = std::panic::catch_unwind(|| {
            let _guard = EXCLUSIVE.lock().unwrap();
            panic!("poison exclusive mutex");
        });
        let repo = DisposableRepo::new("m1-4-poison-exclusive");
        let ws = Workspace::new(repo.root.clone());
        ws.claim("app.rs", "A").unwrap();

        let outcome = ManagedProcess::new(&ws, "card-A", "A")
            .allow_path("app.rs")
            .with_isolation(Isolation::Exclusive)
            .run("sh", &["-c", "printf 'recovered\\n' > app.rs"])
            .unwrap();

        assert_eq!(outcome.exit_status, 0);
        assert_eq!(repo.read("app.rs"), "recovered\n");
    }

    #[cfg(unix)]
    #[test]
    fn worktree_guard_drop_handles_non_utf8_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let repo = DisposableRepo::new("m1-4-non-utf8-wt");
        let prefix = format!("wt-nonutf8-{}-", uuid::Uuid::new_v4());
        let mut bytes = prefix.as_bytes().to_vec();
        bytes.push(0xff);
        let root = crate::types::scratch_root().join(OsStr::from_bytes(&bytes));
        let _ = std::fs::remove_dir_all(&root);
        let guard = WorktreeGuard::detached_at(&repo.root, root.clone(), "HEAD").unwrap();
        assert!(guard.root.join("app.rs").exists());
        drop(guard);
        assert!(!root.exists(), "non-UTF-8 worktree must be removed on drop");
        let list = repo.git(&["worktree", "list", "--porcelain"]);
        assert!(list.status.success());
        assert!(
            !list
                .stdout
                .windows(prefix.len())
                .any(|chunk| chunk == prefix.as_bytes()),
            "non-UTF-8 worktree must be unregistered from git"
        );
    }
}
