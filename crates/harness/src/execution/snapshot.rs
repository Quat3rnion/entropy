//! Workspace snapshots around a managed command, and the private copies
//! that keep a rewind from destroying anything.

use crate::types::{scratch_root, ClaimError};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

/// The largest workspace a managed command accepts.
#[derive(Debug, Clone, Copy)]
pub(super) struct Budget {
    pub bytes: u64,
    pub entries: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            bytes: 8 * 1024 * 1024 * 1024,
            entries: 500_000,
        }
    }
}

fn io(context: &str, path: &Path, error: impl std::fmt::Display) -> ClaimError {
    ClaimError::Io(format!("{context} {}: {error}", path.display()))
}

/// Create `<base>/<name>` as a directory that only the controller reads.
fn private(base: &Path, name: &str) -> Result<PathBuf, ClaimError> {
    std::fs::create_dir_all(base).map_err(|e| io("create", base, e))?;
    let path = crate::platform::private_dir(base, name, true)
        .map_err(|e| io("open", &base.join(name), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| io("protect", &path, e))?;
    }
    Ok(path)
}

/// The state directory. It must not be the scratch or project area below it:
/// a worker can mount a directory there.
fn base(state: Option<&Path>) -> PathBuf {
    state
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("ENTROPY_STATE_DIR").map(PathBuf::from))
        .unwrap_or_else(scratch_root)
}

/// The pre-command copies of one command. Removed with the last snapshot that
/// uses them.
#[derive(Debug)]
pub(super) struct Originals(PathBuf);

/// The copies of a stopped controller, or of a root that no command used for a
/// day, are removed. A later command then copies again.
const COPY_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Quarantined content stays for this long.
const QUARANTINE_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Remove the entries of `parent` that are older than `age`.
fn prune(parent: &Path, age: Duration, keep: &str) {
    let limit = SystemTime::now() - age;
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        if (keep.is_empty() || !entry.file_name().to_string_lossy().starts_with(keep))
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified < limit)
        {
            let _ = super::remove_private_dir(&entry.path());
        }
    }
}

impl Originals {
    fn new(state: Option<&Path>) -> Result<Self, ClaimError> {
        let parent = private(&base(state), "command-originals")?;
        prune(&parent, COPY_AGE, "");
        private(&parent, &Uuid::new_v4().to_string()).map(Self)
    }
}

impl Drop for Originals {
    fn drop(&mut self) {
        let _ = super::remove_private_dir(&self.0);
    }
}

/// What the file system reports about a file. Equal stamps mean equal content,
/// when the change time is not close to the time of the read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
}

#[cfg(unix)]
fn stamp(meta: &std::fs::Metadata) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    Some(Stamp {
        device: meta.dev(),
        inode: meta.ino(),
        len: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
        mode: meta.mode(),
    })
}

#[cfg(not(unix))]
fn stamp(_meta: &std::fs::Metadata) -> Option<Stamp> {
    None
}

#[derive(Debug)]
pub(super) struct FileState {
    hash: [u8; 32],
    len: u64,
    original: Option<(PathBuf, std::fs::Permissions)>,
    stamp: Option<Stamp>,
    /// When the content was read.
    read: SystemTime,
}

impl FileState {
    pub(super) fn same(&self, other: &Self) -> bool {
        self.hash == other.hash && self.len == other.len
    }

    /// Whether `bytes` are the content this state describes.
    pub(super) fn matches(&self, bytes: &[u8]) -> bool {
        self.len == bytes.len() as u64 && self.hash[..] == Sha256::digest(bytes)[..]
    }

    /// Whether a file with `stamp` still has the content that was read. A
    /// change in the two seconds before the read can keep the same times.
    fn unchanged(&self, stamp: Option<Stamp>) -> bool {
        let settled = |stamp: Stamp| {
            let (seconds, nanos) = stamp.changed;
            u64::try_from(seconds).is_ok_and(|seconds| {
                SystemTime::UNIX_EPOCH + Duration::new(seconds, nanos as u32)
                    <= self.read - Duration::from_secs(2)
            })
        };
        stamp.is_some_and(|stamp| self.stamp == Some(stamp) && settled(stamp))
    }
}

fn digest(path: &Path) -> std::io::Result<([u8; 32], u64)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut len = 0;
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                hasher.update(&buffer[..read]);
                len += read as u64;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok((hasher.finalize().into(), len))
}

#[derive(Debug)]
pub(super) struct Snapshot {
    files: HashMap<String, FileState>,
    _store: Option<Originals>,
}

impl Snapshot {
    pub(super) fn get(&self, path: &str) -> Option<&FileState> {
        self.files.get(path)
    }

    pub(super) fn contains_key(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }
}

/// The last pre-command snapshot of the most recently used roots.
struct Cache(Vec<(PathBuf, Arc<Snapshot>)>);

const CACHED_ROOTS: usize = 4;

impl Cache {
    fn get(&self, root: &Path) -> Option<Arc<Snapshot>> {
        self.0
            .iter()
            .find(|(cached, _)| cached == root)
            .map(|(_, snapshot)| snapshot.clone())
    }

    /// Store `snapshot` and return what it replaces, to drop without the lock.
    fn put(&mut self, root: PathBuf, snapshot: Arc<Snapshot>) -> Vec<(PathBuf, Arc<Snapshot>)> {
        let mut replaced = Vec::new();
        if let Some(index) = self.0.iter().position(|(cached, _)| *cached == root) {
            replaced.push(self.0.remove(index));
        }
        self.0.push((root, snapshot));
        let excess = self.0.len().saturating_sub(CACHED_ROOTS);
        replaced.extend(self.0.drain(..excess));
        replaced
    }
}

static CACHE: Mutex<Cache> = Mutex::new(Cache(Vec::new()));

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The snapshot before a command, with a private copy of each file. The copies
/// of unchanged files come from the last snapshot of the same root.
pub(super) fn before(
    root: &Path,
    state: Option<&Path>,
    budget: Budget,
) -> Result<Arc<Snapshot>, ClaimError> {
    let key = root
        .canonicalize()
        .map_err(|e| io("resolve workspace", root, e))?;
    let previous = cache().get(&key);
    let store = Originals::new(state)?;
    let snapshot = Arc::new(take(root, Some((store, budget)), previous.as_deref())?);
    let replaced = cache().put(key, snapshot.clone());
    drop(replaced);
    Ok(snapshot)
}

/// Hash every regular file below `root`. With `originals`, also copy each
/// file (a reflink where the file system has it) and enforce the budget. A
/// file that did not change since `previous` is not read again.
///
/// Files that Git ignores are included: the worker controls the ignore rules,
/// and ignored files have owners too.
pub(super) fn take(
    root: &Path,
    originals: Option<(Originals, Budget)>,
    previous: Option<&Snapshot>,
) -> Result<Snapshot, ClaimError> {
    let mut files = HashMap::new();
    let mut directories = vec![root.to_path_buf()];
    let (mut bytes, mut entries) = (0u64, 0usize);
    let over = |what: String| {
        ClaimError::Io(format!(
            "The workspace is too large for a managed command: more than {what} outside .git and \
             target. Remove build output or data from the workspace, then try again."
        ))
    };
    while let Some(dir) = directories.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| io("snapshot", &dir, e))? {
            let entry = entry.map_err(|e| io("snapshot", &dir, e))?;
            let name = entry.file_name();
            if name == ".git" || name == "target" {
                continue;
            }
            entries += 1;
            let path = entry.path();
            let file_type = entry.file_type().map_err(|e| io("snapshot", &path, e))?;
            if let Some((_, budget)) = &originals {
                if entries > budget.entries {
                    return Err(over(format!("{} entries", budget.entries)));
                }
            }
            if file_type.is_dir() {
                directories.push(path);
                continue;
            }
            if !file_type.is_file() || name.to_string_lossy().ends_with(".db") {
                continue;
            }
            // The stamp is taken before the read: a change during the read
            // makes the next comparison fail.
            let metadata = entry.metadata().map_err(|e| io("snapshot", &path, e))?;
            let stamp = stamp(&metadata);
            let relative = path
                .strip_prefix(root)
                .expect("snapshot path under root")
                .to_string_lossy()
                .into_owned();
            let known = previous
                .and_then(|previous| previous.files.get(&relative))
                .filter(|known| known.unchanged(stamp));
            let copy = match &originals {
                Some((store, budget)) => {
                    bytes = bytes.saturating_add(metadata.len());
                    if bytes > budget.bytes {
                        return Err(over(format!("{} bytes", budget.bytes)));
                    }
                    Some(store.0.join(entries.to_string()))
                }
                None => None,
            };
            // A copy is never written again, so snapshots can share it. A
            // removed copy makes the link fail.
            let reused = known.filter(|known| match (&copy, &known.original) {
                (Some(copy), Some((cached, _))) => std::fs::hard_link(cached, copy).is_ok(),
                (Some(_), None) => false,
                (None, _) => true,
            });
            let original = copy.map(|copy| (copy, metadata.permissions()));
            let (hash, len, read) = match reused {
                Some(known) => (known.hash, known.len, known.read),
                None => {
                    let read = SystemTime::now();
                    if let Some((copy, _)) = &original {
                        std::fs::copy(&path, copy).map_err(|e| io("snapshot", &path, e))?;
                        // Windows cannot remove a read-only copy.
                        #[cfg(windows)]
                        {
                            let mut writable = metadata.permissions();
                            writable.set_readonly(false);
                            std::fs::set_permissions(copy, writable)
                                .map_err(|e| io("snapshot", &path, e))?;
                        }
                    }
                    // Hash the copy: the rewind must match what was compared.
                    let source = original.as_ref().map_or(&path, |(copy, _)| copy);
                    let (hash, len) = digest(source).map_err(|e| io("snapshot", &path, e))?;
                    (hash, len, read)
                }
            };
            files.insert(
                relative,
                FileState {
                    hash,
                    len,
                    original,
                    stamp,
                    read,
                },
            );
        }
    }
    Ok(Snapshot {
        files,
        _store: originals.map(|(store, _)| store),
    })
}

/// The paths that differ, with the paths that the command created first.
pub(super) fn changes(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut changed: Vec<&String> = after
        .files
        .iter()
        .filter(|(path, state)| !before.get(path).is_some_and(|old| old.same(state)))
        .map(|(path, _)| path)
        .chain(before.files.keys().filter(|path| !after.contains_key(path)))
        .collect();
    changed.sort_by_key(|path| (before.contains_key(path), *path));
    changed.into_iter().cloned().collect()
}

/// Make sure that every existing parent of `root/path` is a real directory.
/// With `create`, make the missing ones.
fn real_parents(root: &Path, path: &str, create: bool) -> Result<bool, ClaimError> {
    let mut current = root.to_path_buf();
    let parent = Path::new(path).parent().unwrap_or(Path::new(""));
    for component in parent.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(ClaimError::Io(format!("unsafe workspace path {path}")));
        }
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(ClaimError::Io(format!("{path}: a parent changed"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(false);
                }
                std::fs::create_dir(&current).map_err(|e| io("create", &current, e))?;
            }
            Err(error) => return Err(io("inspect", &current, error)),
        }
    }
    Ok(true)
}

/// Where the content that a command changed or created goes before the
/// workspace is rewound. The directory is created only when it is needed.
pub(super) struct Quarantine {
    base: PathBuf,
    id: String,
    pub(super) kept: Vec<String>,
}

impl Quarantine {
    pub(super) fn new(state: Option<&Path>) -> Self {
        Self {
            base: base(state),
            id: Uuid::new_v4().to_string(),
            kept: Vec::new(),
        }
    }

    pub(super) fn dir(&self) -> PathBuf {
        self.base.join("command-quarantine").join(&self.id)
    }

    fn slot(&self, area: &str, path: &str) -> Result<PathBuf, ClaimError> {
        let parent = private(&self.base, "command-quarantine")?;
        let name = format!("{}{area}", self.id);
        if std::fs::symlink_metadata(parent.join(&name)).is_err() {
            prune(&parent, QUARANTINE_AGE, &self.id);
        }
        let run = private(&parent, &name)?;
        let slot = run.join(path);
        let parent = slot.parent().expect("a slot has a parent");
        std::fs::create_dir_all(parent).map_err(|e| io("create", parent, e))?;
        Ok(slot)
    }

    /// Move whatever is at `root/path` now into the quarantine. `None` when
    /// nothing is there. On failure the entry stays where it was.
    pub(super) fn take(
        &mut self,
        root: &Path,
        path: &str,
        rewind: bool,
    ) -> Result<Option<PathBuf>, ClaimError> {
        if !real_parents(root, path, false)? {
            return Ok(None);
        }
        let source = root.join(path);
        let meta = match std::fs::symlink_metadata(&source) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io("inspect", &source, error)),
        };
        // An empty directory holds no content.
        if meta.is_dir() && std::fs::remove_dir(&source).is_ok() {
            return Ok(None);
        }
        // Another name of this file would keep the changed bytes.
        if rewind && meta.is_file() && !super::regular_unaliased(&meta) {
            return Err(ClaimError::Io(format!(
                "cannot restore {path}: unsafe file"
            )));
        }
        let slot = self
            .slot("", path)
            .map_err(|e| ClaimError::Io(format!("quarantine {path}: {e}")))?;
        if std::fs::rename(&source, &slot).is_err() {
            move_across(&source, &slot)
                .map_err(|e| ClaimError::Io(format!("quarantine {path}: {e}")))?;
        }
        self.kept.push(path.to_owned());
        Ok(Some(slot))
    }

    /// Remove the directory of a run that kept nothing. It has files only
    /// when a rewind failed.
    pub(super) fn remove_empty(&self) {
        let mut directories = vec![self.dir()];
        let mut index = 0;
        while index < directories.len() {
            for entry in std::fs::read_dir(&directories[index])
                .into_iter()
                .flatten()
                .flatten()
            {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    directories.push(entry.path());
                }
            }
            index += 1;
        }
        for directory in directories.iter().rev() {
            let _ = std::fs::remove_dir(directory);
        }
    }

    /// Drop a held entry whose content is safe in the workspace again.
    pub(super) fn discard(&mut self, path: &str, slot: &Path) {
        if std::fs::remove_file(slot).is_ok() {
            self.kept.retain(|kept| kept != path);
        }
    }

    /// Put the pre-command file back. It never replaces an entry. When that
    /// is not possible, the pre-command bytes go to the quarantine too.
    pub(super) fn restore(
        &self,
        root: &Path,
        path: &str,
        state: &FileState,
    ) -> Result<(), ClaimError> {
        let (copy, mode) = state.original.as_ref().expect("a rewind has originals");
        let restored = real_parents(root, path, true).and_then(|_| {
            let target = root.join(path);
            let mut source = std::fs::File::open(copy).map_err(|e| io("read", copy, e))?;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| io("restore", &target, e))?;
            std::io::copy(&mut source, &mut file)
                .and_then(|_| file.flush())
                .and_then(|_| file.set_permissions(mode.clone()))
                .map_err(|e| io("restore", &target, e))
        });
        restored.map_err(|error| {
            let saved = self.slot("-before", path).and_then(|slot| {
                std::fs::copy(copy, &slot)
                    .map(|_| slot.clone())
                    .map_err(|e| io("keep", &slot, e))
            });
            ClaimError::Io(match saved {
                Ok(slot) => format!(
                    "cannot restore {path}: {error}. The earlier content is in {}",
                    slot.display()
                ),
                Err(failed) => format!("cannot restore {path}: {error}; {failed}"),
            })
        })
    }
}

/// Move across file systems. The first rename detaches the entry from its
/// name, so a later writer of that name is not affected.
fn move_across(source: &Path, slot: &Path) -> std::io::Result<()> {
    let detached = source.with_file_name(format!(".entropy-quarantine-{}", Uuid::new_v4()));
    std::fs::rename(source, &detached)?;
    let moved = (|| {
        let meta = std::fs::symlink_metadata(&detached)?;
        if meta.is_dir() {
            // Only an empty directory can move this way.
            std::fs::remove_dir(&detached)?;
            std::fs::create_dir(slot)
        } else if meta.is_file() {
            std::fs::copy(&detached, slot)?;
            std::fs::remove_file(&detached)
        } else {
            #[cfg(unix)]
            if meta.file_type().is_symlink() {
                std::os::unix::fs::symlink(std::fs::read_link(&detached)?, slot)?;
                return std::fs::remove_file(&detached);
            }
            Err(std::io::Error::other("unsupported file type"))
        }
    })();
    moved.map_err(|error| {
        if std::fs::symlink_metadata(source).is_err() && std::fs::rename(&detached, source).is_ok()
        {
            error
        } else {
            std::io::Error::other(format!("{error}; the content is in {}", detached.display()))
        }
    })
}

#[cfg(all(test, unix))]
mod tests;
