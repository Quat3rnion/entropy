//! Workspace service: the trust boundary for attributed edits.
//!
//! A claim covers a whole file. Insert is atomic, so concurrent requests for
//! the same path produce exactly one owner. Handoff is a compare-and-swap on
//! the claim generation and always takes a fresh read of the file on disk.

use crate::attribution::{AttributionError, AttributionLog, Delta};
use crate::store::{ClaimStore, MemoryStore};
use crate::types::{file_revision, ClaimError, FileClaim, Revision};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Called with a path and its content revision before an edit changes it.
pub(crate) type EditFence = Arc<dyn Fn(&str, &Revision) -> Result<(), String> + Send + Sync>;

pub struct Workspace {
    pub root: PathBuf,
    store: Arc<dyn ClaimStore>,
    log: Mutex<AttributionLog>,
    protected: Mutex<HashSet<String>>,
    fence: Mutex<Option<EditFence>>,
}

impl Workspace {
    pub fn new(root: PathBuf) -> Self {
        Self::with_store(root, Arc::new(MemoryStore::new()))
    }

    pub fn with_store(root: PathBuf, store: Arc<dyn ClaimStore>) -> Self {
        Self {
            root,
            store,
            log: Mutex::new(AttributionLog::new()),
            protected: Mutex::new(HashSet::new()),
            fence: Mutex::new(None),
        }
    }

    /// Record each edit durably before it changes the checkout, so a stop or
    /// a crash at any later point still leaves the edit fenced.
    pub(crate) fn set_edit_fence(&self, fence: EditFence) {
        *self.fence.lock().expect("fence lock") = Some(fence);
    }

    pub(crate) fn fence_edit(&self, path: &str, base: &Revision) -> Result<(), ClaimError> {
        let fence = self.fence.lock().expect("fence lock").clone();
        fence.map_or(Ok(()), |fence| fence(path, base).map_err(ClaimError::Io))
    }

    pub(crate) fn restore_attribution(&self, deltas: &[Delta]) -> Result<(), ClaimError> {
        let restored = AttributionLog::from_retained_checkout(&self.root, deltas)?;
        *self.log.lock().map_err(|e| ClaimError::Io(e.to_string()))? = restored;
        Ok(())
    }

    /// Mark a file as a protected human edit. Reconstruction preserves these
    /// files but ignores other unattributed dirty changes.
    pub fn protect(&self, path: &str) {
        self.protected
            .lock()
            .expect("protect lock")
            .insert(path.to_string());
    }

    pub fn is_protected(&self, path: &str) -> bool {
        self.protected.lock().expect("protect lock").contains(path)
    }

    /// Apply an attributed edit. This is the only path that writes claimed
    /// files: it validates the claim owner and base version, writes the new
    /// content, and records the delta as one operation.
    pub fn edit(
        &self,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
    ) -> Result<Delta, AttributionError> {
        self.edit_from(card_id, path, owner, after, None)
    }

    /// Keep the next command on the revision we wrote, not a later disk
    /// snapshot that could include an unrelated edit.
    pub(crate) fn apply_command_output(
        &self,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
    ) -> Result<(), AttributionError> {
        if self.claim_state(path)?.is_none() {
            self.claim(path, owner)?;
        }
        let mut log = self.log.lock().map_err(|e| ClaimError::Io(e.to_string()))?;
        let delta = log.record_from(self, card_id, path, owner, after, None, None)?;
        self.store.cas(
            path,
            delta.claim_generation,
            FileClaim {
                path: delta.path,
                owner: delta.owner,
                generation: delta.claim_generation,
                base_revision: delta.result_revision,
            },
        )?;
        Ok(())
    }

    pub(crate) fn create_file(
        &self,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
    ) -> Result<Delta, AttributionError> {
        if !crate::policy::canonical_path(path) || self.is_protected(path) {
            return Err(ClaimError::Io("invalid or protected workspace path".into()).into());
        }
        let root = self
            .root
            .canonicalize()
            .map_err(|e| ClaimError::Io(e.to_string()))?;
        let file = root.join(path);
        let parent = file
            .parent()
            .ok_or_else(|| ClaimError::Io("missing parent".into()))?;
        if parent.canonicalize().ok().as_deref() != Some(parent) || !parent.is_dir() {
            return Err(
                ClaimError::Io("parent directory must exist in the workspace".into()).into(),
            );
        }
        let mut log = self.log.lock().map_err(|e| ClaimError::Io(e.to_string()))?;
        let base = crate::types::revision_of(b"");
        let claim = FileClaim {
            path: path.into(),
            owner: owner.into(),
            generation: 0,
            base_revision: base.clone(),
        };
        if !file
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(ClaimError::Io("file already exists".into()).into());
        }
        self.fence_edit(path, &base)?;
        self.store.insert(&claim)?;
        log.create(&file, card_id, claim, after)
    }

    pub(crate) fn edit_from(
        &self,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
        expected: Option<&Revision>,
    ) -> Result<Delta, AttributionError> {
        self.record_edit(card_id, path, owner, after, expected, None)
    }

    /// Record an attributed edit whose new content was already applied on a
    /// remote host (an SSH workspace), so there is no local file to write and
    /// no local base to read. The caller supplies the base revision captured
    /// from the remote read; the claim and delta are recorded in memory so a
    /// handoff can still replay the change into a clean checkout. Sequential
    /// edits by the same owner move the claim base to the new content, exactly
    /// as [`Workspace::rebase`] does locally.
    pub(crate) fn record_remote(
        &self,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
        base_revision: &Revision,
    ) -> Result<Delta, AttributionError> {
        // First touch wins: an unclaimed path is claimed with the supplied
        // base, so a remote card can edit a file it never touched locally.
        if self.claim_state(path)?.is_none() {
            self.store.insert(&FileClaim {
                path: path.to_string(),
                owner: owner.to_string(),
                generation: 0,
                base_revision: base_revision.clone(),
            })?;
        }
        let claim = self
            .claim_state(path)?
            .ok_or_else(|| ClaimError::NotFound(path.to_string()))?;
        if claim.owner != owner {
            return Err(AttributionError::Ambiguous {
                path: path.to_string(),
                reason: format!("claim owner is {} but edit came from {owner}", claim.owner),
            });
        }
        let result_revision = crate::types::revision_of(after.as_bytes());
        let delta = Delta {
            card_id: card_id.to_string(),
            path: path.to_string(),
            owner: owner.to_string(),
            claim_generation: claim.generation,
            base_revision: base_revision.clone(),
            result_revision: result_revision.clone(),
            after: after.to_string(),
            recorded_at: chrono::Utc::now(),
        };
        {
            let mut log = self
                .log
                .lock()
                .map_err(|e| AttributionError::Claim(ClaimError::Io(format!("log lock: {e}"))))?;
            log.push_remote(delta.clone());
        }
        // A same-owner follow-up edit must not be refused as stale: advance the
        // claim base to the content this card just produced remotely.
        self.store.cas(
            path,
            claim.generation,
            FileClaim {
                path: path.to_string(),
                owner: owner.to_string(),
                generation: claim.generation,
                base_revision: result_revision,
            },
        )?;
        Ok(delta)
    }

    /// Include formatting in the delta for a workspace command that has
    /// already written its output. Check both snapshots before replacing it.
    pub(crate) fn record_worker_edit(
        &self,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
        expected: &Revision,
        worker_base: Option<&Revision>,
    ) -> Result<Delta, AttributionError> {
        self.record_edit(card_id, path, owner, after, Some(expected), worker_base)
    }

    fn record_edit(
        &self,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
        expected: Option<&Revision>,
        worker_base: Option<&Revision>,
    ) -> Result<Delta, AttributionError> {
        // First touch wins: an unclaimed path is claimed by the editor, so a
        // controller-run card (or any agent) can edit a file it has never
        // touched without a separate claim step.
        if self.claim_state(path)?.is_none() {
            self.claim(path, owner)?;
        }
        let mut log = self
            .log
            .lock()
            .map_err(|e| AttributionError::Claim(ClaimError::Io(format!("log lock: {e}"))))?;
        log.record_from(self, card_id, path, owner, after, expected, worker_base)
    }

    pub(crate) fn edit_count(&self) -> usize {
        self.log.lock().expect("log lock").all().len()
    }

    pub fn deltas_for(&self, card_id: &str) -> Vec<Delta> {
        self.log.lock().expect("log lock").for_card(card_id)
    }

    pub(crate) fn amend_format(
        &self,
        expected: &Delta,
        formatted: &str,
    ) -> Result<Revision, AttributionError> {
        self.log
            .lock()
            .map_err(|err| ClaimError::Io(format!("log lock: {err}")))?
            .amend(self, expected, formatted)
    }

    /// Claim an unclaimed whole file. The base revision is read from the file
    /// at claim time, so a worker cannot silently start from a stale base.
    pub fn claim(&self, path: &str, owner: &str) -> Result<FileClaim, ClaimError> {
        let base_revision = file_revision(&self.root, path)?;
        let claim = FileClaim {
            path: path.to_string(),
            owner: owner.to_string(),
            generation: 0,
            base_revision,
        };
        match self.store.insert(&claim) {
            Ok(()) => Ok(claim),
            Err(ClaimError::Conflict { owner, .. }) => Err(ClaimError::Conflict {
                path: path.to_string(),
                owner,
            }),
            Err(err) => Err(err),
        }
    }

    /// Hand a claimed file to a new owner. The caller must present the current
    /// generation; a stale generation is rejected. The base revision is always
    /// re-read from disk so the successor starts from the real current content.
    pub fn handoff(
        &self,
        path: &str,
        new_owner: &str,
        expected_generation: u64,
    ) -> Result<FileClaim, ClaimError> {
        let current = self
            .store
            .get(path)?
            .ok_or_else(|| ClaimError::NotFound(path.to_string()))?;
        if current.generation != expected_generation {
            return Err(ClaimError::StaleGeneration {
                path: path.to_string(),
                expected: expected_generation,
                actual: current.generation,
            });
        }
        let base_revision = file_revision(&self.root, path)?;
        let next = FileClaim {
            path: path.to_string(),
            owner: new_owner.to_string(),
            generation: expected_generation + 1,
            base_revision,
        };
        self.store.cas(path, expected_generation, next.clone())?;
        Ok(next)
    }

    /// Release a claim only when the caller presents the current generation.
    /// Advance the claim's base revision to the file's current bytes after
    /// this owner's own recorded edit, so a follow-up edit is not rejected as
    /// stale. Ownership and generation are unchanged; only the base moves to
    /// content this same card produced, which the delta log already records.
    pub fn rebase(&self, path: &str, owner: &str) -> Result<Revision, ClaimError> {
        let current = self
            .store
            .get(path)?
            .ok_or_else(|| ClaimError::NotFound(path.to_string()))?;
        if current.owner != owner {
            // 6.07: an owner mismatch is a conflict, not a stale generation.
            // Reporting one generation as both expected and actual hides the
            // real holder.
            return Err(ClaimError::Conflict {
                path: path.to_string(),
                owner: current.owner,
            });
        }
        let base_revision = file_revision(&self.root, path)?;
        let next = FileClaim {
            path: path.to_string(),
            owner: owner.to_string(),
            generation: current.generation,
            base_revision: base_revision.clone(),
        };
        self.store.cas(path, current.generation, next)?;
        Ok(base_revision)
    }

    pub fn release(&self, path: &str, expected_generation: u64) -> Result<(), ClaimError> {
        self.store.remove(path, expected_generation)
    }

    /// Current claim for a path, including owner and generation.
    pub fn claim_state(&self, path: &str) -> Result<Option<FileClaim>, ClaimError> {
        self.store.get(path)
    }

    /// Current claims, or the storage error. 6.07: a failed read is unknown
    /// state, never an empty list.
    pub fn claims(&self) -> Result<Vec<FileClaim>, ClaimError> {
        self.store.list()
    }
}
