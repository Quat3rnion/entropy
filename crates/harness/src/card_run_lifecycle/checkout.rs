//! Fence a live checkout and remember which admitted card first dirtied it.

use crate::{attribution::Delta, types::revision_of};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

pub(crate) const CHECKOUT_BUSY: &str =
    "Waiting for a controller run using the same shared checkout.";

static ACTIVE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
/// Serializes read-modify-write of intent files.
static INTENT_WRITE: Mutex<()> = Mutex::new(());

pub(crate) struct CheckoutGuard {
    path: PathBuf,
    intent: Option<(PathBuf, Intent)>,
    /// Where this checkout's intent lives, once a Git checkout was inspected.
    intent_path: Option<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Intent {
    card: String,
    baseline: Fingerprint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry: Option<Retry>,
    /// Git-ignored files the card edited. Status never lists them, so the
    /// fence remembers each file's content from before the first edit.
    #[serde(default)]
    ignored: Vec<IgnoredEdit>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Retry {
    head: String,
    workspace: PathBuf,
    // Only the last revision per path. Do not duplicate source text in state.
    edits: Vec<Delta>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IgnoredEdit {
    path: String,
    base: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    tracked: String,
    untracked: String,
}

impl CheckoutGuard {
    pub(crate) fn claim(path: &Path) -> Result<Option<Self>, String> {
        let directory = path.canonicalize().map_err(|error| error.to_string())?;
        let output = crate::execution::controller_git()
            .current_dir(&directory)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(|error| error.to_string())?;
        let path = if output.status.success() {
            let root = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
            #[cfg(unix)]
            let root = {
                use std::os::unix::ffi::OsStrExt;
                std::ffi::OsStr::from_bytes(root)
            };
            #[cfg(not(unix))]
            let root = std::str::from_utf8(root).map_err(|error| error.to_string())?;
            Path::new(root)
                .canonicalize()
                .map_err(|error| error.to_string())?
        } else {
            directory
        };
        let mut active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(active.insert(path.clone()).then(|| Self {
            path,
            intent: None,
            intent_path: None,
        }))
    }

    /// Keep the original baseline across a retry by the same card. Do not
    /// mistake unrelated edits already present at admission for its output.
    /// A card that runs in a folder without its own Git base does not
    /// `record` a fence, but it waits for the fence of another card.
    pub(crate) fn check_owner(
        &mut self,
        state: &Path,
        card: &str,
        record: bool,
    ) -> Result<Option<String>, String> {
        let path = state
            .join("checkout-intents")
            .join(revision_of(self.path.as_os_str().as_encoded_bytes()));
        // Without a commit there is no HEAD-to-worktree candidate to contaminate.
        if !crate::folder_mode::has_git_base(&self.path) {
            return Ok(None);
        }
        self.intent_path = record.then(|| path.clone());
        let (clean, baseline) = fingerprint(&self.path)?;
        let mut ignored = Vec::new();
        if let Some(contents) = read_optional(&path)? {
            let prior: Intent =
                serde_json::from_slice(&contents).map_err(|error| error.to_string())?;
            let ignored_dirty = prior.ignored.iter().any(|edit| {
                revision_of_file(&self.path, &edit.path).as_deref() != Some(edit.base.as_str())
            });
            if ignored_dirty || (!clean && prior.baseline != baseline) {
                if prior.card != card {
                    return Ok(Some(format!(
                        "Waiting for unpublished changes from card {} in the shared checkout.",
                        prior.card,
                    )));
                }
                // This card owns the changes, but cannot replace its fence
                // with a baseline that includes its own unpublished edits.
                self.intent = record.then_some((path, prior));
                return Ok(None);
            }
            if prior.card == card {
                ignored = prior.ignored;
            }
        }
        self.intent = record.then(|| {
            (
                path,
                Intent {
                    card: card.into(),
                    baseline,
                    retry: None,
                    ignored,
                },
            )
        });
        Ok(None)
    }

    /// A dirty checkout alone is not evidence of authorship. Reuse only files
    /// recorded by this card, at the same base and with the same content.
    pub(crate) fn retry_edits(&self, workspace: &Path, card: &str) -> Result<Vec<Delta>, String> {
        let Some(path) = &self.intent_path else {
            return Ok(Vec::new());
        };
        let intent: Intent =
            serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let Some(mut retry) = intent.retry else {
            return Ok(Vec::new());
        };
        if intent.card != card
            || retry.edits.iter().any(|edit| edit.card_id != card)
            || retry.workspace != workspace
            || retry.head != crate::verifier::git(workspace, &["rev-parse", "--verify", "HEAD"])?
        {
            return Err("The checkout or HEAD changed since the previous attempt. Reconcile the card edits before retrying.".into());
        }
        for edit in &mut retry.edits {
            use std::io::Read;
            let mut file = open_checkout_file(workspace, Path::new(&edit.path))
                .map_err(|e| format!("Cannot restore card edit {}: {e}", edit.path))?;
            if !file.metadata().map_err(|e| e.to_string())?.is_file()
                || file.read_to_string(&mut edit.after).is_err()
                || revision_of(edit.after.as_bytes()) != edit.result_revision
            {
                return Err(format!("{} changed since the previous attempt. Reconcile the card edits before retrying.", edit.path));
            }
        }
        Ok(retry.edits)
    }

    pub(crate) fn retain_edits(&self, workspace: &Path, edits: &[Delta]) -> Result<(), String> {
        let Some(path) = &self.intent_path else {
            return Ok(());
        };
        if edits.is_empty() {
            return Ok(());
        }
        let _write = INTENT_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut intent: Intent =
            serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let mut latest = std::collections::BTreeMap::new();
        for edit in edits {
            if edit.card_id != intent.card {
                return Err("The checkout owner changed while recording card edits.".into());
            }
            latest.insert(&edit.path, edit);
        }
        let head = crate::verifier::git(workspace, &["rev-parse", "--verify", "HEAD"])?;
        if intent
            .retry
            .as_ref()
            .is_some_and(|retry| retry.head != head)
        {
            return Err(
                "HEAD changed during the retry. Reconcile the card edits before retrying.".into(),
            );
        }
        intent.retry = Some(Retry {
            head,
            workspace: workspace.to_owned(),
            edits: latest
                .into_values()
                .map(|edit| Delta {
                    after: String::new(),
                    ..edit.clone()
                })
                .collect(),
        });
        Self::write_intent(path, &intent)
    }

    /// A hook for the workspace that records each Git-ignored file the card
    /// edits, with its content from before the edit, in the persisted intent
    /// before the edit is written. Status never lists ignored files, so a
    /// later card waits while any recorded file differs. Because it runs per
    /// edit, a stop, a park or a crash keeps the fence.
    pub(crate) fn edit_fence(&self, workspace: &Path) -> Option<crate::workspace::EditFence> {
        let intent_path = self.intent_path.clone()?;
        let root = self.path.clone();
        let prefix = workspace
            .canonicalize()
            .ok()?
            .strip_prefix(&root)
            .ok()?
            .to_path_buf();
        let plain = Mutex::new(BTreeSet::<String>::new());
        Some(std::sync::Arc::new(move |file: &str, base: &String| {
            let rel = prefix
                .join(file)
                .to_str()
                .ok_or("A checkout path is not valid text.")?
                .to_owned();
            if plain.lock().map_err(|e| e.to_string())?.contains(&rel) {
                return Ok(());
            }
            let _write = INTENT_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(contents) = read_optional(&intent_path)? else {
                return Ok(());
            };
            let mut intent: Intent =
                serde_json::from_slice(&contents).map_err(|error| error.to_string())?;
            if intent.ignored.iter().any(|edit| edit.path == rel) {
                return Ok(());
            }
            if !is_ignored(&root, &rel)? {
                plain.lock().map_err(|e| e.to_string())?.insert(rel);
                return Ok(());
            }
            intent.ignored.push(IgnoredEdit {
                path: rel,
                base: base.clone(),
            });
            Self::write_intent(&intent_path, &intent)
        }))
    }

    /// Persist before the admitted worker can change the checkout, including
    /// changes made by a tool that did not get to record its outcome.
    pub(crate) fn persist(&self) -> Result<(), String> {
        if let Some((path, intent)) = &self.intent {
            Self::write_intent(path, intent)?;
        }
        Ok(())
    }

    /// A diagnostic may generate untracked files in the shared tree. Do not
    /// attribute those files to the card if the worker left no untracked
    /// changes before verification. Never discard the tracked baseline.
    pub(crate) fn begin_checks(&self) -> Result<Option<CheckBaseline<'_>>, String> {
        let Some((path, initial)) = &self.intent else {
            return Ok(None);
        };
        let (_, current) = fingerprint(&self.path)?;
        Ok(
            (current.untracked == initial.baseline.untracked).then_some(CheckBaseline {
                checkout: &self.path,
                path,
                initial,
            }),
        )
    }

    fn write_intent(path: &Path, intent: &Intent) -> Result<(), String> {
        let dir = path.parent().expect("checkout intent directory");
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let tmp = dir.join(uuid::Uuid::new_v4().to_string());
        let result = (|| -> Result<(), String> {
            let file = std::fs::File::create(&tmp).map_err(|error| error.to_string())?;
            serde_json::to_writer(&file, intent).map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())?;
            std::fs::rename(&tmp, path).map_err(|error| error.to_string())?;
            #[cfg(unix)]
            std::fs::File::open(dir)
                .and_then(|dir| dir.sync_all())
                .map_err(|error| error.to_string())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        result
    }
}

pub(crate) struct CheckBaseline<'a> {
    checkout: &'a Path,
    path: &'a Path,
    initial: &'a Intent,
}

impl CheckBaseline<'_> {
    pub(crate) fn finish(self) -> Result<(), String> {
        let (_, after) = fingerprint(self.checkout)?;
        if after.untracked == self.initial.baseline.untracked {
            return Ok(());
        }
        // Keep the ignored-file fence and retry edits recorded while the card ran.
        let _write = INTENT_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut intent = match read_optional(self.path)? {
            Some(contents) => {
                serde_json::from_slice::<Intent>(&contents).map_err(|error| error.to_string())?
            }
            None => self.initial.clone(),
        };
        intent.baseline.untracked = after.untracked;
        CheckoutGuard::write_intent(self.path, &intent)
    }
}

impl Drop for CheckoutGuard {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.path);
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// True for an untracked file that a Git ignore rule hides from status.
fn is_ignored(root: &Path, file: &str) -> Result<bool, String> {
    let output = crate::execution::checkout_git(root)
        .and_then(|mut command| {
            command
                .current_dir(root)
                // The "./" prefix keeps a file name from reading as pathspec magic.
                .args(["check-ignore", "-q", "--", &format!("./{file}")])
                .output()
        })
        .map_err(|error| error.to_string())?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err("Could not inspect the shared checkout for unpublished changes.".into()),
    }
}

/// Content revision of a checkout file; None when it is gone, and a marker
/// that matches no revision when it cannot be read safely.
fn revision_of_file(root: &Path, file: &str) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    match open_checkout_file(root, Path::new(file)).and_then(|mut f| f.read_to_end(&mut bytes)) {
        Ok(_) => Some(revision_of(&bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some("unreadable".into()),
    }
}

fn fingerprint(root: &Path) -> Result<(bool, Fingerprint), String> {
    use std::io::Read;
    let git = |args: &[&str]| {
        let output = crate::execution::checkout_git(root)
            .and_then(|mut command| command.current_dir(root).args(args).output())
            .map_err(|error| error.to_string())?;
        output
            .status
            .success()
            .then_some(output.stdout)
            .ok_or_else(|| {
                "Could not inspect the shared checkout for unpublished changes.".to_string()
            })
    };
    let status = git(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=all",
    ])?;
    let mut tracked = Sha256::new();
    let mut untracked = Sha256::new();
    if !status.is_empty() {
        tracked.update(git(&[
            "diff",
            "--cached",
            "--raw",
            "--no-abbrev",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
        ])?);
    }
    for entry in status
        .split(|byte| *byte == 0)
        .filter(|entry| entry.len() >= 4)
    {
        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(&entry[3..])
        };
        #[cfg(not(unix))]
        let name = std::ffi::OsStr::new(
            std::str::from_utf8(&entry[3..]).map_err(|error| error.to_string())?,
        );
        let path = root.join(name);
        let mut content = Sha256::new();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {
                let mut file =
                    open_checkout_file(root, Path::new(name)).map_err(|error| error.to_string())?;
                if !file
                    .metadata()
                    .map_err(|error| error.to_string())?
                    .is_file()
                {
                    return Err("A shared checkout path changed while it was inspected.".into());
                }
                let mut buffer = [0; 16384];
                loop {
                    let count = file.read(&mut buffer).map_err(|error| error.to_string())?;
                    if count == 0 {
                        break;
                    }
                    content.update(&buffer[..count]);
                }
            }
            Ok(meta) if meta.is_symlink() => content.update(
                std::fs::read_link(path)
                    .map_err(|error| error.to_string())?
                    .as_os_str()
                    .as_encoded_bytes(),
            ),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        let hash = if entry.starts_with(b"?? ") {
            &mut untracked
        } else {
            &mut tracked
        };
        hash.update(entry);
        hash.update([0]);
        hash.update(content.finalize());
    }
    let encode = |hash: Sha256| {
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    Ok((
        status.is_empty(),
        Fingerprint {
            tracked: encode(tracked),
            untracked: encode(untracked),
        },
    ))
}

#[cfg(target_os = "linux")]
fn open_checkout_file(root: &Path, file: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{open, openat2, Mode, OFlags, ResolveFlags};
    let root = open(
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    Ok(openat2(
        root,
        file,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
    )?
    .into())
}

#[cfg(target_os = "android")]
fn open_checkout_file(root: &Path, file: &Path) -> std::io::Result<std::fs::File> {
    crate::platform::open_phone_file(root, file)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn open_checkout_file(root: &Path, file: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(root.join(file))
}

#[cfg(test)]
mod tests {
    use super::{CheckoutGuard, ACTIVE, INTENT_WRITE};
    use crate::attribution::Delta;
    use crate::fixture::DisposableRepo;
    use crate::types::revision_of;

    #[test]
    fn checkout_guard_recovers_from_poisoned_active_and_intent_write() {
        let _ = std::panic::catch_unwind(|| {
            let _guard = ACTIVE.lock().unwrap();
            panic!("poison ACTIVE");
        });
        let _ = std::panic::catch_unwind(|| {
            let _guard = INTENT_WRITE.lock().unwrap();
            panic!("poison INTENT_WRITE");
        });

        let repo = DisposableRepo::new("checkout-poison");
        let state = DisposableRepo::new("checkout-poison-state");
        let mut guard = CheckoutGuard::claim(&repo.root)
            .expect("claim must recover from poisoned ACTIVE")
            .expect("checkout must be free");
        assert!(guard
            .check_owner(&state.root, "card-1", true)
            .unwrap()
            .is_none());
        guard.persist().unwrap();
        let delta = Delta {
            card_id: "card-1".into(),
            path: "app.rs".into(),
            owner: "worker".into(),
            claim_generation: 0,
            base_revision: revision_of(b"old"),
            result_revision: revision_of(b"new"),
            after: "new".into(),
            recorded_at: chrono::Utc::now(),
        };
        guard
            .retain_edits(&repo.root, &[delta])
            .expect("retain_edits must recover from poisoned INTENT_WRITE");
        drop(guard);

        let reclaimed = CheckoutGuard::claim(&repo.root)
            .expect("claim after drop must succeed")
            .expect("drop must release ACTIVE even when poisoned");
        drop(reclaimed);
    }
}
