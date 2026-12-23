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

/// A command does not start when the quarantine of its project is above this
/// size, or the quarantine of all projects is above the total. The total leaves
/// room for four full projects and protects the disk of the state directory.
/// The oldest runs are removed to make room, but a run younger than a day
/// stays. There is no limit during a command: a limit must never stop a rewind.
const PROJECT_LIMIT: u64 = 10 * 1024 * 1024 * 1024;
const TOTAL_LIMIT: u64 = 4 * PROJECT_LIMIT;
const PROTECTED_AGE: Duration = Duration::from_secs(24 * 60 * 60);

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
    /// The number of names of the file.
    links: u64,
}

#[cfg(unix)]
fn links(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::nlink(meta)
}

/// The device and the inode of a file.
type FileId = (u64, u64);

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> FileId {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Not used: no file reports more than one name there.
#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> FileId {
    (0, 0)
}

/// Windows std cannot report the link count.
#[cfg(not(unix))]
fn links(_meta: &std::fs::Metadata) -> u64 {
    1
}

/// Give the owner access to a directory again, so that the command's changes
/// below it can be seen and rewound. A directory from before the command gets
/// its earlier mode.
#[cfg(unix)]
fn open_directory(path: &Path, before: Option<&std::fs::Permissions>) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let mode = meta.permissions().mode();
    if !meta.is_dir() || mode & 0o700 == 0o700 {
        return;
    }
    let wanted = before.map_or(mode | 0o700, PermissionsExt::mode);
    if wanted != mode {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(wanted));
    }
}

#[cfg(not(unix))]
fn open_directory(_path: &Path, _before: Option<&std::fs::Permissions>) {}

/// The hash of a file after the command. A file that the command made
/// unreadable gets its earlier mode, or owner access when it is new.
fn digest_after(
    path: &Path,
    meta: &std::fs::Metadata,
    before: Option<&FileState>,
) -> std::io::Result<([u8; 32], u64)> {
    match digest(path) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            let mode = match before.and_then(|state| state.original.as_ref()) {
                Some((_, mode)) => mode.clone(),
                None => owner_access(meta.permissions()),
            };
            std::fs::set_permissions(path, mode)?;
            digest(path)
        }
        result => result,
    }
}

#[cfg(unix)]
fn owner_access(mut permissions: std::fs::Permissions) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    permissions.set_mode(permissions.mode() | 0o600);
    permissions
}

#[cfg(not(unix))]
fn owner_access(permissions: std::fs::Permissions) -> std::fs::Permissions {
    permissions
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
        stamp.is_some_and(|stamp| self.stamp == Some(stamp) && settled(stamp.changed, self.read))
    }
}

/// Whether a file with this change time was still for long enough before
/// `read` that a later write must change the time.
fn settled((seconds, nanos): (i64, i64), read: SystemTime) -> bool {
    u64::try_from(seconds).is_ok_and(|seconds| {
        SystemTime::UNIX_EPOCH + Duration::new(seconds, nanos as u32)
            <= read - Duration::from_secs(2)
    })
}

/// Whether equal metadata, read at `read`, can stand for equal content.
pub(crate) fn change_time_trusted(path: &Path, changed: (i64, i64), read: SystemTime) -> bool {
    settled(changed, read) && keeps_change_time(path)
}

/// Whether the kernel sets the change time of each write on the file system of
/// `path`. FUSE, FAT and network file systems can keep or invent it.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn keeps_change_time(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // ext, XFS, Btrfs, tmpfs, ramfs, overlayfs, F2FS, ZFS and bcachefs.
    const LOCAL: [u32; 9] = [
        0xEF53,
        0x5846_5342,
        0x9123_683E,
        0x0102_1994,
        0x8584_58F6,
        0x794C_7630,
        0xF2F5_2010,
        0x2FC1_2FC1,
        0xCA45_1A4E,
    ];
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the path ends with NUL, and statfs fills the structure.
    let mut found: libc::statfs = unsafe { std::mem::zeroed() };
    let done = unsafe { libc::statfs(path.as_ptr(), &mut found) } == 0;
    done && LOCAL.contains(&(found.f_type as u32))
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn keeps_change_time(_path: &Path) -> bool {
    true
}

#[cfg(test)]
thread_local! {
    static OTHER_FILE_SYSTEM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
    files: HashMap<PathBuf, FileState>,
    directories: HashMap<PathBuf, std::fs::Permissions>,
    _store: Option<Originals>,
}

impl Snapshot {
    pub(super) fn get(&self, path: impl AsRef<Path>) -> Option<&FileState> {
        self.files.get(path.as_ref())
    }

    pub(super) fn contains_key(&self, path: impl AsRef<Path>) -> bool {
        self.files.contains_key(path.as_ref())
    }

    pub(super) fn files(&self) -> impl Iterator<Item = (&PathBuf, &FileState)> {
        self.files.iter()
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
///
/// Without `originals` and with `previous`, this is the snapshot after a
/// command. It does not fail for one entry: an entry that stays unreadable is
/// recorded as changed, so that all other paths are still rewound.
pub(super) fn take(
    root: &Path,
    originals: Option<(Originals, Budget)>,
    previous: Option<&Snapshot>,
) -> Result<Snapshot, ClaimError> {
    let mut files = HashMap::new();
    let mut modes = HashMap::new();
    let mut directories = vec![root.to_path_buf()];
    // Asked once for each device below the root.
    let mut change_times = HashMap::new();
    let after = originals.is_none() && previous.is_some();
    let relative = |path: &Path| {
        path.strip_prefix(root)
            .expect("snapshot path under root")
            .to_path_buf()
    };
    let unreadable = || FileState {
        hash: [0; 32],
        len: u64::MAX,
        original: None,
        stamp: None,
        read: SystemTime::now(),
        links: 1,
    };
    let (mut bytes, mut entries) = (0u64, 0usize);
    let over = |what: String| {
        ClaimError::Io(format!(
            "The workspace is too large for a managed command: more than {what} outside .git and \
             target. Remove build output or data from the workspace, then try again."
        ))
    };
    while let Some(dir) = directories.pop() {
        let here = relative(&dir);
        if after {
            open_directory(
                &dir,
                previous.and_then(|previous| previous.directories.get(&here)),
            );
        }
        let listed = std::fs::symlink_metadata(&dir).and_then(|meta| {
            let entries = std::fs::read_dir(&dir)?.collect::<std::io::Result<Vec<_>>>()?;
            Ok((meta.permissions(), entries))
        });
        let listed = match listed {
            Ok((mode, listed)) => {
                modes.insert(here, mode);
                listed
            }
            Err(error) if after && dir != root => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    files.insert(here, unreadable());
                }
                continue;
            }
            Err(error) => return Err(io("snapshot", &dir, error)),
        };
        for entry in listed {
            let name = entry.file_name();
            if name == ".git" || name == "target" {
                continue;
            }
            entries += 1;
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) if after => {
                    files.insert(relative(&path), unreadable());
                    continue;
                }
                Err(error) => return Err(io("snapshot", &path, error)),
            };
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
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if after => {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        files.insert(relative(&path), unreadable());
                    }
                    continue;
                }
                Err(error) => return Err(io("snapshot", &path, error)),
            };
            let stamp = stamp(&metadata);
            let relative = relative(&path);
            let earlier = previous.and_then(|previous| previous.files.get(&relative));
            let trusted = stamp.is_some_and(|stamp| {
                *change_times
                    .entry(stamp.device)
                    .or_insert_with(|| keeps_change_time(&path))
            });
            #[cfg(test)]
            let trusted = trusted && !OTHER_FILE_SYSTEM.get();
            let known = earlier.filter(|known| trusted && known.unchanged(stamp));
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
                    let hashed = if after {
                        digest_after(source, &metadata, earlier)
                    } else {
                        digest(source)
                    };
                    match hashed {
                        Ok((hash, len)) => (hash, len, read),
                        Err(error) if after => {
                            if error.kind() != std::io::ErrorKind::NotFound {
                                files.insert(relative, unreadable());
                            }
                            continue;
                        }
                        Err(error) => return Err(io("snapshot", &path, error)),
                    }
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
                    links: links(&metadata),
                },
            );
        }
    }
    Ok(Snapshot {
        files,
        directories: modes,
        _store: originals.map(|(store, _)| store),
    })
}

/// The paths that differ, with the paths that the command created first.
pub(super) fn changes(before: &Snapshot, after: &Snapshot) -> Vec<PathBuf> {
    let mut changed: Vec<&PathBuf> = after
        .files
        .iter()
        .filter(|(path, state)| !before.get(path).is_some_and(|old| old.same(state)))
        .map(|(path, _)| path)
        .chain(before.files.keys().filter(|path| !after.contains_key(path)))
        .collect();
    changed.sort_by_key(|path| (before.contains_key(path), *path));
    changed.into_iter().cloned().collect()
}

/// The unchanged files that got another name during the command.
pub(super) fn newly_linked(before: &Snapshot, after: &Snapshot) -> Vec<PathBuf> {
    after
        .files
        .iter()
        .filter(|(path, state)| {
            state.links > 1
                && before
                    .get(path)
                    .is_some_and(|old| old.links == 1 && old.same(state))
        })
        .map(|(path, _)| path.clone())
        .collect()
}

/// The bytes of a file, or of all files below a directory. Links are not
/// followed.
fn size(path: &Path) -> u64 {
    fn walk(path: &Path, seen: &mut std::collections::HashSet<FileId>) -> u64 {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return 0;
        };
        if meta.is_file() {
            // A file with several names uses its space one time.
            if links(&meta) > 1 && !seen.insert(file_id(&meta)) {
                return 0;
            }
            meta.len()
        } else if meta.is_dir() {
            std::fs::read_dir(path)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| walk(&entry.path(), seen))
                .fold(0, u64::saturating_add)
        } else {
            0
        }
    }
    walk(path, &mut Default::default())
}

/// The Git directory that all checkouts of the workspace's repository share,
/// or the workspace itself.
fn repository(root: &Path) -> PathBuf {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // A workspace file must not make the read block or grow.
    let line = |path: &Path| {
        let small = std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() < 4096);
        small.then(|| std::fs::read_to_string(path).ok()).flatten()
    };
    for dir in root.ancestors() {
        let git = dir.join(".git");
        if std::fs::symlink_metadata(&git).is_err() {
            continue;
        }
        // In a linked worktree, `.git` names a directory, and `commondir`
        // there names the shared one.
        let shared = line(&git)
            .and_then(|text| Some(dir.join(text.strip_prefix("gitdir:")?.trim())))
            .map(|linked| match line(&linked.join("commondir")) {
                Some(common) => linked.join(common.trim()),
                None => linked,
            })
            .unwrap_or(git);
        return shared.canonicalize().unwrap_or(shared);
    }
    root
}

/// The name part that marks the quarantine runs of one project.
pub(super) fn project_tag(root: &Path) -> String {
    let repository = repository(root);
    crate::types::revision_of(repository.as_os_str().as_encoded_bytes())[..16].into()
}

/// Make room in the quarantine before a command starts, or refuse to start it.
/// A run without a project in its name counts only for the total.
pub(super) fn admit(state: Option<&Path>, project: &str) -> Result<(), ClaimError> {
    let parent = base(state).join("command-quarantine");
    if !std::fs::symlink_metadata(&parent).is_ok_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    let own_name = format!("{project}-");
    let mut runs: Vec<_> = std::fs::read_dir(&parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or_else(|_| SystemTime::now());
            let own = entry.file_name().to_string_lossy().starts_with(&own_name);
            (modified, own, size(&entry.path()), entry.path())
        })
        .collect();
    let sum = |own_only: bool| {
        runs.iter()
            .filter(|run| run.1 || !own_only)
            .fold(0, |sum: u64, run| sum.saturating_add(run.2))
    };
    let (mut total, mut own) = (sum(false), sum(true));
    let limit = SystemTime::now() - PROTECTED_AGE;
    runs.sort();
    for (modified, is_own, bytes, run) in runs {
        let needed = total > TOTAL_LIMIT || (is_own && own > PROJECT_LIMIT);
        if needed && modified < limit && super::remove_private_dir(&run).is_ok() {
            total = total.saturating_sub(bytes);
            if is_own {
                own = own.saturating_sub(bytes);
            }
        }
    }
    let (content, maximum) = if own > PROJECT_LIMIT {
        ("content of this project", PROJECT_LIMIT)
    } else if total > TOTAL_LIMIT {
        ("content of all projects", TOTAL_LIMIT)
    } else {
        return Ok(());
    };
    Err(ClaimError::Io(format!(
        "The command did not start: the command quarantine {} holds more than {maximum} bytes of \
         {content}, and that content is less than a day old. Remove files there, then try again.",
        parent.display()
    )))
}

/// Where the content that a command changed or created goes before the
/// workspace is rewound. The directory is created only when it is needed.
pub(super) struct Quarantine {
    base: PathBuf,
    id: String,
    pub(super) kept: Vec<String>,
    /// The copy of each file with more than one name. Its other names become
    /// links to this copy, so many names of one file cannot fill the disk.
    copies: HashMap<(FileId, u64, Option<SystemTime>), PathBuf>,
}

impl Quarantine {
    pub(super) fn new(state: Option<&Path>, project: &str) -> Self {
        Self {
            base: base(state),
            id: format!("{project}-{}", Uuid::new_v4()),
            kept: Vec::new(),
            copies: HashMap::new(),
        }
    }

    pub(super) fn dir(&self) -> PathBuf {
        self.base.join("command-quarantine").join(&self.id)
    }

    /// A new, unused path for `path` in the run directory of this command. It
    /// never goes through a link that the command made.
    fn slot(&self, area: &str, path: &Path) -> Result<PathBuf, ClaimError> {
        let parent = private(&self.base, "command-quarantine")?;
        let name = format!("{}{area}", self.id);
        if std::fs::symlink_metadata(parent.join(&name)).is_err() {
            prune(&parent, QUARANTINE_AGE, &self.id);
        }
        let mut slot = private(&parent, &name)?;
        let mut parts = path.components().peekable();
        while let Some(part) = parts.next() {
            let leaf = parts.peek().is_none();
            let mut attempt = 1;
            slot = loop {
                let mut name = part.as_os_str().to_owned();
                if attempt > 1 {
                    name.push(format!("~{attempt}"));
                }
                let next = slot.join(name);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if !leaf && meta.is_dir() => break next,
                    Ok(_) => attempt += 1,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        if !leaf {
                            std::fs::create_dir(&next).map_err(|e| io("create", &next, e))?;
                        }
                        break next;
                    }
                    Err(error) => return Err(io("inspect", &next, error)),
                }
            };
        }
        Ok(slot)
    }

    /// Make sure that every parent of `root/path` is a real directory. Another
    /// kind of entry in that place is moved away. With `create`, make the
    /// missing directories.
    fn parents(&mut self, root: &Path, path: &Path, create: bool) -> Result<bool, ClaimError> {
        let parent = path.parent().unwrap_or(Path::new(""));
        let mut relative = PathBuf::new();
        if create {
            std::fs::create_dir_all(root).map_err(|e| io("create", root, e))?;
        }
        for component in parent.components() {
            if !matches!(component, Component::Normal(_)) {
                return Err(ClaimError::Io(format!(
                    "unsafe workspace path {}",
                    path.display()
                )));
            }
            relative.push(component);
            let current = root.join(&relative);
            match std::fs::symlink_metadata(&current) {
                Ok(meta) if meta.is_dir() => continue,
                Ok(meta) => {
                    self.displace(root, &relative, &meta)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(io("inspect", &current, error)),
            }
            if !create {
                return Ok(false);
            }
            std::fs::create_dir(&current).map_err(|e| io("create", &current, e))?;
        }
        Ok(true)
    }

    /// Move the entry at `root/path` into the quarantine. A file with another
    /// name is copied, and only this name is removed: the other name does not
    /// follow it into the quarantine.
    fn displace(
        &mut self,
        root: &Path,
        path: &Path,
        meta: &std::fs::Metadata,
    ) -> Result<PathBuf, ClaimError> {
        let source = root.join(path);
        let failed = |error: &dyn std::fmt::Display| {
            ClaimError::Io(format!("quarantine {}: {error}", path.display()))
        };
        let slot = self.slot("", path).map_err(|e| failed(&e))?;
        if meta.is_file() && links(meta) > 1 {
            let key = (file_id(meta), meta.len(), meta.modified().ok());
            let copied = self
                .copies
                .get(&key)
                .is_some_and(|copy| std::fs::hard_link(copy, &slot).is_ok());
            if !copied {
                std::fs::copy(&source, &slot).map_err(|e| {
                    // A partial copy must not use space.
                    let _ = std::fs::remove_file(&slot);
                    failed(&e)
                })?;
                self.copies.insert(key, slot.clone());
            }
            std::fs::remove_file(&source).map_err(|e| failed(&e))?;
        } else if std::fs::rename(&source, &slot).is_err() {
            move_across(&source, &slot).map_err(|e| failed(&e))?;
        }
        self.kept.push(path.to_string_lossy().into_owned());
        Ok(slot)
    }

    /// Move whatever is at `root/path` now into the quarantine. `None` when
    /// nothing is there. On failure the entry stays where it was.
    pub(super) fn take(&mut self, root: &Path, path: &Path) -> Result<Option<PathBuf>, ClaimError> {
        if !self.parents(root, path, false)? {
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
        self.displace(root, path, &meta).map(Some)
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
    pub(super) fn discard(&mut self, path: &Path, slot: &Path) {
        if std::fs::remove_file(slot).is_ok() {
            let name = path.to_string_lossy();
            self.kept.retain(|kept| *kept != name);
        }
    }

    /// Replace an unchanged file that got another name with a file that has
    /// only its own name.
    pub(super) fn unshare(
        &mut self,
        root: &Path,
        path: &Path,
        state: &FileState,
    ) -> Result<(), ClaimError> {
        let shared = std::fs::symlink_metadata(root.join(path))
            .is_ok_and(|meta| meta.is_file() && links(&meta) > 1);
        if !shared {
            return Ok(());
        }
        let held = self
            .take(root, path)
            .map_err(|error| self.keep(path, state, error))?;
        self.restore(root, path, state)?;
        if let Some(held) = held {
            // Keep the content when it changed after the second snapshot.
            if digest(&held).is_ok_and(|(hash, len)| hash == state.hash && len == state.len) {
                self.discard(path, &held);
            }
        }
        Ok(())
    }

    /// Keep the pre-command bytes of a path that cannot be rewound, and name
    /// the place in the error.
    pub(super) fn keep(&self, path: &Path, state: &FileState, error: ClaimError) -> ClaimError {
        let (copy, _) = state.original.as_ref().expect("a rewind has originals");
        let saved = self
            .slot("-before", path)
            .and_then(|slot| {
                std::fs::copy(copy, &slot)
                    .map(|_| slot.clone())
                    .map_err(|e| io("keep", &slot, e))
            })
            .or_else(|first| {
                // The quarantine cannot be used. A rename needs no space.
                let target = self
                    .base
                    .join(format!("command-recovery-{}", Uuid::new_v4()));
                std::fs::rename(copy, &target)
                    .map(|_| target.clone())
                    .map_err(|e| format!("{first}; {}", io("keep", &target, e)))
            });
        let name = path.display();
        ClaimError::Io(match saved {
            Ok(slot) => format!(
                "cannot restore {name}: {error}. The earlier content is in {}",
                slot.display()
            ),
            Err(failed) => format!(
                "cannot restore {name}: {error}; {failed}. The earlier content is in {} until the \
                 next command",
                copy.display()
            ),
        })
    }

    /// Put the pre-command file back. It never replaces an entry. When that
    /// is not possible, the pre-command bytes go to the quarantine too.
    pub(super) fn restore(
        &mut self,
        root: &Path,
        path: &Path,
        state: &FileState,
    ) -> Result<(), ClaimError> {
        let (copy, mode) = state.original.as_ref().expect("a rewind has originals");
        let restored = self.parents(root, path, true).and_then(|_| {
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
        restored.map_err(|error| self.keep(path, state, error))
    }
}

/// Copy a file, a directory or a link.
fn copy_entry(source: &Path, target: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(source)?;
    if meta.is_dir() {
        std::fs::create_dir(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_entry(&entry.path(), &target.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if meta.is_file() {
        return std::fs::copy(source, target).map(|_| ());
    }
    #[cfg(unix)]
    if meta.file_type().is_symlink() {
        return std::os::unix::fs::symlink(std::fs::read_link(source)?, target);
    }
    Err(std::io::Error::other("unsupported file type"))
}

/// Move across file systems. The first rename detaches the entry from its
/// name, so a later writer of that name is not affected.
fn move_across(source: &Path, slot: &Path) -> std::io::Result<()> {
    let detached = source.with_file_name(format!(".entropy-quarantine-{}", Uuid::new_v4()));
    std::fs::rename(source, &detached)?;
    let moved = copy_entry(&detached, slot).and_then(|()| super::remove_private_dir(&detached));
    moved.map_err(|error| {
        // A partial copy must not use space.
        let _ = super::remove_private_dir(slot);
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
