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
use std::path::{Path, PathBuf};
use std::process::Command;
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
    pub fn create(main_repo: &Path, project: &str, card: &str) -> Result<Self, ClaimError> {
        let root = scratch_root().join(format!("wt-{project}-{card}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)
            .map_err(|e| ClaimError::Io(format!("create worktree dir: {e}")))?;
        let out = Command::new("git")
            .args([
                "worktree",
                "add",
                "--detach",
                root.to_str().unwrap(),
                "HEAD",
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
}

impl fmt::Display for Isolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Confined => "confined",
            Self::Exclusive => "exclusive",
            Self::IsolatedWorktree => "isolated-worktree",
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
}

impl<'a> ManagedProcess<'a> {
    pub fn new(ws: &'a Workspace, card_id: &'a str, owner: &'a str) -> Self {
        Self {
            ws,
            card_id,
            owner,
            allowed: Vec::new(),
            isolation: Isolation::Confined,
        }
    }

    pub fn allow_path(mut self, path: &str) -> Self {
        self.allowed.push(path.to_string());
        self
    }

    pub fn with_isolation(mut self, isolation: Isolation) -> Self {
        self.isolation = isolation;
        self
    }

    fn snapshot(root: &Path) -> Result<HashMap<String, Vec<u8>>, ClaimError> {
        let mut out = HashMap::new();
        for entry in std::fs::read_dir(root).map_err(|e| ClaimError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| ClaimError::Io(e.to_string()))?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".git" || !entry.path().is_file() {
                continue;
            }
            let bytes = std::fs::read(entry.path())
                .map_err(|e| ClaimError::Io(format!("snapshot {name}: {e}")))?;
            out.insert(name, bytes);
        }
        Ok(out)
    }

    fn changes(before: &HashMap<String, Vec<u8>>, root: &Path) -> Result<Vec<String>, ClaimError> {
        let after = Self::snapshot(root)?;
        let mut changed: Vec<String> = after
            .iter()
            .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
            .map(|(path, _)| path.clone())
            .collect();
        changed.sort();
        Ok(changed)
    }

    fn invoke(
        root: &Path,
        program: &str,
        args: &[&str],
    ) -> Result<(i32, String, String), ClaimError> {
        let out = Command::new(program)
            .args(args)
            .current_dir(root)
            .output()
            .map_err(|e| ClaimError::Io(format!("run {program}: {e}")))?;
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
            )?)
        } else {
            None
        };
        let actual_root = run_root
            .as_ref()
            .map(|g| g.root.as_path())
            .unwrap_or(&self.ws.root);

        let before = Self::snapshot(actual_root)?;
        let (exit_status, stdout, stderr) = Self::invoke(actual_root, program, args)?;
        let changed = Self::changes(&before, actual_root)?;

        let mut applied = Vec::new();
        let mut denied = Vec::new();
        for path in changed {
            if self.allowed.contains(&path) {
                // Rewind the shared file to its claimed base before recording,
                // so the delta is validated against the version the worker
                // actually started from.
                if let Some(original) = before.get(&path) {
                    std::fs::write(self.ws.root.join(&path), original)
                        .map_err(|e| ClaimError::Io(format!("rewind {path}: {e}")))?;
                }
                let content = std::fs::read_to_string(actual_root.join(&path))
                    .map_err(|e| ClaimError::Io(format!("read {path}: {e}")))?;
                self.ws.edit(self.card_id, &path, self.owner, &content)?;
                applied.push(path);
            } else {
                denied.push(path.clone());
                // In an isolated worktree the child's changes are dropped with
                // the guard; never overwrite the shared tree from a snapshot
                // that does not contain the maintainer's edit.
                if self.isolation != Isolation::IsolatedWorktree {
                    if let Some(original) = before.get(&path) {
                        std::fs::write(self.ws.root.join(&path), original)
                            .map_err(|e| ClaimError::Io(format!("restore {path}: {e}")))?;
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
            stdout,
            stderr,
            applied_paths: applied,
            denied_paths: denied,
            revision,
        })
    }
}

/// Claims held for a workspace, exposed for operator inspection.
pub fn claimed_paths(ws: &Workspace) -> Vec<FileClaim> {
    ws.claims()
}
