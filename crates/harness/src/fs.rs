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
    /// The file changed after the caller validated it, so the replace was
    /// refused. Callers map this to a conflict response.
    Conflict(String),
    Io(String),
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Escape(path) => write!(f, "path escapes the allowed root: {path}"),
            Self::NotFound(path) => write!(f, "path not found: {path}"),
            Self::Conflict(path) => {
                write!(f, "file changed before the save could be applied: {path}")
            }
            Self::Io(msg) => write!(f, "filesystem error: {msg}"),
        }
    }
}
impl std::error::Error for FsError {}

#[derive(Debug, Clone)]
pub struct FileExplorer {
    roots: Vec<PathBuf>,
    hidden: Option<PathBuf>,
    /// Serializes editable saves so a version recheck and its replace cannot
    /// interleave with another save on the same file.
    saves: std::sync::Arc<std::sync::Mutex<()>>,
}

impl FileExplorer {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots: roots
                .into_iter()
                .filter_map(|root| fs::canonicalize(root).ok())
                .collect(),
            hidden: None,
            saves: std::sync::Arc::new(std::sync::Mutex::new(())),
        }
    }

    pub(crate) fn hide(mut self, path: PathBuf) -> Self {
        self.hidden = fs::canonicalize(path).ok();
        self
    }

    /// Default picker roots: explicit configuration wins, otherwise the
    /// projects folder of the account. Never the whole filesystem.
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
        std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join("Projects"))
            .into_iter()
            .collect()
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
        let canonical_root =
            fs::canonicalize(root).map_err(|_| FsError::NotFound(root.display().to_string()))?;
        let target = self.contained(&canonical_root, &root.join(rel))?;
        self.list_dir(&target, |path| {
            path.strip_prefix(&canonical_root)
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
        use std::io::Read;
        let file = fs::File::open(&target).map_err(|e| FsError::Io(e.to_string()))?;
        let mut bytes = Vec::new();
        file.take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| FsError::Io(e.to_string()))?;
        let truncated = bytes.len() > max_bytes;
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(max_bytes)]).to_string();
        Ok((TraceStore::redact(&text), truncated))
    }

    /// Resolve a project-relative path for full-text editing. Traversal,
    /// symlink components (anywhere in the path), missing or non-regular
    /// targets are refused; only a real file directly inside the root
    /// remains.
    pub(crate) fn editable_target(&self, root: &Path, rel: &str) -> Result<PathBuf, FsError> {
        if rel.is_empty()
            || rel.contains('\0')
            // Platform-hostile spellings: absolute paths, Windows separators
            // and drive/ADS colons never name a file inside the root.
            || rel.starts_with('/')
            || rel.contains('\\')
            || rel.contains(':')
            || rel
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == ".." || part == ".git")
        {
            return Err(FsError::Escape(rel.to_string()));
        }
        let candidate = root.join(rel);
        let canonical_root =
            fs::canonicalize(root).map_err(|_| FsError::NotFound(root.display().to_string()))?;
        let target =
            fs::canonicalize(&candidate).map_err(|_| FsError::NotFound(rel.to_string()))?;
        // Any symlink component makes the canonical path differ from the
        // lexical join, so this rejects symlinked parents and the target.
        if target != canonical_root.join(rel) {
            return Err(FsError::Escape(rel.to_string()));
        }
        let meta = fs::symlink_metadata(&candidate).map_err(|e| FsError::Io(e.to_string()))?;
        if !meta.is_file() {
            return Err(FsError::NotFound(rel.to_string()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() > 1 {
                return Err(FsError::Io("hard links are not editable".into()));
            }
        }
        Ok(target)
    }

    /// Whole file content for editing. No redaction and no lossy decoding;
    /// files above the cap are refused instead of truncated. The read is
    /// bounded by the cap and does not follow a final symlink, so a file
    /// swapped for a link between validation and open cannot widen it.
    pub fn read_editable(
        &self,
        root: &Path,
        rel: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FsError> {
        let target = self.editable_target(root, rel)?;
        Self::read_bounded(Self::open_nofollow(&target)?, max_bytes)
    }

    /// Read a whole file bounded by `max_bytes`; a file one byte over the cap
    /// is refused instead of read.
    fn read_bounded(file: fs::File, max_bytes: usize) -> Result<Vec<u8>, FsError> {
        use std::io::Read;
        let mut limited = file.take(max_bytes as u64 + 1);
        let mut bytes = Vec::new();
        limited
            .read_to_end(&mut bytes)
            .map_err(|e| FsError::Io(e.to_string()))?;
        if bytes.len() > max_bytes {
            return Err(FsError::Io("file is too large to edit".into()));
        }
        Ok(bytes)
    }

    /// Open a path for reading without following a final symlink. Falls back
    /// to a plain open where dir-relative nofollow is not available.
    fn open_nofollow(path: &Path) -> Result<fs::File, FsError> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::{AsRawFd, FromRawFd};
            let directory = path
                .parent()
                .ok_or_else(|| FsError::Io("file has no parent directory".into()))?;
            let name = path
                .file_name()
                .ok_or_else(|| FsError::Io("file has no name".into()))?;
            let directory_fd = fs::File::open(directory).map_err(|e| FsError::Io(e.to_string()))?;
            let name = std::ffi::CString::new(name.as_encoded_bytes().to_vec())
                .map_err(|_| FsError::Io("file name is not valid".into()))?;
            // SAFETY: openat yields a fresh descriptor or -1.
            let fd = unsafe {
                libc::openat(
                    directory_fd.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if fd < 0 {
                return Err(FsError::Io(std::io::Error::last_os_error().to_string()));
            }
            // SAFETY: the descriptor is owned by the returned File.
            Ok(unsafe { fs::File::from_raw_fd(fd) })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            fs::File::open(path).map_err(|e| FsError::Io(e.to_string()))
        }
    }

    /// Replace a whole existing file with an atomic same-directory rename.
    /// The bytes land in a temporary file that is synced first, so a failed
    /// write (for example ENOSPC) leaves the original untouched. The
    /// replacement mode is set on the temporary before any content is
    /// written, so the temp never exposes file content under a looser mode
    /// than the original. Saves are serialized by an internal lock; when
    /// `expected_version` is given, the current content is rechecked against
    /// it at replace time and a change yields `FsError::Conflict`.
    pub fn write_editable(
        &self,
        root: &Path,
        rel: &str,
        bytes: &[u8],
        expected_version: Option<&str>,
    ) -> Result<(), FsError> {
        use std::io::Write;
        let _guard = self
            .saves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let target = self.editable_target(root, rel)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| FsError::Io(e.to_string()))?;
        let directory = target
            .parent()
            .ok_or_else(|| FsError::Io("file has no parent directory".into()))?;
        let temporary = directory.join(format!(".entropy-edit-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::MetadataExt;
            meta.mode()
        };
        let result = (|| -> Result<(), FsError> {
            let mut file = {
                #[cfg(unix)]
                use std::os::unix::fs::OpenOptionsExt;
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(mode);
                options
                    .open(&temporary)
                    .map_err(|e| FsError::Io(e.to_string()))?
            };
            // Set the replacement mode before any content lands; umask only
            // narrows the create mode, so set it exactly.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&temporary, fs::Permissions::from_mode(mode))
                    .map_err(|e| FsError::Io(e.to_string()))?;
            }
            file.write_all(bytes)
                .map_err(|e| FsError::Io(e.to_string()))?;
            file.sync_all().map_err(|e| FsError::Io(e.to_string()))?;
            drop(file);
            // Recheck at replace: the target must still be a regular file and
            // its content must still match the version the caller validated.
            if let Some(expected) = expected_version {
                let current = match fs::symlink_metadata(&target) {
                    Ok(meta) if meta.is_file() => {
                        match Self::read_bounded(Self::open_nofollow(&target)?, RECHECK_CAP) {
                            Ok(current) => current,
                            Err(_) => return Err(FsError::Conflict(rel.to_string())),
                        }
                    }
                    _ => return Err(FsError::Conflict(rel.to_string())),
                };
                if crate::types::revision_of(&current) != expected {
                    return Err(FsError::Conflict(rel.to_string()));
                }
            }
            fs::rename(&temporary, &target).map_err(|e| FsError::Io(e.to_string()))?;
            // Best-effort durability of the directory entry itself.
            if let Ok(directory) = fs::File::open(directory) {
                let _ = directory.sync_all();
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

/// Cap for the replace-time content recheck. A file larger than this has
/// changed by definition and is refused as a conflict.
const RECHECK_CAP: usize = 16 * 1024 * 1024;
