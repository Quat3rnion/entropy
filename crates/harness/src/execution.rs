//! Managed child processes and workspace modes.
//!
//! Shared tree is the default. Broad writers either run in an isolated Git
//! worktree or in an exclusive window; confined writers may touch only their
//! claimed paths. This is the Linux isolation decision recorded in
//! docs/evidence/M1.4-isolation.md.

use crate::attribution::AttributionError;
use crate::types::{scratch_root, ClaimError, FileClaim, Revision};
use crate::workspace::Workspace;
use std::collections::HashMap;
use std::fmt;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use uuid::Uuid;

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
        let out = Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                &branch,
                root.to_str().unwrap(),
                base,
            ])
            .current_dir(main_repo)
            .output()
            .map_err(|e| ClaimError::Io(format!("git worktree: {e}")))?;
        if !out.status.success() {
            return Err(ClaimError::Io(format!(
                "git worktree add: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(Self {
            root,
            main_repo: main_repo.to_path_buf(),
            registered: true,
        })
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        if self.registered {
            let _ = Command::new("git")
                .args(["worktree", "remove", "--force", self.root.to_str().unwrap()])
                .current_dir(&self.main_repo)
                .output();
        }
        let _ = std::fs::remove_dir_all(&self.root);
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
    /// Mount the host read-only, except for allowed files claimed by this owner.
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

#[derive(Debug, Clone)]
pub struct ProcessOutcome {
    pub isolation: Isolation,
    pub exit_status: i32,
    pub stdout: String,
    pub stderr: String,
    pub applied_paths: Vec<String>,
    pub denied_paths: Vec<String>,
    pub revision: Revision,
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
        }
    }

    pub fn allow_path(mut self, path: &str) -> Self {
        self.allowed.push(path.to_string());
        self
    }

    pub(crate) fn with_secret_env(mut self, name: &str, value: String) -> Self {
        self.secret_env.insert(name.into(), value);
        self
    }

    pub(crate) fn redact_output(&self, output: &str) -> String {
        if self.secret_env.is_empty() {
            return output.to_string();
        }
        let mut values: Vec<_> = self.secret_env.values().collect();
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

    fn snapshot(root: &Path) -> Result<HashMap<String, Vec<u8>>, ClaimError> {
        let mut out = HashMap::new();
        let mut directories = vec![root.to_path_buf()];
        while let Some(dir) = directories.pop() {
            for entry in std::fs::read_dir(dir).map_err(|e| ClaimError::Io(e.to_string()))? {
                let entry = entry.map_err(|e| ClaimError::Io(e.to_string()))?;
                let name = entry.file_name();
                if name == ".git" || name == "target" {
                    continue;
                }
                let file_type = entry
                    .file_type()
                    .map_err(|e| ClaimError::Io(e.to_string()))?;
                let path = entry.path();
                if file_type.is_dir() {
                    directories.push(path);
                } else if file_type.is_file() && !name.to_string_lossy().ends_with(".db") {
                    let bytes = std::fs::read(&path)
                        .map_err(|e| ClaimError::Io(format!("snapshot {}: {e}", path.display())))?;
                    let relative = path.strip_prefix(root).expect("snapshot path under root");
                    out.insert(relative.to_string_lossy().into_owned(), bytes);
                }
            }
        }
        Ok(out)
    }

    fn changes(before: &HashMap<String, Vec<u8>>, after: &HashMap<String, Vec<u8>>) -> Vec<String> {
        let mut changed: Vec<String> = after
            .iter()
            .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
            .map(|(path, _)| path.clone())
            .chain(
                before
                    .keys()
                    .filter(|path| !after.contains_key(*path))
                    .cloned(),
            )
            .collect();
        changed.sort();
        changed
    }

    fn restore_removed(root: &Path, path: &str, original: &[u8]) -> Result<(), ClaimError> {
        let root = root
            .canonicalize()
            .map_err(|e| ClaimError::Io(format!("resolve workspace: {e}")))?;
        let file = root.join(path);
        let parent = file.parent().expect("snapshot path has a parent");
        if parent.canonicalize().ok().as_deref() != Some(parent) {
            return Err(ClaimError::Io(format!(
                "cannot restore {path}: parent changed"
            )));
        }
        // Refuse to follow a symlink or replace a new entry at this path.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(file)
            .and_then(|mut file| file.write_all(original))
            .map_err(|e| ClaimError::Io(format!("restore {path}: {e}")))
    }

    fn bubblewrap(
        &self,
        root: &Path,
        before: &HashMap<String, Vec<u8>>,
        program: &str,
        args: &[&str],
    ) -> Result<Output, ClaimError> {
        const BWRAP: &str = "/usr/bin/bwrap";
        std::fs::metadata(BWRAP)
            .map_err(|e| ClaimError::Io(format!("bwrap unavailable at {BWRAP}: {e}")))?;
        let root = root
            .canonicalize()
            .map_err(|e| ClaimError::Io(format!("resolve workspace: {e}")))?;
        let mut cmd = Command::new(BWRAP);
        cmd.args([
            "--die-with-parent",
            "--new-session",
            "--unshare-pid",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
        ])
        .arg("--chdir")
        .arg(&root);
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
            if file.as_os_str() != canonical.as_os_str()
                || !metadata.is_file()
                || metadata.nlink() != 1
            {
                return Err(ClaimError::Io(format!(
                    "bubblewrap: {path} must be a regular file without symlink or hardlink aliases"
                )));
            }
            cmd.arg("--bind").arg(&file).arg(&file);
        }
        cmd.arg("--")
            .arg(program)
            .args(args)
            .envs(&self.secret_env)
            .output()
            .map_err(|e| ClaimError::Io(format!("cannot start bwrap at {BWRAP}: {e}")))
    }

    fn invoke(
        &self,
        root: &Path,
        before: &HashMap<String, Vec<u8>>,
        program: &str,
        args: &[&str],
    ) -> Result<(i32, String, String), ClaimError> {
        let out = if self.isolation == Isolation::Bubblewrap {
            self.bubblewrap(root, before, program, args)?
        } else {
            Command::new(program)
                .args(args)
                .current_dir(root)
                .envs(&self.secret_env)
                .output()
                .map_err(|e| ClaimError::Io(format!("run {program}: {e}")))?
        };
        Ok((
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ))
    }

    /// Run the command, keeping only allowed changes and recording them as
    /// attributed deltas. Disallowed changes are restored to their exact
    /// pre-command bytes, so an unclaimed human edit is never discarded.
    pub fn run(&self, program: &str, args: &[&str]) -> Result<ProcessOutcome, AttributionError> {
        let guard = if self.isolation == Isolation::Exclusive {
            Some(
                EXCLUSIVE
                    .lock()
                    .map_err(|e| ClaimError::Io(format!("exclusive lock: {e}")))?,
            )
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

        let before = Self::snapshot(actual_root)?;
        let (exit_status, stdout, stderr) = self.invoke(actual_root, &before, program, args)?;
        let after = Self::snapshot(actual_root)?;
        let changed = Self::changes(&before, &after);

        let mut applied = Vec::new();
        let mut denied = Vec::new();
        for path in changed {
            if let Some(bytes) = after.get(&path).filter(|bytes| {
                self.allowed.contains(&path)
                    && !self.secret_env.values().any(|value| {
                        path.contains(value)
                            || bytes
                                .windows(value.len())
                                .any(|chunk| chunk == value.as_bytes())
                    })
            }) {
                let content = std::str::from_utf8(bytes)
                    .map_err(|e| ClaimError::Io(format!("read {path}: {e}")))?;
                // Rewind the shared file to its claimed base before recording,
                // so the delta is validated against the version the worker
                // actually started from.
                if let Some(original) = before.get(&path) {
                    std::fs::write(self.ws.root.join(&path), original)
                        .map_err(|e| ClaimError::Io(format!("rewind {path}: {e}")))?;
                }
                self.ws.edit(self.card_id, &path, self.owner, content)?;
                applied.push(path);
            } else {
                denied.push(path.clone());
                // In an isolated worktree the child's changes are dropped with
                // the guard; never overwrite the shared tree from a snapshot
                // that does not contain the maintainer's edit.
                if self.isolation != Isolation::IsolatedWorktree {
                    if let Some(original) = before.get(&path) {
                        if after.contains_key(&path) {
                            std::fs::write(self.ws.root.join(&path), original)
                                .map_err(|e| ClaimError::Io(format!("restore {path}: {e}")))?;
                        } else {
                            Self::restore_removed(&self.ws.root, &path, original)?;
                        }
                    } else {
                        std::fs::remove_file(self.ws.root.join(&path))
                            .map_err(|e| ClaimError::Io(format!("remove {path}: {e}")))?;
                    }
                }
            }
        }

        let revision = crate::types::file_revision(
            &self.ws.root,
            self.allowed.first().map(String::as_str).unwrap_or("app.rs"),
        )
        .unwrap_or_default();
        drop(guard);
        Ok(ProcessOutcome {
            isolation: self.isolation,
            exit_status,
            stdout: self.redact_output(&stdout),
            stderr: self.redact_output(&stderr),
            applied_paths: applied
                .into_iter()
                .map(|path| self.redact_output(&path))
                .collect(),
            denied_paths: denied
                .into_iter()
                .map(|path| self.redact_output(&path))
                .collect(),
            revision,
        })
    }
}

/// Claims held for a workspace, exposed for operator inspection.
pub fn claimed_paths(ws: &Workspace) -> Vec<FileClaim> {
    ws.claims()
}
