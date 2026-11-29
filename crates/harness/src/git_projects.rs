//! Project directories and SSHGit enrollment.
//!
//! Clone URLs are validated before a Git process starts, and Git is invoked
//! with argument vectors rather than a shell. Credentials stay with SSH; the
//! harness never stores a token or password in a project record.

use crate::board::{Board, BoardError, Project};
use crate::types::scratch_root;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitProjectError {
    InvalidUrl(String),
    InvalidDirectory(String),
    Git(String),
}

impl std::fmt::Display for GitProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid SSH URL: {msg}"),
            Self::InvalidDirectory(msg) => write!(f, "invalid directory: {msg}"),
            Self::Git(msg) => write!(f, "git failed: {msg}"),
        }
    }
}
impl std::error::Error for GitProjectError {}

/// Accept scp-style `git@host:path` and `ssh://host/path` only. Reject shell
/// metacharacters and embedded passwords before Git sees the URL.
pub fn validate_ssh_url(url: &str) -> Result<(), GitProjectError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(GitProjectError::InvalidUrl("empty".to_string()));
    }
    let scp = url.starts_with("git@") && url.contains(':');
    let scheme = url.starts_with("ssh://") && url.len() > "ssh://".len();
    if !scp && !scheme {
        return Err(GitProjectError::InvalidUrl(
            "expected git@host:path or ssh://host/path".to_string(),
        ));
    }
    let forbidden = [
        ' ', '\t', '\n', '\r', ';', '|', '&', '$', '`', '\'', '"', '\\',
    ];
    if url.chars().any(|c| forbidden.contains(&c)) {
        return Err(GitProjectError::InvalidUrl(
            "contains whitespace or shell metacharacters".to_string(),
        ));
    }
    if let Some((userinfo, _)) = url.split_once('@') {
        let userinfo = userinfo.rsplit("//").next().unwrap_or(userinfo);
        if userinfo.contains(':') {
            return Err(GitProjectError::InvalidUrl(
                "embedded credentials are not allowed".to_string(),
            ));
        }
    }
    Ok(())
}

fn run_git(args: &[&str], dir: Option<&Path>) -> Result<String, GitProjectError> {
    let mut command = Command::new("git");
    command.args(args);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let out = command
        .output()
        .map_err(|e| GitProjectError::Git(e.to_string()))?;
    if !out.status.success() {
        return Err(GitProjectError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn default_branch(root: &Path) -> Option<String> {
    run_git(&["symbolic-ref", "--quiet", "--short", "HEAD"], Some(root))
        .ok()
        .filter(|branch| !branch.is_empty())
}

/// Enroll an existing local checkout as the project's working directory.
pub fn locate(board: &Board, id: &str, directory: &str) -> Result<Project, GitProjectError> {
    let path = PathBuf::from(directory);
    if !path.is_dir() {
        return Err(GitProjectError::InvalidDirectory(
            "directory does not exist".to_string(),
        ));
    }
    let head = run_git(&["rev-parse", "--git-dir"], Some(&path))?;
    if head.is_empty() {
        return Err(GitProjectError::InvalidDirectory(
            "not a Git checkout".to_string(),
        ));
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| GitProjectError::InvalidDirectory(e.to_string()))?;
    board
        .set_project_location(
            id,
            canonical.to_string_lossy().as_ref(),
            None,
            default_branch(&canonical).as_deref(),
        )
        .map_err(|err: BoardError| GitProjectError::Git(err.to_string()))
}

/// Clone an SSH remote into managed scratch space and bind it to a new project.
pub fn clone(board: &Board, name: &str, url: &str) -> Result<Project, GitProjectError> {
    validate_ssh_url(url)?;
    if name.trim().is_empty() {
        return Err(GitProjectError::InvalidDirectory(
            "empty project name".to_string(),
        ));
    }
    let project = board
        .create_project(name)
        .map_err(|err| GitProjectError::Git(err.to_string()))?;
    let root = scratch_root().join("projects").join(&project.id);
    std::fs::create_dir_all(root.parent().unwrap())
        .map_err(|e| GitProjectError::Git(e.to_string()))?;
    let target = root.to_string_lossy().to_string();
    if let Err(err) = run_git(&["clone", "--depth", "1", url, &target], None) {
        let _ = std::fs::remove_dir_all(&root);
        let _ = board.delete_project(&project.id);
        return Err(err);
    }
    let branch = default_branch(&root);
    board
        .set_project_location(&project.id, &target, Some(url.trim()), branch.as_deref())
        .map_err(|err| GitProjectError::Git(err.to_string()))
}
