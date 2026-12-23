//! Shared value types for the harness.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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

static STATE_SCRATCH: OnceLock<PathBuf> = OnceLock::new();

/// Root for worktrees, clones for publication and other temporary files.
///
/// `TMPDIR` overrides it. Otherwise it is `scratch/` in the state directory of
/// the first controller of this process, or a system temporary directory in a
/// process without a controller.
pub fn scratch_root() -> PathBuf {
    tmpdir()
        .or_else(|| STATE_SCRATCH.get().cloned())
        .unwrap_or_else(|| std::env::temp_dir().join("entropy-scratch"))
}

fn tmpdir() -> Option<PathBuf> {
    std::env::var_os("TMPDIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// Create the scratch root of a controller and check that it is writable.
/// `set_default` records it for the callers that have no state directory.
pub(crate) fn prepare_scratch_root(state: &Path, set_default: bool) -> Result<(), String> {
    let chosen = tmpdir();
    let own = chosen.is_none();
    let root = match chosen {
        Some(dir) => dir,
        None => std::path::absolute(state)
            .map_err(|err| format!("Cannot resolve the state directory: {err}"))?
            .join("scratch"),
    };
    usable_directory(&root, own.then_some(state)).map_err(|err| {
        format!(
            "Cannot use the scratch directory {}: {err}. Make it writable, or set TMPDIR.",
            root.display()
        )
    })?;
    // The sandbox does not mount any other part of the state directory.
    if let (Ok(root), Ok(state)) = (root.canonicalize(), state.canonicalize()) {
        if root.starts_with(&state) && !root.starts_with(state.join("scratch")) {
            return Err(format!(
                "TMPDIR {} is in the state directory. Use {} or a directory outside it.",
                root.display(),
                state.join("scratch").display()
            ));
        }
    }
    if own && set_default {
        let _ = STATE_SCRATCH.set(root);
    }
    Ok(())
}

/// `state` is the state directory of a scratch root that the controller owns.
fn usable_directory(root: &Path, state: Option<&Path>) -> std::io::Result<()> {
    if let Some(state) = state {
        match crate::owner_only::create_dir(root, false) {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => return Err(err),
            Err(_) => {}
            Ok(()) => give_to_owner(root, state)?,
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
    } else {
        std::fs::create_dir_all(root)?;
    }
    let probe = root.join(format!(".probe-{}", uuid::Uuid::new_v4()));
    std::fs::File::create_new(&probe)?;
    std::fs::remove_file(probe)
}

/// A command that runs as root on the state of another user gives a directory
/// that it created to that user, so that the service can write it.
#[cfg(unix)]
fn give_to_owner(created: &Path, state: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{lchown, MetadataExt};
    let owner = std::fs::metadata(state)?;
    if std::fs::symlink_metadata(created)?.uid() == 0 && owner.uid() != 0 {
        // Never follow a link that the owner of the state could put there.
        lchown(created, Some(owner.uid()), Some(owner.gid()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn give_to_owner(_created: &Path, _state: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Whether an environment variable name says that its value is a secret.
pub(crate) fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    [
        "PASSWORD",
        "PASSWD",
        "SECRET",
        "TOKEN",
        "CREDENTIAL",
        "API_KEY",
        "PRIVATE_KEY",
    ]
    .iter()
    .any(|part| name.contains(part))
}

/// Read a file and compute its content revision.
pub fn file_revision(root: &Path, rel: &str) -> Result<Revision, ClaimError> {
    let bytes =
        std::fs::read(root.join(rel)).map_err(|e| ClaimError::Io(format!("read {rel}: {e}")))?;
    Ok(revision_of(&bytes))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::MetadataExt;

    /// Run with `unshare --user --map-root-user --map-auto`, without `TMPDIR`.
    #[test]
    #[ignore = "needs root"]
    fn root_gives_a_new_scratch_directory_to_the_owner_of_the_state() {
        let base = std::env::var_os("ENTROPY_ROOT_TEST_DIR")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        let state = base.join(format!("root-scratch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&state).unwrap();
        std::os::unix::fs::chown(&state, Some(1), Some(1)).unwrap();
        super::prepare_scratch_root(&state, false).unwrap();
        let scratch = std::fs::metadata(state.join("scratch")).unwrap();
        std::fs::remove_dir_all(&state).unwrap();
        assert_eq!((scratch.uid(), scratch.gid()), (1, 1));
    }
}
