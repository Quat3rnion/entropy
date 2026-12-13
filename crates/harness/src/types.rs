//! Shared value types for the harness.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// Limit a text excerpt by UTF-8 bytes without splitting a character.
pub(crate) fn excerpt(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Content-addressed revision of a whole file.
pub type Revision = String;

/// Stable hash of a byte string. Used for file revisions and evidence IDs.
pub fn revision_of(bytes: &[u8]) -> Revision {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest.iter() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A whole-file claim. Only the owner may write the claimed path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileClaim {
    pub path: String,
    pub owner: String,
    pub generation: u64,
    pub base_revision: Revision,
}

/// Why a claim or handoff was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaimError {
    Conflict {
        path: String,
        owner: String,
    },
    StaleGeneration {
        path: String,
        expected: u64,
        actual: u64,
    },
    StaleBase {
        path: String,
        expected: Revision,
        actual: Revision,
    },
    NotFound(String),
    Io(String),
}

impl fmt::Display for ClaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict { path, owner } => {
                write!(f, "path {path} is already claimed by {owner}")
            }
            Self::StaleGeneration {
                path,
                expected,
                actual,
            } => write!(
                f,
                "stale generation for {path}: expected {expected}, found {actual}"
            ),
            Self::StaleBase {
                path,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "stale base for {path}: expected {expected}, found {actual}"
                )
            }
            Self::NotFound(path) => write!(f, "path not found: {path}"),
            Self::Io(msg) => write!(f, "workspace error: {msg}"),
        }
    }
}

impl std::error::Error for ClaimError {}

/// Root that all temporary fixtures and worktrees live under.
///
/// Scratch data must stay under `/arboretum`; tests inherit `TMPDIR` when the
/// caller sets it, and otherwise use the project's scratch root directly.
pub fn scratch_root() -> PathBuf {
    std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            #[cfg(windows)]
            return std::env::temp_dir().join("entropy-tests");
            #[cfg(not(windows))]
            PathBuf::from("/arboretum/entropy-tests")
        })
}

/// Read a file and compute its content revision.
pub fn file_revision(root: &Path, rel: &str) -> Result<Revision, ClaimError> {
    let bytes =
        std::fs::read(root.join(rel)).map_err(|e| ClaimError::Io(format!("read {rel}: {e}")))?;
    Ok(revision_of(&bytes))
}
