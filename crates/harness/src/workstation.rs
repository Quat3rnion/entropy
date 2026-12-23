//! Private overlay copies isolate concurrent runs. Only the merge changes the
//! base layer. The shared home and cache writes use a separate flock.

use crate::sandbox::{Sandbox, WorkstationSettings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

const MAX_ENTRIES: usize = 100_000;
const ENTRY_WARNING: usize = MAX_ENTRIES / 5 * 4;
const MAX_DEPTH: usize = 100;
const MIN_MERGE_LIMIT: u64 = 8 * 1024 * 1024;
const RESTORE_PENDING: &str = "restore-pending";
pub(crate) const RESTORE_BUSY: &str =
    "The workstation is in use. Wait for its runs and commands to finish.";
pub(crate) const RESTORE_UNKNOWN: &str = "An earlier restore did not finish. Ask the controller host administrator to check the workstation.";
pub(crate) const RESTORE_ALREADY_RECORDED: &str =
    "This restore request was already recorded. It will not run again.";
pub(crate) const SNAPSHOT_NOT_FOUND: &str = "Snapshot not found for this workstation.";

#[derive(Clone)]
pub(crate) struct Workstation {
    dir: PathBuf,
    project: String,
    agent: String,
    home_mount: PathBuf,
    quota: u64,
}

pub(crate) struct Run {
    workstation: Workstation,
    _activity: WorkstationLock,
    dir: Option<PathBuf>,
    base: Tree,
    generation: String,
    merged: Mutex<bool>,
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    id: String,
    created_at: chrono::DateTime<chrono::Utc>,
    size_bytes: u64,
    scope: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestoreRequest {
    pub(crate) id: String,
    pub(crate) request_id: uuid::Uuid,
}

#[derive(Serialize)]
pub(crate) struct Summary {
    project: String,
    agent: String,
    home_bytes: u64,
    overlay_bytes: u64,
    quota_bytes: u64,
    overlay_available: bool,
    terminals: Vec<crate::terminal::Summary>,
    conflicts: Vec<String>,
}

pub(crate) fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
}

fn host(program: &str) -> Command {
    let mut command = Command::new("/usr/bin/timeout");
    command
        .env_clear()
        .args(["--kill-after=1s", "30s", program]);
    command
}

fn du(path: &Path) -> Result<u64, String> {
    let output = Command::new("/usr/bin/timeout")
        .env_clear()
        .args([
            "--kill-after=1s",
            "3s",
            "/usr/bin/du",
            "-s",
            "--apparent-size",
            "--block-size=1",
            "--",
        ])
        .arg(path)
        .stderr(Stdio::null())
        .output()
        .map_err(error)?;
    if !output.status.success() {
        return Err("could not measure workstation within the limit".into());
    }
    String::from_utf8_lossy(&output.stdout)
        .split('\t')
        .next()
        .and_then(|size| size.parse().ok())
        .ok_or_else(|| "could not read workstation size".into())
}

fn copy(source: &Path, dest: &Path) -> Result<(), String> {
    let status = host("/usr/bin/cp")
        .args(["-a", "--reflink=auto", "--"])
        .arg(source)
        .arg(dest)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(error)?;
    if status.success() {
        Ok(())
    } else {
        Err("could not copy workstation overlay within the limit".into())
    }
}

pub(crate) struct WorkstationLock(File);

impl Drop for WorkstationLock {
    fn drop(&mut self) {
        // A concurrent spawn can retain the open file description until
        // exec. Release our flock now rather than waiting for the last close.
        let _ = self.0.unlock();
    }
}

fn flock(path: &Path, mode: libc::c_int) -> io::Result<WorkstationLock> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), mode) } == 0 {
            return Ok(WorkstationLock(file));
        }
        let err = io::Error::last_os_error();
        if err.kind() != ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn lock(path: &Path) -> Result<WorkstationLock, String> {
    flock(path, libc::LOCK_EX).map_err(error)
}

fn try_exclusive(path: &Path) -> Result<WorkstationLock, String> {
    flock(path, libc::LOCK_EX | libc::LOCK_NB).map_err(|err| {
        if err.kind() == ErrorKind::WouldBlock {
            RESTORE_BUSY.into()
        } else {
            error(err)
        }
    })
}

fn valid_snapshot_id(id: &str) -> bool {
    id.strip_prefix("ws-")
        .and_then(|suffix| uuid::Uuid::parse_str(suffix).ok())
        .is_some_and(|uuid| id == format!("ws-{uuid}"))
}

fn component(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > crate::agents::MAX_NAME_BYTES {
        return Err("invalid workstation project or agent name".into());
    }
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        Ok(value.into())
    } else {
        Ok(format!(
            "~{}",
            value
                .bytes()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ))
    }
}

impl Workstation {
    pub(crate) fn open(
        state: &Path,
        project: &str,
        agent: &str,
        config: &WorkstationSettings,
        create: bool,
    ) -> Result<Self, String> {
        let state = state.canonicalize().map_err(error)?;
        let part = component(agent)?;
        let dir = state
            .join("workstations")
            .join(component(project)?)
            .join(&part);
        if create {
            private_dir(&dir).map_err(error)?;
            let _guard = lock(&dir.join("base.lock"))?;
            check_restore_pending(&dir)?;
            private_dir(&dir.join("home")).map_err(error)?;
            let inbox = dir.join("home/inbox");
            if inbox
                .symlink_metadata()
                .is_err_and(|err| err.kind() == ErrorKind::NotFound)
            {
                private_dir(&inbox).map_err(error)?;
            }
            private_dir(&dir.join("runs")).map_err(error)?;
            if !dir.join("identity").exists() {
                fs::write(dir.join("identity"), agent).map_err(error)?;
            }
            if !dir.join("upper").is_dir() {
                seed(&dir.join("upper"))?;
            }
        } else if !dir.join("identity").is_file() {
            return Err("workstation not found".into());
        }
        Ok(Self {
            dir,
            project: project.into(),
            agent: agent.into(),
            home_mount: Path::new("/home").join(part),
            quota: config.quota_bytes,
        })
    }

    pub(crate) fn begin(&self, sandbox: &Sandbox, reset_overlay: bool) -> Result<Run, String> {
        let activity = flock(&self.dir.join("activity.lock"), libc::LOCK_SH).map_err(error)?;
        let _home = self.home_lock()?;
        let _lock = lock(&self.dir.join("base.lock"))?;
        if reset_overlay {
            self.reset_overlay()?;
        }
        self.ensure_quota(&self.dir.join("upper"))?;
        let generation = self.generation();
        if !sandbox.overlay_available(&self.dir) {
            return Ok(Run {
                workstation: self.clone(),
                _activity: activity,
                dir: None,
                generation,
                base: Tree::new(),
                merged: Mutex::new(false),
            });
        }
        let dir = self.dir.join("runs").join(uuid::Uuid::new_v4().to_string());
        private_dir(&dir.join("work")).map_err(error)?;
        let result = (|| {
            let base = tree(&self.dir.join("upper"), self.quota)?;
            copy(&self.dir.join("upper"), &dir.join("upper"))?;
            Ok(Run {
                workstation: self.clone(),
                _activity: activity,
                dir: Some(dir.clone()),
                base,
                generation,
                merged: Mutex::new(false),
            })
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(dir);
        }
        result
    }

    fn generation(&self) -> String {
        fs::read_to_string(self.dir.join("generation")).unwrap_or_default()
    }

    fn reset_overlay(&self) -> Result<(), String> {
        fs::write(
            self.dir.join("generation"),
            uuid::Uuid::new_v4().to_string(),
        )
        .map_err(error)?;
        replace_dir(&self.dir, "upper", seed)?;
        let _ = fs::remove_file(self.dir.join("quota-blocked"));
        let _ = fs::remove_file(self.dir.join("conflicts.json"));
        Ok(())
    }

    pub(crate) fn reset(&self, part: &str) -> Result<(), String> {
        let _home = self.home_lock()?;
        let _guard = lock(&self.dir.join("base.lock"))?;
        if !matches!(part, "all" | "home" | "overlay") {
            return Err("part must be overlay, home, or all".into());
        }
        if matches!(part, "all" | "overlay") {
            self.reset_overlay()?;
        }
        if matches!(part, "all" | "home") {
            replace_dir(&self.dir, "home", |home| {
                private_dir(&home.join("inbox")).map_err(error)
            })?;
        }
        Ok(())
    }

    pub(crate) fn prune(&self) -> Result<(), String> {
        let _guard = self.home_lock()?;
        let home = self.dir.join("home");
        for part in [
            ".cargo/registry",
            ".cargo/git",
            ".npm/_cacache",
            ".cache/pip",
        ] {
            let path = home.join(part);
            match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() && path.canonicalize().ok().as_ref() == Some(&path) => {
                    fs::remove_dir_all(path).map_err(error)?;
                }
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(error(err)),
            }
        }
        Ok(())
    }

    pub(crate) fn snapshot(&self, state: &Path) -> Result<String, String> {
        let _home = self.home_lock()?;
        let _guard = lock(&self.dir.join("base.lock"))?;
        let root = state.join("workstation-snapshots");
        private_dir(&root).map_err(error)?;
        let markers = self.dir.join("snapshots");
        private_dir(&markers).map_err(error)?;
        let id = format!("ws-{}", uuid::Uuid::new_v4());
        let dest = root.join(format!("{id}.tar"));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&dest)
            .map_err(error)?;
        let result = host("/usr/bin/tar")
            .args(["--xattrs", "--format=pax", "-cf", "-", "-C"])
            .arg(&self.dir)
            .args(["home", "upper"])
            .stdout(file.try_clone().map_err(error)?)
            .stderr(Stdio::null())
            .status()
            .map_err(error);
        let result = result
            .and_then(|status| {
                status.success().then_some(()).ok_or_else(|| {
                    "Could not snapshot the workstation within the time limit.".into()
                })
            })
            .and_then(|()| {
                file.sync_all().map_err(error)?;
                File::open(&root)
                    .and_then(|dir| dir.sync_all())
                    .map_err(error)?;
                // Publish the archive only for this workstation. Old archives lack
                // this binding and cannot be selected by the API.
                File::create_new(markers.join(&id)).map_err(error)?;
                File::open(&markers)
                    .and_then(|dir| dir.sync_all())
                    .map_err(error)
            });
        if result.is_err() {
            let _ = fs::remove_file(markers.join(&id));
            let _ = fs::remove_file(dest);
        }
        result.map(|()| id)
    }

    fn snapshot_file(&self, state: &Path, id: &str) -> Result<File, String> {
        if !valid_snapshot_id(id) || !self.dir.join("snapshots").join(id).is_file() {
            return Err(SNAPSHOT_NOT_FOUND.into());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(
                state
                    .join("workstation-snapshots")
                    .join(format!("{id}.tar")),
            )
            .map_err(|err| {
                if err.kind() == ErrorKind::NotFound {
                    SNAPSHOT_NOT_FOUND.into()
                } else {
                    error(err)
                }
            })?;
        if !file.metadata().map_err(error)?.is_file() {
            return Err(SNAPSHOT_NOT_FOUND.into());
        }
        Ok(file)
    }

    pub(crate) fn snapshots(&self, state: &Path) -> Result<Vec<Snapshot>, String> {
        let dirs = match fs::read_dir(self.dir.join("snapshots")) {
            Ok(dirs) => dirs,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(error(err)),
        };
        let mut snapshots = Vec::new();
        for entry in dirs {
            let Ok(id) = entry.map_err(error)?.file_name().into_string() else {
                continue;
            };
            let file = match self.snapshot_file(state, &id) {
                Ok(file) => file,
                Err(err) if err == SNAPSHOT_NOT_FOUND => continue,
                Err(err) => return Err(err),
            };
            let metadata = file.metadata().map_err(error)?;
            snapshots.push(Snapshot {
                id,
                created_at: metadata.modified().map_err(error)?.into(),
                size_bytes: metadata.len(),
                scope: "home_and_overlay",
            });
        }
        snapshots.sort_unstable_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        Ok(snapshots)
    }

    pub(crate) fn restore(
        &self,
        state: &Path,
        effects: &crate::effect::EffectLedger,
        request: &RestoreRequest,
    ) -> Result<(), String> {
        use rustix::fs::{renameat_with, RenameFlags, CWD};

        let archive = self.snapshot_file(state, &request.id)?;
        // Hold the exclusive activity lock through the swap. The shared form
        // is held for each Run, including time between shell commands.
        let _activity = try_exclusive(&self.dir.join("activity.lock"))?;
        let _home = try_exclusive(&self.dir.join("home.lock"))?;
        let _base = lock(&self.dir.join("base.lock"))?;
        check_restore_pending(&self.dir)?;
        let request_id = request.request_id.to_string();
        let key = crate::effect::effect_key(&[
            "workstation.restore",
            &self.project,
            &self.agent,
            &request_id,
        ]);
        if effects.get(&key)?.is_some() {
            return Err(RESTORE_ALREADY_RECORDED.into());
        }
        let stage = self.dir.join(RESTORE_PENDING);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&stage)
            .map_err(error)?;
        let exchange = |part| {
            renameat_with(
                CWD,
                stage.join(part),
                CWD,
                self.dir.join(part),
                RenameFlags::EXCHANGE,
            )
            .map_err(error)
        };
        // A crash after the first exchange leaves the prior directories in
        // staging. Block further writes instead of guessing what to replay.
        let mut unknown = false;
        let result = (|| {
            let status = host("/usr/bin/tar")
                .args([
                    "--xattrs",
                    "--no-same-owner",
                    "--no-same-permissions",
                    "-xf",
                    "-",
                    "-C",
                ])
                .arg(&stage)
                .args(["--", "home", "upper"])
                .stdin(archive)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(error)?;
            if !status.success()
                || !["home", "upper"].iter().all(|part| {
                    stage
                        .join(part)
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.is_dir())
                })
            {
                return Err("Could not extract the workstation snapshot.".into());
            }
            let station = File::open(&self.dir).map_err(error)?;
            station.sync_all().map_err(error)?;
            effects.begin(&key, &request.id)?;
            exchange("upper")?;
            unknown = true;
            if let Err(err) = exchange("home") {
                if exchange("upper").is_ok() {
                    unknown = false;
                }
                return Err(err);
            }
            for name in ["quota-blocked", "conflicts.json"] {
                match fs::remove_file(self.dir.join(name)) {
                    Ok(()) => (),
                    Err(err) if err.kind() == ErrorKind::NotFound => (),
                    Err(err) => return Err(error(err)),
                }
            }
            station.sync_all().map_err(error)?;
            effects.complete(&key, &request.id)?;
            unknown = false;
            Ok(())
        })();
        if unknown {
            return Err(RESTORE_UNKNOWN.into());
        }
        if let Err(err) = remove_tree(&stage) {
            // The result is settled. Move the old tree away so that it does
            // not look like an unfinished restore.
            let aside = self.dir.join(format!("discarded-{}", uuid::Uuid::new_v4()));
            eprintln!(
                "Could not remove an old workstation tree ({err}). It is kept at {}.",
                aside.display()
            );
            fs::rename(&stage, aside).map_err(error)?;
        }
        result
    }

    fn home_lock(&self) -> Result<WorkstationLock, String> {
        let guard = lock(&self.dir.join("home.lock"))?;
        check_restore_pending(&self.dir)?;
        Ok(guard)
    }

    fn inbox(&self) -> Result<PathBuf, String> {
        let path = self.dir.join("home/inbox");
        ensure_dir(&path)?;
        Ok(path)
    }

    pub(crate) fn open_transfer_source(
        &self,
        worktree: Option<&Path>,
        input: &str,
    ) -> Result<(String, File), String> {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};

        let _guard = self.home_lock()?;
        let worktree = worktree
            .map(Path::canonicalize)
            .transpose()
            .map_err(error)?;
        let home = self.dir.join("home");
        let path = Path::new(input);
        let outside = "transfer path must stay in the caller's worktree or home";
        let named = if worktree.as_ref().is_some_and(|root| path.starts_with(root))
            || path.starts_with(&home)
        {
            path.into()
        } else if let Ok(suffix) = path.strip_prefix("~/") {
            home.join(suffix)
        } else if let Ok(suffix) = path.strip_prefix(&self.home_mount) {
            home.join(suffix)
        } else if path.is_absolute() {
            return Err(outside.into());
        } else {
            worktree.as_deref().ok_or(outside)?.join(path)
        };
        let name = named
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("transfer path must name a file")?
            .to_string();
        let resolved = named.canonicalize().map_err(error)?;
        let (root, relative) = std::iter::once(home.as_path())
            .chain(worktree.as_deref())
            .find_map(|root| {
                resolved
                    .strip_prefix(root)
                    .ok()
                    .map(|relative| (root, relative))
            })
            .ok_or(outside)?;
        // Resolve the final path again relative to an open root. A symlink
        // replacement between canonicalize and open must not escape the root.
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)
            .map_err(error)?;
        let file = File::from(
            openat2(
                root,
                relative,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
            )
            .map_err(error)?,
        );
        if !file.metadata().map_err(error)?.is_file() {
            return Err("transfer path must name a regular file".into());
        }
        Ok((name, file))
    }

    pub(crate) fn deliver_file(
        &self,
        id: i64,
        file: &crate::messaging::TransferredFile,
        blob: &Path,
    ) -> Result<String, String> {
        let _guard = self.home_lock()?;
        let inbox = self.inbox()?.join(id.to_string());
        ensure_dir(&inbox)?;
        let dest = inbox.join(&file.name);
        let result = format!("~/inbox/{id}/{}", file.name);
        match fs::symlink_metadata(&dest) {
            Ok(found) if found.is_file() && found.permissions().readonly() => {
                let source = fs::metadata(blob).map_err(error)?;
                if (found.dev(), found.ino()) == (source.dev(), source.ino())
                    || (found.len() == file.size && digest(&dest)? == file.sha256)
                {
                    return Ok(result);
                }
                return Err("inbox path already contains a different file".into());
            }
            Ok(_) => return Err("inbox path already exists".into()),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(error(err)),
        }
        match fs::hard_link(blob, &dest) {
            Ok(()) => {}
            Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
                let tmp = inbox.join(format!(".copy-{}", uuid::Uuid::new_v4()));
                let result = (|| {
                    let mut output = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o400)
                        .open(&tmp)?;
                    io::copy(&mut File::open(blob)?, &mut output)?;
                    output.sync_all()?;
                    use rustix::fs::{renameat_with, RenameFlags, CWD};
                    renameat_with(CWD, &tmp, CWD, &dest, RenameFlags::NOREPLACE)?;
                    Ok::<_, io::Error>(())
                })();
                let _ = fs::remove_file(tmp);
                result.map_err(error)?;
            }
            Err(err) => return Err(error(err)),
        }
        Ok(result)
    }

    fn sizes(&self, upper: &Path) -> Result<(u64, u64), String> {
        Ok((du(&self.dir.join("home"))?, du(upper)?))
    }

    fn ensure_quota(&self, upper: &Path) -> Result<(), String> {
        let (home, overlays) = self.sizes(upper)?;
        if self.dir.join("quota-blocked").exists() || home.saturating_add(overlays) > self.quota {
            return Err(format!("workstation quota exceeded ({home} home bytes + {overlays} overlay bytes; limit {} bytes); prune caches or ask an admin to reset it", self.quota));
        }
        Ok(())
    }

    pub(crate) fn summary(
        &self,
        state: &Path,
        sandbox: &Sandbox,
        session: Option<&str>,
    ) -> Result<Summary, String> {
        let _guard = lock(&self.dir.join("base.lock"))?;
        let (home_bytes, overlay_bytes) = self.sizes(&self.dir.join("upper"))?;
        let conflicts = fs::read_to_string(self.dir.join("conflicts.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Ok(Summary {
            project: self.project.clone(),
            agent: self.agent.clone(),
            home_bytes,
            overlay_bytes,
            quota_bytes: self.quota,
            overlay_available: sandbox.overlay_available(&self.dir),
            terminals: crate::terminal::summaries(state, &self.project, &self.agent, session)?,
            conflicts,
        })
    }

    pub(crate) fn list(
        state: &Path,
        project: &str,
        sandbox: &Sandbox,
        sessions: &crate::sessions::SessionRegistry,
    ) -> Result<Vec<Summary>, String> {
        let path = state.join("workstations").join(component(project)?);
        let dirs = match fs::read_dir(path) {
            Ok(dirs) => dirs,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(error(err)),
        };
        let mut stations = Vec::new();
        for entry in dirs {
            let entry = entry.map_err(error)?;
            if !entry.file_type().map_err(error)?.is_dir() {
                continue;
            }
            let Ok(name) = fs::read_to_string(entry.path().join("identity")) else {
                continue;
            };
            let ws = Self::open(state, project, &name, &sandbox.settings.workstation, false)?;
            let mut row = ws.summary(state, sandbox, None)?;
            for terminal in &mut row.terminals {
                let recent = sessions
                    .recent_shell_commands(&terminal.session, &terminal.name)
                    .map_err(error)?;
                if !recent.is_empty() {
                    terminal.recent_commands = recent;
                }
            }
            stations.push(row);
        }
        stations.sort_by(|a, b| a.agent.cmp(&b.agent));
        Ok(stations)
    }

    pub(crate) fn brief(
        &self,
        state: &Path,
        sandbox: &Sandbox,
        session: &str,
    ) -> Result<String, String> {
        let summary = self.summary(state, sandbox, Some(session))?;
        let inbox = self.dir.join("home/inbox");
        let inbox_count = if inbox.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            fs::read_dir(inbox)
                .map(|entries| entries.take(1001).count())
                .unwrap_or(0)
        } else {
            0
        };
        let mounts = if summary.overlay_available {
            "Installs persist under /usr/local, /opt, and your home."
        } else {
            "Overlay unavailable; only your home persists when the worker is confined."
        };
        let mut brief = format!(
            "\n\nTerminal brief\n{mounts}\nHome: {} bytes. Overlay: {} bytes. Quota: {} bytes.\nInbox: {inbox_count} entries.\n",
            summary.home_bytes, summary.overlay_bytes, summary.quota_bytes
        );
        if summary.terminals.is_empty() {
            brief.push_str(
                "Terminal default: cwd ., no saved changes; the profile runs on first use.\n",
            );
        }
        for entry in summary.terminals.iter().take(4) {
            use std::fmt::Write;
            let last = entry
                .last_command
                .as_deref()
                .unwrap_or("-")
                .chars()
                .filter(|c| !c.is_control())
                .take(100)
                .collect::<String>();
            let _ = writeln!(
                brief,
                "Terminal {}: cwd {}, env +{}, venv {}, last command {:?}, exit {}.",
                entry.name,
                entry.cwd,
                entry.env_count,
                entry.venv.as_deref().unwrap_or("-"),
                last,
                entry
                    .exit_code
                    .map(|code| code.to_string())
                    .as_deref()
                    .unwrap_or("-")
            );
        }
        Ok(brief)
    }
}

fn check_restore_pending(dir: &Path) -> Result<(), String> {
    match dir.join(RESTORE_PENDING).symlink_metadata() {
        Ok(_) => Err(RESTORE_UNKNOWN.into()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(error(err)),
    }
}

fn ensure_dir(path: &Path) -> Result<(), String> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            if path.symlink_metadata().map_err(error)?.is_dir() {
                Ok(())
            } else {
                Err("inbox path is not a directory".into())
            }
        }
        Err(err) => Err(error(err)),
    }
}

fn digest(path: &Path) -> Result<String, String> {
    let mut hash = Sha256::new();
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(error)?;
    let mut buffer = [0; 64 * 1024];
    loop {
        let len = file.read(&mut buffer).map_err(error)?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn seed(upper: &Path) -> Result<(), String> {
    private_dir(&upper.join("local/bin")).map_err(error)?;
    // These install prefixes are root-owned in the lower layer. Seed owned
    // directories so ordinary tools can create files below them without
    // having to request a root UID in the sandbox.
    for dir in ["include", "lib", "lib64", "sbin", "share", "src"] {
        if Path::new("/usr/local").join(dir).is_dir() {
            private_dir(&upper.join("local").join(dir)).map_err(error)?;
        }
    }
    private_dir(&upper.join("opt")).map_err(error)
}

fn replace_dir(
    parent: &Path,
    name: &str,
    init: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    let staging = parent.join(format!("reset-{}", uuid::Uuid::new_v4()));
    let result = init(&staging).and_then(|()| {
        renameat_with(CWD, &staging, CWD, parent.join(name), RenameFlags::EXCHANGE).map_err(error)
    });
    let _ = remove_tree(&staging);
    result
}

impl Run {
    pub(crate) fn install_scope(&self) -> (&str, &str) {
        (&self.workstation.project, &self.workstation.agent)
    }

    /// Publish a fully staged directory as a direct child of the mounted
    /// home. Never traverse a worker-chosen path, or replace an existing tool.
    pub(crate) fn publish_install(
        &self,
        staged: &Path,
        name: &str,
        active: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        if !name.starts_with(".entropy-tool-") || Path::new(name).file_name() != Some(name.as_ref())
        {
            return Err("Invalid workstation tool directory.".into());
        }
        let _guard = try_exclusive(&self.workstation.dir.join("home.lock"))?;
        let _base = try_exclusive(&self.workstation.dir.join("base.lock"))?;
        check_restore_pending(&self.workstation.dir)?;
        let bytes = du(staged)?;
        let (home, mut upper) = self.workstation.sizes(&self.upper())?;
        if self.overlay() {
            upper = upper.max(du(&self.workstation.dir.join("upper"))?);
        }
        if self.workstation.dir.join("quota-blocked").exists()
            || home.saturating_add(upper).saturating_add(bytes) > self.workstation.quota
        {
            return Err("The install would exceed the workstation quota.".into());
        }
        active()?;
        renameat_with(
            CWD,
            staged,
            CWD,
            self.home().join(name),
            RenameFlags::NOREPLACE,
        )
        .map_err(|_| "Cannot publish the tool. The destination may already exist.".to_string())
    }

    pub(crate) fn overlay(&self) -> bool {
        self.dir.is_some()
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.workstation.dir.join("home")
    }

    pub(crate) fn home_mount(&self) -> &Path {
        &self.workstation.home_mount
    }

    pub(crate) fn upper(&self) -> PathBuf {
        self.dir
            .as_ref()
            .unwrap_or(&self.workstation.dir)
            .join("upper")
    }

    pub(crate) fn work(&self) -> PathBuf {
        self.dir.as_ref().expect("overlay available").join("work")
    }

    pub(crate) fn before_command(&self) -> Result<WorkstationLock, String> {
        let guard = self.workstation.home_lock()?;
        self.workstation.inbox()?;
        self.workstation.ensure_quota(&self.upper())?;
        if self.overlay() {
            self.workstation
                .ensure_quota(&self.workstation.dir.join("upper"))?;
        }
        Ok(guard)
    }

    /// A warning when the run's overlay comes near the entry limit, so that
    /// the agent can remove files while it can still do so.
    pub(crate) fn entry_notice(&self) -> Option<String> {
        if !self.overlay() {
            return None;
        }
        let count = entry_count(&self.upper());
        (count >= ENTRY_WARNING).then(|| {
            format!("[workstation overlay: {count} of {MAX_ENTRIES} entries. A run over the limit does not keep its installs. Remove files that you do not need.]")
        })
    }

    pub(crate) fn quota_notice(&self) -> String {
        self.workstation
            .ensure_quota(&self.upper())
            .err()
            .map(|err| format!("\n[{err}]"))
            .unwrap_or_default()
    }

    pub(crate) fn finish(&self) -> Result<Vec<String>, String> {
        let mut merged = self
            .merged
            .lock()
            .map_err(|_| "workstation merge lock poisoned")?;
        if *merged || !self.overlay() {
            return Ok(Vec::new());
        }
        let _home = self.workstation.home_lock()?;
        let _guard = lock(&self.workstation.dir.join("base.lock"))?;
        let source = self.upper();
        let base_dir = self.workstation.dir.join("upper");
        let limit = self
            .workstation
            .quota
            .saturating_mul(2)
            .max(MIN_MERGE_LIMIT);
        let working = match tree(&source, limit) {
            Ok(working) => working,
            Err(err) => {
                if self.generation == self.workstation.generation()
                    && self.quota_notice().contains("quota exceeded")
                {
                    File::create(self.workstation.dir.join("quota-blocked")).map_err(error)?;
                }
                return Err(err);
            }
        };
        if self.base == working {
            *merged = true;
            return Ok(Vec::new());
        }
        let conflicts = if self.generation != self.workstation.generation() {
            vec!["overlay reset during run".into()]
        } else {
            let current = tree(&base_dir, limit)?;
            let staged = self.dir.as_ref().unwrap().join("merged");
            copy(&base_dir, &staged)?;
            let conflicts = merge(&self.base, &current, &working, &source, &staged)?;
            // `begin` refuses a base over these limits. Two runs can each be
            // inside them and be over them together.
            tree(&staged, self.workstation.quota).map_err(|err| {
                format!("{err} after the merge; the base is unchanged and this run's installs were not kept")
            })?;
            use rustix::fs::{renameat_with, RenameFlags, CWD};
            renameat_with(CWD, &staged, CWD, &base_dir, RenameFlags::EXCHANGE).map_err(error)?;
            conflicts
        };
        if !conflicts.is_empty() {
            fs::write(
                self.workstation.dir.join("conflicts.json"),
                serde_json::to_vec(&conflicts).map_err(error)?,
            )
            .map_err(error)?;
        }
        *merged = true;
        Ok(conflicts)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            remove_run_dir(dir);
        }
    }
}

pub(crate) fn remove_run_dir(dir: &Path) {
    let _ = remove_tree(dir);
}

/// Remove a tree that no process uses any more. Tools such as `go` leave
/// read-only directories, and overlayfs sets its work directory to mode 000.
fn remove_tree(dir: &Path) -> io::Result<()> {
    fn open_up(dir: &Path) -> io::Result<()> {
        let mode = dir.symlink_metadata()?.permissions().mode();
        fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700))?;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            // A link reports its own type and is not followed.
            if entry.file_type()?.is_dir() {
                open_up(&entry.path())?;
            }
        }
        Ok(())
    }
    if dir.symlink_metadata()?.is_dir() {
        // A failure shows in the removal.
        let _ = open_up(dir);
    }
    fs::remove_dir_all(dir)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    identity: Vec<u8>,
    directory: bool,
}

type Tree = BTreeMap<PathBuf, Entry>;

/// Count entries without reading them. Links are not followed.
fn entry_count(root: &Path) -> usize {
    let mut count = 0;
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            count += 1;
            if count >= MAX_ENTRIES {
                return count;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                dirs.push(entry.path());
            }
        }
    }
    count
}

fn tree(root: &Path, mut remaining: u64) -> Result<Tree, String> {
    fn walk(
        root: &Path,
        path: &Path,
        out: &mut Tree,
        remaining: &mut u64,
        depth: usize,
    ) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err("overlay tree is too deep".into());
        }
        for item in fs::read_dir(root.join(path)).map_err(error)? {
            let item = item.map_err(error)?;
            if out.len() >= MAX_ENTRIES {
                return Err("overlay exceeds the entry limit".into());
            }
            let path = path.join(item.file_name());
            let meta = item.path().symlink_metadata().map_err(error)?;
            let mut identity = meta.mode().to_ne_bytes().to_vec();
            if meta.is_file() {
                *remaining = remaining
                    .checked_sub(meta.len())
                    .ok_or("overlay exceeds workstation quota")?;
                let mut hasher = Sha256::new();
                let mut file = File::open(item.path()).map_err(error)?;
                let mut buffer = [0; 32 * 1024];
                loop {
                    let count = file.read(&mut buffer).map_err(error)?;
                    if count == 0 {
                        break;
                    }
                    hasher.update(&buffer[..count]);
                }
                identity.extend(hasher.finalize());
            } else if meta.is_symlink() {
                identity.extend(
                    fs::read_link(item.path())
                        .map_err(error)?
                        .as_os_str()
                        .as_encoded_bytes(),
                );
            } else if !meta.is_dir() {
                identity.extend(meta.rdev().to_ne_bytes());
            }
            // The opaque and whiteout metadata changes overlay visibility
            // even if the ordinary file data stays the same.
            for name in [
                c"user.overlay.opaque",
                c"user.overlay.whiteout",
                c"user.overlay.redirect",
            ] {
                use std::ffi::CString;
                let name_path =
                    CString::new(item.path().as_os_str().as_encoded_bytes()).map_err(error)?;
                let mut value = [0u8; 4096];
                let n = unsafe {
                    libc::lgetxattr(
                        name_path.as_ptr(),
                        name.as_ptr(),
                        value.as_mut_ptr().cast(),
                        value.len(),
                    )
                };
                identity.extend(n.to_ne_bytes());
                if n > 0 {
                    identity.extend(&value[..n as usize]);
                }
            }
            out.insert(
                path.clone(),
                Entry {
                    identity,
                    directory: meta.is_dir(),
                },
            );
            if meta.is_dir() {
                walk(root, &path, out, remaining, depth + 1)?;
            }
        }
        Ok(())
    }
    let mut result = Tree::new();
    walk(root, Path::new(""), &mut result, &mut remaining, 0)?;
    Ok(result)
}

fn merge(
    base: &Tree,
    current: &Tree,
    working: &Tree,
    source: &Path,
    staged: &Path,
) -> Result<Vec<String>, String> {
    let changed: BTreeSet<_> = base
        .keys()
        .chain(working.keys())
        .filter(|path| base.get(*path) != working.get(*path))
        .collect();
    let mut handled: Vec<&Path> = Vec::new();
    let mut conflicts = Vec::new();
    for path in changed {
        if handled.iter().any(|parent| path.starts_with(parent)) {
            continue;
        }
        let before = base.get(path);
        let now = current.get(path);
        let next = working.get(path);
        let replaces_dir = before.is_some_and(|entry| entry.directory)
            || now.is_some_and(|entry| entry.directory)
            || next.is_some_and(|entry| entry.directory);
        let compatible_dir = now.is_some_and(|entry| entry.directory) && next == now;
        if compatible_dir {
            continue;
        }
        let parent_conflict = path
            .ancestors()
            .skip(1)
            .take_while(|dir| !dir.as_os_str().is_empty())
            .any(|dir| {
                base.get(dir) != current.get(dir)
                    && !(current.get(dir).is_some_and(|entry| entry.directory)
                        && current.get(dir) == working.get(dir))
            });
        let child_conflict = replaces_dir
            && base.keys().chain(current.keys()).any(|child| {
                child != path && child.starts_with(path) && base.get(child) != current.get(child)
            });
        if parent_conflict || (now != before && now != next) || child_conflict {
            if conflicts.len() < 100 {
                conflicts.push(crate::terminal::redact(&path.to_string_lossy(), &[]));
            }
            handled.push(path);
            continue;
        }
        if now == next {
            continue;
        }
        let dest = staged.join(path);
        if let Some(entry) = now {
            if entry.directory {
                fs::remove_dir_all(&dest).map_err(error)?;
            } else {
                fs::remove_file(&dest).map_err(error)?;
            }
        }
        if next.is_some() {
            copy(&source.join(path), &dest)?;
        }
        if replaces_dir {
            handled.push(path);
        }
    }
    Ok(conflicts)
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    fn station(state: &Path, quota_bytes: u64) -> Workstation {
        let settings = WorkstationSettings {
            quota_bytes,
            ..Default::default()
        };
        Workstation::open(state, "p", "a", &settings, true).unwrap()
    }

    fn files(dir: &Path, count: usize, size: usize) {
        fs::create_dir_all(dir).unwrap();
        for n in 0..count {
            fs::write(dir.join(n.to_string()), vec![b'x'; size]).unwrap();
        }
    }

    /// A run with its private copy of the base, as `begin` makes it.
    fn run(workstation: &Workstation) -> Run {
        let dir = workstation
            .dir
            .join("runs")
            .join(uuid::Uuid::new_v4().to_string());
        private_dir(&dir.join("work")).unwrap();
        let base = tree(&workstation.dir.join("upper"), workstation.quota).unwrap();
        copy(&workstation.dir.join("upper"), &dir.join("upper")).unwrap();
        Run {
            workstation: workstation.clone(),
            _activity: flock(&workstation.dir.join("activity.lock"), libc::LOCK_SH).unwrap(),
            dir: Some(dir),
            base,
            generation: workstation.generation(),
            merged: Mutex::new(false),
        }
    }

    /// What `begin` requires of the base.
    fn base_is_usable(workstation: &Workstation) {
        tree(&workstation.dir.join("upper"), workstation.quota).unwrap();
    }

    #[test]
    fn a_merge_cannot_take_the_base_past_the_entry_limit() {
        let state = crate::fixture::DisposableRepo::new("workstation-entries");
        let station = station(&state.root, 1 << 30);
        files(&station.dir.join("upper/opt/base"), 70_000, 0);
        let (first, second) = (run(&station), run(&station));
        assert_eq!(first.entry_notice(), None);
        files(&first.upper().join("opt/first"), 25_000, 0);
        files(&second.upper().join("opt/second"), 25_000, 0);
        let notice = second.entry_notice().expect("the agent is told in time");
        assert!(notice.contains("100000"), "{notice}");
        first.finish().unwrap();
        let error = second.finish().unwrap_err();
        assert!(error.contains("entry limit"), "{error}");
        base_is_usable(&station);
        assert!(station.dir.join("upper/opt/first/0").is_file());
        assert!(!station.dir.join("upper/opt/second").exists());
    }

    #[test]
    fn a_merge_cannot_take_the_base_past_the_quota() {
        let state = crate::fixture::DisposableRepo::new("workstation-bytes");
        let station = station(&state.root, 100_000);
        let (first, second) = (run(&station), run(&station));
        files(&first.upper().join("opt/first"), 1, 60_000);
        files(&second.upper().join("opt/second"), 1, 60_000);
        first.finish().unwrap();
        second.finish().unwrap_err();
        base_is_usable(&station);
    }
}

#[test]
fn guard_releases_lock_even_when_a_spawn_inherits_the_descriptor() {
    let dir = crate::fixture::DisposableRepo::new("workstation-lock");
    let path = dir.path("home.lock");
    for mode in [libc::LOCK_SH, libc::LOCK_EX] {
        let owner = flock(&path, mode).unwrap();
        // A duplicate shares the open file description just like a forked
        // child's descriptor before exec, without timing a real spawn.
        let inherited = owner.0.try_clone().unwrap();
        assert_eq!(try_exclusive(&path).err().as_deref(), Some(RESTORE_BUSY));
        drop(owner);
        let next = try_exclusive(&path).unwrap();
        drop(inherited);
        assert_eq!(try_exclusive(&path).err().as_deref(), Some(RESTORE_BUSY));
        drop(next);
    }
}
