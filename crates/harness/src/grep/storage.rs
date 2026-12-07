//! Temporary grep artifacts. The controller owns the files; model-visible
//! paths resolve only within the file tools for the current run.

use crate::tools::{ToolContext, ToolError};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

pub(crate) const PREFIX: &str = "artifact://grep/";
const FILE_LIMIT: usize = 64 * 1024 * 1024;
const RUN_LIMIT: usize = 256 * 1024 * 1024;
const RUN_PREFIX: &str = "run-";
const LEASE: &str = ".lease";
pub(super) const TRUNCATED: &str = "[grep saved result truncated at the storage limit]\n";

#[derive(Debug, Default)]
pub(crate) struct Files(Mutex<Option<RunDir>>);

#[derive(Debug)]
struct RunDir {
    workspace: PathBuf,
    path: PathBuf,
    lease: Option<File>,
    remaining: usize,
}

pub(super) fn storage_error(err: io::Error) -> ToolError {
    ToolError::Io(format!("grep result storage: {err}"))
}

fn temp_candidates(
    temp: &Path,
    state: Option<&Path>,
    system: Option<&Path>,
    android: bool,
) -> io::Result<Vec<PathBuf>> {
    let temp = temp.canonicalize();
    let state = state.map(Path::canonicalize).transpose()?;
    let scope = state
        .as_deref()
        .or_else(|| temp.as_deref().ok())
        .ok_or_else(|| io::Error::other("cannot resolve the grep scratch directory"))?;
    let hash = crate::types::revision_of(scope.as_os_str().as_encoded_bytes());
    let name = format!("entropy-grep-results-{hash}");
    let mut bases = Vec::new();
    let mut candidate = |parent: &Path| {
        if let Ok(parent) = parent.canonicalize() {
            let path = parent.join(&name);
            if state.as_ref().is_none_or(|state| !path.starts_with(state)) && !bases.contains(&path)
            {
                bases.push(path);
            }
        }
    };
    if let Ok(temp) = temp.as_ref() {
        candidate(temp);
    }
    // Android's TMPDIR is inside controller state. Stay in app-private
    // storage by using its parent, never the system temp directory.
    if let Some(parent) = state.as_deref().and_then(Path::parent) {
        candidate(parent);
    }
    if !android {
        if let Some(system) = system {
            candidate(system);
        }
    }
    Ok(bases)
}

fn scratch_candidates(state: Option<&Path>) -> io::Result<Vec<PathBuf>> {
    #[cfg(unix)]
    let system = Some(PathBuf::from("/tmp"));
    #[cfg(windows)]
    let system = std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("Temp"));
    #[cfg(not(any(unix, windows)))]
    let system: Option<PathBuf> = None;
    temp_candidates(
        &std::env::temp_dir(),
        state,
        system.as_deref(),
        cfg!(target_os = "android"),
    )
}

fn select_base(candidates: Vec<PathBuf>, workspace: &Path) -> io::Result<(PathBuf, File)> {
    // Try creating and locking a file; permissions alone do not account for
    // ACLs or the identity of the controller service.
    for base in candidates {
        if !base.starts_with(workspace) && private_dir(&base, true).is_ok() {
            if let Ok(lock) = lock_root(&base) {
                return Ok((base, lock));
            }
        }
    }
    Err(io::Error::other(
        "no writable private grep scratch directory outside state and the workspace",
    ))
}

fn private_dir(path: &Path, allow_existing: bool) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(err) if allow_existing && err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::other("invalid grep scratch directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("grep scratch directory must be private"));
        }
    }
    Ok(())
}

fn lock_root(base: &Path) -> io::Result<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(base.join(".registry-lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub(crate) fn cleanup_stale(state: &Path) -> io::Result<()> {
    let mut result = Ok(());
    for root in scratch_candidates(Some(state))? {
        if let Err(error) = clean_root(&root) {
            result = Err(error);
        }
    }
    result
}

fn clean_root(root: &Path) -> io::Result<()> {
    if !root.try_exists()? {
        return Ok(());
    }
    private_dir(root, true)?;
    let _lock = lock_root(root)?;
    for entry in fs::read_dir(root)?.flatten() {
        let name = entry.file_name();
        if !entry.file_type().is_ok_and(|kind| kind.is_dir())
            || !name
                .to_str()
                .is_some_and(|name| name.strip_prefix(RUN_PREFIX).is_some_and(valid_id))
        {
            continue;
        }
        let path = entry.path();
        let stale = match File::options()
            .read(true)
            .write(true)
            .open(path.join(LEASE))
        {
            Ok(lease) => lease.try_lock().is_ok(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if stale {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| id == uuid.hyphenated().to_string())
}

pub(crate) fn artifact_name(uri: &str) -> Option<&str> {
    uri.strip_prefix(PREFIX)
        .filter(|name| name.strip_suffix(".txt").is_some_and(valid_id))
}

impl Files {
    pub(super) fn create(&self, ctx: &ToolContext<'_>) -> Result<(String, File), ToolError> {
        let mut dir = self.0.lock().expect("grep storage");
        let workspace = ctx.root.canonicalize().map_err(storage_error)?;
        if dir.is_none() {
            let (base, _root_lock) = select_base(
                scratch_candidates(ctx.services.state_dir.as_deref()).map_err(storage_error)?,
                &workspace,
            )
            .map_err(storage_error)?;
            let path = base.join(format!("{RUN_PREFIX}{}", Uuid::new_v4()));
            private_dir(&path, false).map_err(storage_error)?;
            let lease = File::create_new(path.join(LEASE)).and_then(|file| {
                file.lock()?;
                Ok(file)
            });
            let lease = match lease {
                Ok(lease) => lease,
                Err(err) => {
                    let _ = fs::remove_dir_all(&path);
                    return Err(storage_error(err));
                }
            };
            *dir = Some(RunDir {
                workspace: workspace.clone(),
                path,
                lease: Some(lease),
                remaining: RUN_LIMIT,
            });
        }
        let dir = dir
            .as_mut()
            .filter(|entry| entry.workspace == workspace)
            .ok_or_else(|| {
                ToolError::Workspace("grep storage belongs to another workspace".into())
            })?;
        if dir.remaining < TRUNCATED.len() {
            return Err(ToolError::Io("grep run storage quota exhausted".into()));
        }
        let name = format!("{}.txt", Uuid::new_v4());
        let file = File::create_new(dir.path.join(&name)).map_err(storage_error)?;
        dir.remaining -= TRUNCATED.len();
        Ok((format!("{PREFIX}{name}"), file))
    }

    pub(crate) fn open(&self, uri: &str, root: &Path) -> Result<File, ToolError> {
        let name = artifact_name(uri)
            .ok_or_else(|| ToolError::BadArguments("invalid grep result path".into()))?;
        let workspace = root.canonicalize().map_err(storage_error)?;
        self.0
            .lock()
            .expect("grep storage")
            .as_ref()
            .filter(|dir| dir.workspace == workspace)
            .and_then(|dir| File::open(dir.path.join(name)).ok())
            .ok_or_else(|| ToolError::Io("grep result is not available in this run".into()))
    }

    pub(super) fn discard(&self, uri: &str) -> io::Result<()> {
        let dir = self.0.lock().expect("grep storage");
        let name = artifact_name(uri).expect("known grep result");
        fs::remove_file(dir.as_ref().expect("created grep result").path.join(name))
    }

    /// Reserve and charge a complete record under the shared run quota.
    pub(super) fn write_record(
        &self,
        file: &mut impl Write,
        saved_bytes: &mut usize,
        pieces: &[&[u8]],
    ) -> io::Result<bool> {
        let size: usize = pieces.iter().map(|part| part.len()).sum();
        let mut dir = self.0.lock().expect("grep storage");
        let remaining = &mut dir.as_mut().expect("created grep result").remaining;
        if size > *remaining || size + TRUNCATED.len() > FILE_LIMIT - *saved_bytes {
            return Ok(false);
        }
        // Charge before writing, since a partial write can still use space.
        *remaining -= size;
        drop(dir);
        for part in pieces {
            file.write_all(part)?;
        }
        *saved_bytes += size;
        Ok(true)
    }

    pub(super) fn release_footer(&self) {
        self.0
            .lock()
            .expect("grep storage")
            .as_mut()
            .expect("created grep result")
            .remaining += TRUNCATED.len();
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        if let Ok(Some(dir)) = self.0.get_mut() {
            // Drop the open lock before removal (required on Windows).
            let _root_lock = dir.path.parent().and_then(|parent| lock_root(parent).ok());
            drop(dir.lease.take());
            let _ = fs::remove_dir_all(&dir.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::DisposableRepo;

    #[test]
    fn grep_temp_inside_phone_state_uses_a_private_sibling() {
        let private = DisposableRepo::new("grep-android-private");
        let state = private.root.join("controller");
        let temp = state.join("scratch");
        fs::create_dir_all(&temp).unwrap();
        let base = temp_candidates(&temp, Some(&state), Some(&temp), true)
            .unwrap()
            .remove(0);
        assert_eq!(base.parent().unwrap(), private.root.canonicalize().unwrap());
        assert!(!base.starts_with(state));
    }

    #[cfg(all(unix, not(target_os = "android")))]
    #[test]
    fn grep_linux_does_not_choose_an_unwritable_state_parent() {
        use std::os::unix::fs::PermissionsExt;
        let temp = DisposableRepo::new("grep-unwritable-parent");
        let parent = temp.root.join("var-lib");
        let state = parent.join("state");
        let tmp = state.join("scratch");
        fs::create_dir_all(&tmp).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o500)).unwrap();
        let fallback = temp.root.join("system-temp");
        fs::create_dir(&fallback).unwrap();
        let candidates = temp_candidates(&tmp, Some(&state), Some(&fallback), false).unwrap();
        let selection = select_base(candidates, &tmp);
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(selection.unwrap().0.parent(), Some(fallback.as_path()));
    }

    #[test]
    fn grep_startup_cleanup_keeps_live_leases_and_removes_crashed_runs() {
        let temp = DisposableRepo::new("grep-leases");
        let root = temp_candidates(&temp.root, None, None, false)
            .unwrap()
            .remove(0);
        private_dir(&root, false).unwrap();
        let stale = root.join(format!("{RUN_PREFIX}{}", Uuid::new_v4()));
        let live = root.join(format!("{RUN_PREFIX}{}", Uuid::new_v4()));
        fs::create_dir(&stale).unwrap();
        fs::create_dir(&live).unwrap();
        File::create_new(stale.join(LEASE)).unwrap();
        let active = File::create_new(live.join(LEASE)).unwrap();
        active.lock().unwrap();
        clean_root(&root).unwrap();
        assert!(!stale.exists());
        assert!(live.exists());
        drop(active);
        clean_root(&root).unwrap();
        assert!(!live.exists());
    }

    #[test]
    fn grep_quota_is_shared_across_result_files() {
        let temp = DisposableRepo::new("grep-quota");
        let path = temp.root.join("result");
        fs::create_dir(&path).unwrap();
        let files = Files(Mutex::new(Some(RunDir {
            workspace: temp.root.clone(),
            path,
            lease: None,
            remaining: 3,
        })));
        let mut first = Vec::new();
        let mut second = Vec::new();
        assert!(files.write_record(&mut first, &mut 0, &[b"12"]).unwrap());
        assert!(!files.write_record(&mut second, &mut 0, &[b"34"]).unwrap());
        assert!(second.is_empty());
    }

    #[test]
    fn grep_exhausted_quota_does_not_create_an_unmarked_file() {
        let temp = DisposableRepo::new("grep-quota-empty");
        let path = temp.root.join("result");
        fs::create_dir(&path).unwrap();
        let files = Files(Mutex::new(Some(RunDir {
            workspace: temp.root.canonicalize().unwrap(),
            path: path.clone(),
            lease: None,
            remaining: 0,
        })));
        let ctx = ToolContext {
            root: temp.root.clone(),
            workspace: std::sync::Arc::new(crate::workspace::Workspace::new(temp.root.clone())),
            card_id: String::new(),
            owner: String::new(),
            services: Default::default(),
            board: None,
            journal: None,
        };
        assert!(files.create(&ctx).is_err());
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    }
}
