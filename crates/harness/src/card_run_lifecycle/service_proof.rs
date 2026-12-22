//! Proof that the commands of earlier controller processes have stopped, for
//! runs that the recorded confinement does not cover (ADR 0004, "Service
//! proof"). This module records and answers. It never ends a process and never
//! changes a card.

use crate::board::{Attempt, Card, CardStatus};
use crate::controller::Controller;
use std::{
    fmt, io,
    path::{Component, Path, PathBuf},
};

const RECORD: &str = "controller-instances";
const RECORD_LOCK: &str = "controller-instances.lock";
const RECORD_STAGING: &str = "controller-instances.tmp";
const HEADER: &str = "entropy-controller-instances 1";
/// An instance, or a history, with no known control group. It never matches.
const UNKNOWN: &str = "?";
const MAX_ENTRIES: usize = 8;
const MAX_RECORD_BYTES: u64 = 16 * 1024;
const MAX_GROUP_DEPTH: usize = 16;
const MAX_GROUPS: usize = 1024;

/// Where the module reads the host facts. Tests supply their own trees.
#[derive(Clone)]
pub(crate) struct Host {
    pub(crate) proc_root: PathBuf,
    pub(crate) cgroup_root: PathBuf,
    pub(crate) pid: u32,
}

impl Host {
    pub(crate) fn real() -> Self {
        Self {
            proc_root: "/proc".into(),
            cgroup_root: "/sys/fs/cgroup".into(),
            pid: std::process::id(),
        }
    }

    /// The host of a controller that opens now. It is [`Host::real`] in all
    /// production code.
    pub(crate) fn current() -> Self {
        #[cfg(test)]
        if let Some(host) = TEST_HOST.with_borrow(Clone::clone) {
            return host;
        }
        Self::real()
    }
}

#[cfg(test)]
thread_local! {
    static TEST_HOST: std::cell::RefCell<Option<Host>> = const { std::cell::RefCell::new(None) };
}

/// Run `open` with a substitute host, for this thread only.
#[cfg(test)]
pub(crate) fn with_test_host<R>(host: &Host, open: impl FnOnce() -> R) -> R {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_HOST.set(None);
        }
    }
    TEST_HOST.set(Some(host.clone()));
    let _restore = Restore;
    open()
}

/// The commands of earlier controllers are gone, as far as the checked
/// directories show. Only [`earlier_commands_gone`] makes one.
#[must_use]
#[derive(Debug)]
pub(crate) struct Proof {
    watched: Vec<PathBuf>,
}

impl Proof {
    /// True only for a directory that is inside one that the scan watched.
    pub(crate) fn covers(&self, directory: &Path) -> bool {
        resolve(directory)
            .is_ok_and(|directory| self.watched.iter().any(|w| directory.starts_with(w)))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    Unsupported,
    NoUnifiedCgroup,
    NotService { group: String },
    RecordMissing,
    RecordMalformed,
    UnknownInstance,
    OtherInstance { group: String },
    OtherProcess { pid: u32 },
    ProcessInDirectory { pid: u32, directory: PathBuf },
    ReadFailed { what: String, error: String },
}

/// One plain sentence for the operator.
impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "This platform has no service proof."),
            Self::NoUnifiedCgroup => write!(
                f,
                "The controller cannot read a unified cgroup v2 group for itself."
            ),
            Self::NotService { group } => write!(
                f,
                "The controller does not run as a systemd service (control group {group})."
            ),
            Self::RecordMissing => write!(f, "The record of controller instances is missing."),
            Self::RecordMalformed => write!(f, "The record of controller instances is damaged."),
            Self::UnknownInstance => {
                write!(f, "An earlier controller instance has no recorded service.")
            }
            Self::OtherInstance { group } => write!(
                f,
                "An earlier controller ran in a different service or session ({group})."
            ),
            Self::OtherProcess { pid } => {
                write!(
                    f,
                    "Another process is in the controller service (process {pid})."
                )
            }
            Self::ProcessInDirectory { pid, directory } => write!(
                f,
                "Another process is working in {} (process {pid}).",
                directory.display()
            ),
            Self::ReadFailed { what, error } => write!(f, "Cannot read {what}: {error}."),
        }
    }
}

/// The directories, outside the scratch root, that an open attempt can work
/// in. Every other checkout of a run is under the scratch root.
pub(super) fn attempt_directories(
    controller: &Controller,
    card: &Card,
    attempt: &Attempt,
) -> Result<Vec<PathBuf>, String> {
    let err = |e: crate::board::BoardError| e.to_string();
    let worktree = controller
        .forge
        .worktree_get(&card.id)?
        .map(|row| PathBuf::from(row.0));
    let automatic = !controller
        .board
        .autonomous_run_sessions(&attempt.id)
        .map_err(err)?
        .is_empty();
    // A card can keep a worktree from an earlier run while a manual run works
    // in the enrolled directory. Only an automatic run never does that.
    let project = if worktree.is_none() || !automatic {
        let project = controller.board.project(&card.project_id).map_err(err)?;
        controller.workspace_root(&project)?
    } else {
        None
    };
    Ok(worktree.into_iter().chain(project).collect())
}

fn open_attempts(
    controller: &Controller,
    mut visit: impl FnMut(&Card, &Attempt) -> Result<(), String>,
) -> Result<(), String> {
    let err = |e: crate::board::BoardError| e.to_string();
    for project in controller.board.projects().map_err(err)? {
        for card in controller.board.cards(&project.id).map_err(err)? {
            for attempt in controller.board.attempts(&card.id).map_err(err)? {
                if attempt.finished_at.is_none() {
                    visit(&card, &attempt)?;
                }
            }
        }
    }
    Ok(())
}

/// The proof for one controller start. The caller holds the state lock alone
/// and has started no process that still runs.
pub(crate) fn prove_at_start(controller: &Controller, host: &Host) -> Result<Proof, Reason> {
    let mut watched = Vec::new();
    let listed = open_attempts(controller, |card, attempt| {
        if card.status == CardStatus::Running {
            watched.extend(attempt_directories(controller, card, attempt)?);
        }
        Ok(())
    });
    let needed = !watched.is_empty();
    // Last, so that a refusal names the more specific directory.
    watched.push(crate::types::scratch_root());
    let proof = listed
        .map_err(|error| read_failed("the open attempts", error))
        .and_then(|()| earlier_commands_gone(&controller.dir, host, &watched));
    if let (true, Err(reason)) = (needed, &proof) {
        eprintln!("No proof that the commands of an earlier controller stopped: {reason}");
    }
    proof
}

/// Call after a completed recovery, with the lock still held alone.
pub(crate) fn settle_record(controller: &Controller, host: &Host, proof: &Result<Proof, Reason>) {
    let mut open = 0;
    // An attempt list that cannot be read counts as open.
    if proof.is_err()
        && open_attempts(controller, |_, _| {
            open += 1;
            Ok(())
        })
        .is_err()
    {
        open += 1;
    }
    if let Err(error) = reset_after_recovery(&controller.dir, host, proof.as_ref().ok(), open) {
        eprintln!("Could not reset the record of controller instances: {error}");
    }
}

/// Add this process to the record. Call it on every open, while the state lock
/// is held, before the controller can start a command. On an error the open
/// must fail: an instance that is not recorded would be invisible to the proof.
///
/// Callers hold the state lock shared, so two can be here at the same time.
/// Each holds [`RECORD_LOCK`] exclusively from its read to its rename, so
/// neither can replace the record without the entry of the other.
pub(crate) fn record_instance(state_dir: &Path, host: &Host) -> io::Result<()> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let _lock = lock_record(state_dir)?;
    let own = own_entry(host);
    let mut entries = match read_record(state_dir) {
        Ok(entries) if entries.contains(&own) => return Ok(()),
        Ok(entries) => entries,
        // A new file cannot say who held the directory before. This also
        // replaces a record that this user cannot read.
        Err(_) => vec![UNKNOWN.into()],
    };
    if !entries.contains(&own) {
        entries.push(own.clone());
    }
    if entries.len() > MAX_ENTRIES || render(&entries).len() as u64 > MAX_RECORD_BYTES {
        entries = vec![UNKNOWN.into(), own];
    }
    write_record(state_dir, &entries)
}

/// Replace the record with this process only. Only the exclusive lock holder
/// can call it, after a completed recovery. It changes nothing when there is no
/// proof and an attempt is still open, because that attempt can belong to an
/// instance that the record names.
pub(crate) fn reset_after_recovery(
    state_dir: &Path,
    host: &Host,
    proof: Option<&Proof>,
    open_attempts: usize,
) -> io::Result<()> {
    if !cfg!(target_os = "linux") || (proof.is_none() && open_attempts > 0) {
        return Ok(());
    }
    let _lock = lock_record(state_dir)?;
    let entries = [own_entry(host)];
    if read_record(state_dir).is_ok_and(|current| current == entries) {
        return Ok(());
    }
    write_record(state_dir, &entries)
}

/// The proof. Call it while the state lock is held exclusively and before the
/// controller starts a process. `watched` holds absolute paths.
pub(crate) fn earlier_commands_gone(
    state_dir: &Path,
    host: &Host,
    watched: &[PathBuf],
) -> Result<Proof, Reason> {
    if !cfg!(target_os = "linux") {
        return Err(Reason::Unsupported);
    }
    let group = own_group(host)?;
    if !group
        .rsplit('/')
        .next()
        .is_some_and(|name| name.ends_with(".service"))
    {
        return Err(Reason::NotService { group });
    }
    if let Some(other) = read_record(state_dir)?.into_iter().find(|e| *e != group) {
        return Err(if other == UNKNOWN {
            Reason::UnknownInstance
        } else {
            Reason::OtherInstance { group: other }
        });
    }
    group_holds_only_self(host, &group)?;
    let watched = watched
        .iter()
        .map(|directory| {
            resolve(directory).map_err(|error| read_failed(directory.display(), error))
        })
        .collect::<Result<Vec<_>, _>>()?;
    nothing_works_in(host, &watched)?;
    Ok(Proof { watched })
}

fn read_failed(what: impl fmt::Display, error: impl fmt::Display) -> Reason {
    Reason::ReadFailed {
        what: what.to_string(),
        error: error.to_string(),
    }
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    use io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// The path of the single line of a unified hierarchy. Version 1 and hybrid
/// layouts have other lines.
fn own_group(host: &Host) -> Result<String, Reason> {
    let path = host.proc_root.join("self/cgroup");
    let bytes = read_bounded(&path, MAX_RECORD_BYTES / 4)
        .map_err(|error| read_failed(path.display(), error))?;
    let text = String::from_utf8(bytes).map_err(|_| Reason::NoUnifiedCgroup)?;
    let mut lines = text.lines();
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err(Reason::NoUnifiedCgroup);
    };
    line.strip_prefix("0::")
        .filter(|group| {
            group.starts_with('/') && !group.split('/').any(|part| part == "." || part == "..")
        })
        .map(str::to_owned)
        .ok_or(Reason::NoUnifiedCgroup)
}

fn own_entry(host: &Host) -> String {
    own_group(host).unwrap_or_else(|_| UNKNOWN.into())
}

fn lock_record(state_dir: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    options.write(true).create(true).truncate(false);
    let file = crate::owner_only::open_private(&state_dir.join(RECORD_LOCK), &mut options)?;
    file.lock()?;
    Ok(file)
}

fn render(entries: &[String]) -> String {
    let mut text = format!("{HEADER}\n");
    for entry in entries {
        text.push_str(entry);
        text.push('\n');
    }
    text.push_str(&format!("end {}\n", entries.len()));
    text
}

/// The last line counts the entries, so that a cut record does not parse.
fn parse_record(text: &str) -> Option<Vec<String>> {
    let mut lines = text.strip_suffix('\n')?.split('\n');
    if lines.next()? != HEADER {
        return None;
    }
    let count: usize = lines.next_back()?.strip_prefix("end ")?.parse().ok()?;
    let entries: Vec<String> = lines.map(str::to_owned).collect();
    let valid = count > 0
        && count == entries.len()
        && entries.iter().all(|e| e == UNKNOWN || e.starts_with('/'));
    valid.then_some(entries)
}

fn read_record(state_dir: &Path) -> Result<Vec<String>, Reason> {
    let path = state_dir.join(RECORD);
    let bytes = read_bounded(&path, MAX_RECORD_BYTES).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => Reason::RecordMissing,
        io::ErrorKind::FileTooLarge => Reason::RecordMalformed,
        _ => read_failed(path.display(), error),
    })?;
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(parse_record)
        .ok_or(Reason::RecordMalformed)
}

/// Write a new file and rename it over the record. The caller holds the record
/// lock, so the staging name has one writer.
fn write_record(state_dir: &Path, entries: &[String]) -> io::Result<()> {
    use io::Write;
    let staging = state_dir.join(RECORD_STAGING);
    match std::fs::remove_file(&staging) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    let mut file = crate::owner_only::create_private(&staging, &mut options)?;
    file.write_all(render(entries).as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&staging, state_dir.join(RECORD))?;
    #[cfg(unix)]
    std::fs::File::open(state_dir)?.sync_all()?;
    Ok(())
}

/// Every `cgroup.procs` at and below the group. Symbolic links are not
/// followed.
fn group_holds_only_self(host: &Host, group: &str) -> Result<(), Reason> {
    let top = host.cgroup_root.join(group.trim_start_matches('/'));
    let mut pending = vec![(top.clone(), 0)];
    let mut groups = 0;
    while let Some((directory, depth)) = pending.pop() {
        groups += 1;
        if groups > MAX_GROUPS || depth > MAX_GROUP_DEPTH {
            return Err(read_failed(top.display(), "too many control groups"));
        }
        let procs = directory.join("cgroup.procs");
        let bytes =
            read_bounded(&procs, 1 << 20).map_err(|error| read_failed(procs.display(), error))?;
        let mut found_self = false;
        for line in String::from_utf8_lossy(&bytes).lines() {
            let pid: u32 = line
                .parse()
                .map_err(|error| read_failed(procs.display(), error))?;
            if pid != host.pid {
                return Err(Reason::OtherProcess { pid });
            }
            found_self = true;
        }
        // Without this process, the path does not lead to its own group.
        if depth == 0 && !found_self {
            return Err(read_failed(
                procs.display(),
                "the controller is not in the list",
            ));
        }
        let failed = |error| read_failed(directory.display(), error);
        for entry in std::fs::read_dir(&directory).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            if entry.file_type().map_err(failed)?.is_dir() {
                pending.push((entry.path(), depth + 1));
            }
        }
    }
    Ok(())
}

/// No other process has its working directory inside a watched directory.
fn nothing_works_in(host: &Host, watched: &[PathBuf]) -> Result<(), Reason> {
    let failed = |error| read_failed(host.proc_root.display(), error);
    for entry in std::fs::read_dir(&host.proc_root).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == host.pid {
            continue;
        }
        let link = entry.path().join("cwd");
        let cwd = match std::fs::read_link(&link) {
            Ok(cwd) => cwd,
            // Another user's process, or one that ended during the scan.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                ) || ended(&error) =>
            {
                continue
            }
            Err(error) => return Err(read_failed(link.display(), error)),
        };
        let cwd = without_deleted_mark(cwd);
        // The kernel path and, for a path through a link, the resolved one.
        let resolved = resolve(&cwd).ok();
        if let Some(directory) = watched.iter().find(|watched| {
            cwd.starts_with(watched) || resolved.as_ref().is_some_and(|r| r.starts_with(watched))
        }) {
            return Err(Reason::ProcessInDirectory {
                pid,
                directory: directory.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn ended(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ESRCH)
}

#[cfg(not(target_os = "linux"))]
fn ended(_: &io::Error) -> bool {
    false
}

/// The kernel adds this mark to the link of a removed directory.
#[cfg(unix)]
fn without_deleted_mark(path: PathBuf) -> PathBuf {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    match path.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
        Some(bytes) => std::ffi::OsString::from_vec(bytes.to_vec()).into(),
        None => path,
    }
}

#[cfg(not(unix))]
fn without_deleted_mark(path: PathBuf) -> PathBuf {
    path
}

/// The canonical form of an absolute path. The part that does not exist stays
/// as written.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an absolute path",
        ));
    }
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        match existing.canonicalize() {
            Ok(mut resolved) => {
                resolved.extend(missing.iter().rev());
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (existing.file_name(), existing.parent()) else {
                    return Err(error);
                };
                missing.push(name);
                existing = parent;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const SERVICE: &str =
        "/user.slice/user-1000.slice/user@1000.service/app.slice/entropy-live.service";
    const SELF: u32 = 100;

    struct Fixture {
        root: PathBuf,
        state: PathBuf,
        work: PathBuf,
        host: Host,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Fixture {
        /// The live layout, with a clean record of one earlier instance.
        fn new() -> Self {
            let root = crate::types::scratch_root()
                .join(format!("service-proof-{}", uuid::Uuid::new_v4()));
            let state = root.join("state");
            let work = root.join("work/wt-card");
            std::fs::create_dir_all(&state).unwrap();
            std::fs::create_dir_all(&work).unwrap();
            let host = Host {
                proc_root: root.join("proc"),
                cgroup_root: root.join("cgroup"),
                pid: SELF,
            };
            let fixture = Self {
                root,
                state,
                work: work.canonicalize().unwrap(),
                host,
            };
            fixture.own_group(&format!("0::{SERVICE}\n"));
            fixture.group(SERVICE, &[SELF]);
            fixture.process(SELF, Path::new("/"));
            reset_after_recovery(&fixture.state, &fixture.host, None, 0).unwrap();
            fixture
        }

        fn own_group(&self, lines: &str) {
            let dir = self.host.proc_root.join("self");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("cgroup"), lines).unwrap();
        }

        fn group(&self, group: &str, pids: &[u32]) {
            let dir = self.host.cgroup_root.join(group.trim_start_matches('/'));
            std::fs::create_dir_all(&dir).unwrap();
            let procs: String = pids.iter().map(|pid| format!("{pid}\n")).collect();
            std::fs::write(dir.join("cgroup.procs"), procs).unwrap();
        }

        fn process(&self, pid: u32, cwd: &Path) {
            let dir = self.host.proc_root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            symlink(cwd, dir.join("cwd")).unwrap();
        }

        fn prove(&self) -> Result<Proof, Reason> {
            earlier_commands_gone(&self.state, &self.host, std::slice::from_ref(&self.work))
        }

        fn refused(&self) -> Reason {
            self.prove().expect_err("no proof expected")
        }

        fn record(&self) -> String {
            std::fs::read_to_string(self.state.join(RECORD)).unwrap()
        }

        fn entries(&self) -> Vec<String> {
            parse_record(&self.record()).expect("readable record")
        }
    }

    #[test]
    fn holds_for_the_live_layout() {
        let f = Fixture::new();
        record_instance(&f.state, &f.host).unwrap();
        f.process(7, Path::new("/"));
        let proof = f.prove().expect("proof");
        assert!(proof.covers(&f.work));
        assert!(proof.covers(&f.work.join("src")));
        assert!(!proof.covers(&f.root.join("elsewhere")));
        assert!(!proof.covers(Path::new("relative")));
        let mode = std::fs::metadata(f.state.join(RECORD))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_scope_is_no_proof() {
        let f = Fixture::new();
        let scope = "/user.slice/user-1000.slice/session-3.scope";
        f.own_group(&format!("0::{scope}\n"));
        f.group(scope, &[SELF]);
        assert_eq!(
            f.refused(),
            Reason::NotService {
                group: scope.into()
            }
        );
        for other in ["/", "/user.slice"] {
            f.own_group(&format!("0::{other}\n"));
            assert_eq!(
                f.refused(),
                Reason::NotService {
                    group: other.into()
                }
            );
        }
    }

    #[test]
    fn v1_hybrid_and_unsafe_groups_are_no_proof() {
        let f = Fixture::new();
        for lines in [
            format!("1:name=systemd:{SERVICE}\n"),
            format!("12:pids:{SERVICE}\n0::{SERVICE}\n"),
            "0::/a/../b.service\n".to_string(),
            "0::relative.service\n".to_string(),
            String::new(),
        ] {
            f.own_group(&lines);
            assert_eq!(f.refused(), Reason::NoUnifiedCgroup, "{lines:?}");
        }
        std::fs::remove_file(f.host.proc_root.join("self/cgroup")).unwrap();
        assert!(matches!(f.refused(), Reason::ReadFailed { .. }));
    }

    #[test]
    fn a_second_process_in_the_service_is_no_proof() {
        let f = Fixture::new();
        f.group(SERVICE, &[SELF, 101]);
        assert_eq!(f.refused(), Reason::OtherProcess { pid: 101 });
    }

    #[test]
    fn a_process_in_a_child_group_is_no_proof() {
        let f = Fixture::new();
        f.group(&format!("{SERVICE}/a/b"), &[102]);
        f.group(&format!("{SERVICE}/a"), &[]);
        assert_eq!(f.refused(), Reason::OtherProcess { pid: 102 });
    }

    #[test]
    fn a_group_that_cannot_be_read_is_no_proof() {
        let f = Fixture::new();
        std::fs::create_dir_all(
            f.host
                .cgroup_root
                .join(SERVICE.trim_start_matches('/'))
                .join("child"),
        )
        .unwrap();
        assert!(matches!(f.refused(), Reason::ReadFailed { .. }));
        // The group must list this process, or the mapping is wrong.
        let f = Fixture::new();
        f.group(SERVICE, &[]);
        assert!(matches!(f.refused(), Reason::ReadFailed { .. }));
    }

    #[test]
    fn an_instance_from_another_group_is_no_proof() {
        let f = Fixture::new();
        let other = "/user.slice/session-4.scope";
        f.own_group(&format!("0::{other}\n"));
        record_instance(&f.state, &f.host).unwrap();
        f.own_group(&format!("0::{SERVICE}\n"));
        record_instance(&f.state, &f.host).unwrap();
        assert_eq!(
            f.refused(),
            Reason::OtherInstance {
                group: other.into()
            }
        );
    }

    #[test]
    fn an_instance_that_cannot_read_its_group_never_matches() {
        let f = Fixture::new();
        f.own_group("1:cpu:/\n");
        record_instance(&f.state, &f.host).unwrap();
        f.own_group(&format!("0::{SERVICE}\n"));
        assert_eq!(f.refused(), Reason::UnknownInstance);
    }

    #[test]
    fn a_missing_record_is_no_proof_also_after_the_next_open() {
        let f = Fixture::new();
        std::fs::remove_file(f.state.join(RECORD)).unwrap();
        assert_eq!(f.refused(), Reason::RecordMissing);
        record_instance(&f.state, &f.host).unwrap();
        assert_eq!(f.refused(), Reason::UnknownInstance);
    }

    #[test]
    fn a_malformed_or_truncated_record_is_no_proof() {
        let f = Fixture::new();
        let good = f.record();
        let mut bad = vec![
            String::new(),
            "junk".into(),
            format!("{HEADER}\nrelative\nend 1\n"),
            format!("{HEADER}\n{SERVICE}\nend 2\n"),
            format!("{HEADER}\nend 0\n"),
        ];
        // A crash in the middle of a write can leave any prefix.
        bad.extend((0..good.len()).map(|end| good[..end].to_string()));
        for text in bad {
            std::fs::write(f.state.join(RECORD), &text).unwrap();
            assert_eq!(f.refused(), Reason::RecordMalformed, "{text:?}");
            record_instance(&f.state, &f.host).unwrap();
            assert_eq!(f.refused(), Reason::UnknownInstance, "{text:?}");
        }
    }

    #[test]
    fn a_staging_file_from_a_crash_is_replaced() {
        let f = Fixture::new();
        std::fs::write(f.state.join(RECORD_STAGING), "half").unwrap();
        f.own_group("0::/other.scope\n");
        record_instance(&f.state, &f.host).unwrap();
        assert_eq!(f.entries(), [SERVICE, "/other.scope"]);
    }

    #[test]
    fn an_unreadable_record_is_replaced_and_gives_no_proof() {
        let f = Fixture::new();
        std::fs::set_permissions(f.state.join(RECORD), std::fs::Permissions::from_mode(0)).unwrap();
        record_instance(&f.state, &f.host).unwrap();
        // Root can read the file; the test then has nothing to show.
        if f.entries().len() == 2 {
            assert_eq!(f.refused(), Reason::UnknownInstance);
        }
    }

    #[test]
    fn a_process_that_works_in_a_watched_directory_is_no_proof() {
        for inside in ["", "src/deep"] {
            let f = Fixture::new();
            let cwd = f.work.join(inside);
            std::fs::create_dir_all(&cwd).unwrap();
            f.process(200, &cwd);
            assert_eq!(
                f.refused(),
                Reason::ProcessInDirectory {
                    pid: 200,
                    directory: f.work.clone()
                }
            );
        }
    }

    #[test]
    fn a_symlink_cannot_hide_a_process() {
        // The process side is a link.
        let f = Fixture::new();
        symlink(&f.work, f.root.join("link")).unwrap();
        f.process(200, &f.root.join("link"));
        assert!(matches!(
            f.refused(),
            Reason::ProcessInDirectory { pid: 200, .. }
        ));
        // The watched side is a link.
        let f = Fixture::new();
        symlink(&f.work, f.root.join("link")).unwrap();
        f.process(200, &f.work);
        let refused = earlier_commands_gone(&f.state, &f.host, &[f.root.join("link")]);
        assert!(matches!(
            refused,
            Err(Reason::ProcessInDirectory { pid: 200, .. })
        ));
    }

    #[test]
    fn a_removed_directory_still_counts() {
        let f = Fixture::new();
        std::fs::remove_dir(&f.work).unwrap();
        let mut gone = f.work.clone().into_os_string();
        gone.push(" (deleted)");
        f.process(200, Path::new(&gone));
        assert!(matches!(
            f.refused(),
            Reason::ProcessInDirectory { pid: 200, .. }
        ));
    }

    #[test]
    fn unreadable_and_vanished_links_are_ignored() {
        let f = Fixture::new();
        f.process(200, &f.work);
        let locked = f.host.proc_root.join("200");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0)).unwrap();
        // Root can read the link; the test then has nothing to show.
        let denied = std::fs::read_link(locked.join("cwd")).is_err();
        std::fs::create_dir_all(f.host.proc_root.join("201")).unwrap();
        let proof = f.prove();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        if denied {
            assert!(proof.is_ok(), "{proof:?}");
        }
    }

    #[test]
    fn the_own_working_directory_does_not_count() {
        let f = Fixture::new();
        std::fs::remove_file(f.host.proc_root.join("100/cwd")).unwrap();
        symlink(&f.work, f.host.proc_root.join("100/cwd")).unwrap();
        assert!(f.prove().is_ok());
    }

    #[test]
    fn a_reset_leaves_one_entry() {
        let f = Fixture::new();
        record_instance(&f.state, &f.host).unwrap();
        record_instance(&f.state, &f.host).unwrap();
        assert_eq!(f.entries(), [SERVICE]);
        let proof = f.prove().expect("proof");
        f.own_group("0::/user.slice/other.scope\n");
        record_instance(&f.state, &f.host).unwrap();
        assert_eq!(f.entries().len(), 2);
        f.own_group(&format!("0::{SERVICE}\n"));
        reset_after_recovery(&f.state, &f.host, Some(&proof), 3).unwrap();
        assert_eq!(f.entries(), [SERVICE]);
    }

    #[test]
    fn a_reset_without_proof_keeps_the_record_while_an_attempt_is_open() {
        let f = Fixture::new();
        let other = "/user.slice/other.scope";
        f.own_group(&format!("0::{other}\n"));
        record_instance(&f.state, &f.host).unwrap();
        f.own_group(&format!("0::{SERVICE}\n"));
        reset_after_recovery(&f.state, &f.host, None, 1).unwrap();
        assert_eq!(
            f.refused(),
            Reason::OtherInstance {
                group: other.into()
            }
        );
        reset_after_recovery(&f.state, &f.host, None, 0).unwrap();
        assert!(f.prove().is_ok());
    }

    #[test]
    fn concurrent_appends_lose_no_entry() {
        let f = Fixture::new();
        let hosts: Vec<Host> = (0..MAX_ENTRIES - 1)
            .map(|n| {
                let proc_root = f.root.join(format!("proc{n}"));
                std::fs::create_dir_all(proc_root.join("self")).unwrap();
                std::fs::write(proc_root.join("self/cgroup"), format!("0::/s{n}.scope\n")).unwrap();
                Host {
                    proc_root,
                    cgroup_root: f.host.cgroup_root.clone(),
                    pid: SELF,
                }
            })
            .collect();
        std::thread::scope(|scope| {
            for host in &hosts {
                scope.spawn(|| {
                    for _ in 0..20 {
                        record_instance(&f.state, host).unwrap();
                    }
                });
            }
        });
        assert_eq!(f.entries().len(), MAX_ENTRIES);
    }

    #[test]
    fn a_record_past_the_bound_fails_closed() {
        let f = Fixture::new();
        for n in 0..MAX_ENTRIES {
            f.own_group(&format!("0::/s{n}.scope\n"));
            record_instance(&f.state, &f.host).unwrap();
        }
        f.own_group(&format!("0::{SERVICE}\n"));
        assert_eq!(
            f.entries(),
            [UNKNOWN, &format!("/s{}.scope", MAX_ENTRIES - 1)]
        );
        assert_eq!(f.refused(), Reason::UnknownInstance);
        let long = format!(
            "{HEADER}\n/{}\nend 1\n",
            "a".repeat(MAX_RECORD_BYTES as usize)
        );
        std::fs::write(f.state.join(RECORD), long).unwrap();
        assert_eq!(f.refused(), Reason::RecordMalformed);
    }

    #[test]
    fn the_real_host_answers() {
        let f = Fixture::new();
        let host = Host::real();
        record_instance(&f.state, &host).unwrap();
        let _ = earlier_commands_gone(&f.state, &host, std::slice::from_ref(&f.work));
    }
}
