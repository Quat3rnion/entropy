//! Contained filesystem browsing for project files and directory pickers.
//!
//! Every requested path is canonicalized and checked against an allowed root
//! before it is read. Symlinks that escape the root are rejected, and file
//! reads are bounded and redacted for operator display.

use crate::traces::TraceStore;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FsKind {
    Directory,
    File,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub path: String,
    pub kind: FsKind,
    pub size: u64,
    pub modified: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    Escape(String),
    NotFound(String),
    Io(String),
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Escape(path) => write!(f, "path escapes the allowed root: {path}"),
            Self::NotFound(path) => write!(f, "path not found: {path}"),
            Self::Io(msg) => write!(f, "filesystem error: {msg}"),
        }
    }
}
impl std::error::Error for FsError {}

#[derive(Debug, Clone)]
pub struct FileExplorer {
    roots: Vec<PathBuf>,
    hidden: Option<PathBuf>,
}

impl FileExplorer {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots: roots
                .into_iter()
                .filter_map(|root| fs::canonicalize(root).ok())
                .collect(),
            hidden: None,
        }
    }

    pub(crate) fn hide(mut self, path: PathBuf) -> Self {
        self.hidden = fs::canonicalize(path).ok();
        self
    }

    /// Default picker roots: explicit configuration wins, otherwise the
    /// projects folder and the scratch area. Never the whole filesystem.
    pub fn default_roots() -> Vec<PathBuf> {
        let configured = std::env::var("ENTROPY_FS_ROOTS")
            .unwrap_or_default()
            .split(':')
            .filter(|part| !part.is_empty())
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        if !configured.is_empty() {
            return configured;
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/quaternion".to_string());
        vec![
            PathBuf::from(home).join("Projects"),
            PathBuf::from("/arboretum"),
        ]
    }

    fn contained(&self, root: &Path, target: &Path) -> Result<PathBuf, FsError> {
        let canonical_root =
            fs::canonicalize(root).map_err(|_| FsError::NotFound(root.display().to_string()))?;
        let canonical = fs::canonicalize(target)
            .map_err(|_| FsError::NotFound(target.display().to_string()))?;
        if !canonical.starts_with(&canonical_root)
            || self
                .hidden
                .as_ref()
                .is_some_and(|hidden| canonical.starts_with(hidden))
        {
            return Err(FsError::Escape(target.display().to_string()));
        }
        Ok(canonical)
    }

    fn entry(path: &Path, display: String) -> Result<FsEntry, FsError> {
        let meta = fs::symlink_metadata(path).map_err(|e| FsError::Io(e.to_string()))?;
        let kind = if meta.file_type().is_symlink() {
            FsKind::Symlink
        } else if meta.is_dir() {
            FsKind::Directory
        } else {
            FsKind::File
        };
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| DateTime::from_timestamp(duration.as_secs() as i64, 0))
            .flatten();
        Ok(FsEntry {
            name: path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| display.clone()),
            path: display,
            kind,
            size: meta.len(),
            modified,
        })
    }

    fn list_dir(
        &self,
        dir: &Path,
        display_of: impl Fn(&Path) -> String,
    ) -> Result<Vec<FsEntry>, FsError> {
        let mut entries = Vec::new();
        let read = fs::read_dir(dir).map_err(|e| FsError::Io(e.to_string()))?;
        for item in read {
            let item = item.map_err(|e| FsError::Io(e.to_string()))?;
            let name = item.file_name().to_string_lossy().to_string();
            if name.starts_with('.')
                || name == "target"
                || name == "node_modules"
                || self
                    .hidden
                    .as_ref()
                    .is_some_and(|hidden| item.path() == *hidden)
            {
                continue;
            }
            match Self::entry(&item.path(), display_of(&item.path())) {
                Ok(entry) => entries.push(entry),
                Err(_) => continue,
            }
        }
        entries.sort_by(|a, b| {
            let a_dir = a.kind == FsKind::Directory;
            let b_dir = b.kind == FsKind::Directory;
            b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    /// Browse files under a project's enrolled directory. `rel` is a
    /// project-relative path and may be empty for the root.
    pub fn list_project(&self, root: &Path, rel: &str) -> Result<Vec<FsEntry>, FsError> {
        if rel.contains("\0") || rel.split('/').any(|part| part == "..") {
            return Err(FsError::Escape(rel.to_string()));
        }
        let target = self.contained(root, &root.join(rel))?;
        self.list_dir(&target, |path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .to_string()
        })
    }

    /// Browse directories inside one of the allowed picker roots.
    pub fn browse(&self, absolute: &str) -> Result<Vec<FsEntry>, FsError> {
        let target = self.browse_path(absolute)?;
        self.list_dir(&target, |path| path.to_string_lossy().to_string())
    }

    pub(crate) fn browse_path(&self, absolute: &str) -> Result<PathBuf, FsError> {
        let candidate = PathBuf::from(absolute);
        let root = self
            .roots
            .iter()
            .find(|root| candidate.starts_with(root))
            .ok_or_else(|| FsError::Escape(absolute.to_string()))?;
        let target = self.contained(root, &candidate)?;
        if !target.starts_with(root) {
            return Err(FsError::Escape(absolute.to_string()));
        }
        Ok(target)
    }

    pub fn roots(&self) -> Vec<String> {
        self.roots
            .iter()
            .map(|root| root.to_string_lossy().to_string())
            .collect()
    }

    /// Bounded, redacted preview of a project file.
    pub fn read_project(
        &self,
        root: &Path,
        rel: &str,
        max_bytes: usize,
    ) -> Result<(String, bool), FsError> {
        if rel.contains("\0") || rel.split('/').any(|part| part == "..") {
            return Err(FsError::Escape(rel.to_string()));
        }
        let target = self.contained(root, &root.join(rel))?;
        if !target.is_file() {
            return Err(FsError::NotFound(rel.to_string()));
        }
        let bytes = fs::read(&target).map_err(|e| FsError::Io(e.to_string()))?;
        let truncated = bytes.len() > max_bytes;
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(max_bytes)]).to_string();
        Ok((TraceStore::redact(&text), truncated))
    }
}
