//! Attribution: every attributed edit goes through the workspace service.
//!
//! A delta records the file version a card started from and the full resulting
//! content. Deltas are replayed into clean checkouts so two cards' patches can
//! be reconstructed independently of a dirty shared tree.

use crate::types::{file_revision, ClaimError, Revision};
use crate::workspace::Workspace;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

/// One card's edit to one claimed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delta {
    pub card_id: String,
    pub path: String,
    pub owner: String,
    pub claim_generation: u64,
    pub base_revision: Revision,
    pub result_revision: Revision,
    pub after: String,
    pub recorded_at: DateTime<Utc>,
}

/// True when the chronological delta log produces a net change on any path.
/// An edit that is later reverted to its original base revision has zero net
/// change even though `deltas` is non-empty.
pub(crate) fn has_net_changes(deltas: &[Delta]) -> bool {
    let mut by_path: std::collections::BTreeMap<&str, (&Revision, &Revision)> =
        std::collections::BTreeMap::new();
    for delta in deltas {
        by_path
            .entry(&delta.path)
            .and_modify(|(_, last)| *last = &delta.result_revision)
            .or_insert((&delta.base_revision, &delta.result_revision));
    }
    by_path.values().any(|(base, result)| base != result)
}

/// Attribution failures that must be reported, never guessed around.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttributionError {
    Claim(ClaimError),
    Ambiguous { path: String, reason: String },
}

impl fmt::Display for AttributionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claim(err) => write!(f, "{err}"),
            Self::Ambiguous { path, reason } => {
                write!(f, "ambiguous attribution for {path}: {reason}")
            }
        }
    }
}

impl std::error::Error for AttributionError {}

impl From<ClaimError> for AttributionError {
    fn from(err: ClaimError) -> Self {
        Self::Claim(err)
    }
}

/// Log of deltas, in the order the workspace service observed them.
#[derive(Debug, Default)]
pub struct AttributionLog {
    deltas: Vec<Delta>,
}

impl AttributionLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn from_retained_checkout(
        root: &Path,
        deltas: &[Delta],
    ) -> Result<Self, ClaimError> {
        let final_versions: std::collections::BTreeMap<_, _> = deltas
            .iter()
            .map(|delta| (&delta.path, &delta.result_revision))
            .collect();
        for (path, expected) in final_versions {
            let actual = file_revision(root, path)?;
            if actual != *expected {
                return Err(ClaimError::StaleBase {
                    path: path.clone(),
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        Ok(Self {
            deltas: deltas.to_vec(),
        })
    }

    /// Record a delta that was applied on a remote host, where there is no
    /// local file to verify or rewrite. The delta is appended as-is; the
    /// caller guarantees the remote write already happened and the base is the
    /// revision the remote read reported.
    pub(crate) fn push_remote(&mut self, delta: Delta) {
        self.deltas.push(delta);
    }

    /// Record an edit. The file must still match the base version captured
    /// when the claim was made; otherwise the caller is working from a stale
    /// base and the edit is refused.
    pub fn record(
        &mut self,
        ws: &Workspace,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
    ) -> Result<Delta, AttributionError> {
        self.record_from(ws, card_id, path, owner, after, None, None)
    }

    pub(crate) fn create(
        &mut self,
        file: &Path,
        card_id: &str,
        claim: crate::types::FileClaim,
        after: &str,
    ) -> Result<Delta, AttributionError> {
        use std::io::Write;
        // Publish complete contents without ever overwriting a racing creator.
        let tmp = file.with_file_name(format!(".entropy-create-{}", uuid::Uuid::new_v4()));
        let mut out = std::fs::File::create_new(&tmp).map_err(|e| ClaimError::Io(e.to_string()))?;
        let result = out
            .write_all(after.as_bytes())
            .and_then(|_| std::fs::hard_link(&tmp, file));
        drop(out);
        let _ = std::fs::remove_file(tmp);
        result.map_err(|e| ClaimError::Io(format!("create {}: {e}", claim.path)))?;
        let delta = Delta {
            card_id: card_id.into(),
            path: claim.path,
            owner: claim.owner,
            claim_generation: claim.generation,
            base_revision: claim.base_revision,
            result_revision: crate::types::revision_of(after.as_bytes()),
            after: after.into(),
            recorded_at: Utc::now(),
        };
        self.deltas.push(delta.clone());
        Ok(delta)
    }

    pub(crate) fn record_from(
        &mut self,
        ws: &Workspace,
        card_id: &str,
        path: &str,
        owner: &str,
        after: &str,
        expected: Option<&Revision>,
        worker_base: Option<&Revision>,
    ) -> Result<Delta, AttributionError> {
        let claim = ws
            .claim_state(path)?
            .ok_or_else(|| ClaimError::NotFound(path.to_string()))?;
        if claim.owner != owner {
            return Err(AttributionError::Ambiguous {
                path: path.to_string(),
                reason: format!("claim owner is {} but edit came from {owner}", claim.owner),
            });
        }
        // Report conflicting ownership before a stale-base error: a second
        // card touching the same claim is an attribution ambiguity, not a
        // recoverable base mismatch.
        if let Some(other) = self
            .deltas
            .iter()
            .find(|d| d.path == path && d.card_id != card_id)
        {
            // A different card may edit the same path only after a real
            // handoff advanced the claim generation. Otherwise attribution
            // would be ambiguous.
            if other.claim_generation == claim.generation {
                return Err(AttributionError::Ambiguous {
                    path: path.to_string(),
                    reason: "another card already recorded an edit to this claim".to_string(),
                });
            }
        }
        let actual = file_revision(&ws.root, path)?;
        if let Some(expected) = expected.filter(|expected| **expected != actual) {
            return Err(ClaimError::StaleBase {
                path: path.to_string(),
                expected: expected.clone(),
                actual,
            }
            .into());
        }
        if actual != claim.base_revision && worker_base != Some(&claim.base_revision) {
            return Err(ClaimError::StaleBase {
                path: path.to_string(),
                expected: claim.base_revision,
                actual,
            }
            .into());
        }
        ws.fence_edit(path, worker_base.unwrap_or(&claim.base_revision))?;
        // The workspace service owns the write, so the captured delta can
        // never describe content that was not actually applied.
        std::fs::write(ws.root.join(path), after)
            .map_err(|e| ClaimError::Io(format!("write {path}: {e}")))?;
        let delta = Delta {
            card_id: card_id.to_string(),
            path: path.to_string(),
            owner: owner.to_string(),
            claim_generation: claim.generation,
            base_revision: worker_base.cloned().unwrap_or(claim.base_revision),
            result_revision: crate::types::revision_of(after.as_bytes()),
            after: after.to_string(),
            recorded_at: Utc::now(),
        };
        self.deltas.push(delta.clone());
        Ok(delta)
    }

    /// Fold the formatter into the delta for the command that produced the
    /// input. Never amend a different owner, generation, or intervening edit.
    pub(crate) fn amend(
        &mut self,
        ws: &Workspace,
        expected: &Delta,
        formatted: &str,
    ) -> Result<Revision, AttributionError> {
        let path = &expected.path;
        let claim = ws
            .claim_state(path)?
            .ok_or_else(|| ClaimError::NotFound(path.to_string()))?;
        let latest = self
            .deltas
            .iter_mut()
            .rev()
            .find(|delta| &delta.path == path);
        let actual = file_revision(&ws.root, path)?;
        let delta = latest.filter(|delta| {
            **delta == *expected
                && claim.owner == expected.owner
                && claim.generation == expected.claim_generation
                && actual == expected.result_revision
        });
        let delta = delta.ok_or_else(|| AttributionError::Ambiguous {
            path: path.clone(),
            reason: "file or claim changed while formatting".into(),
        })?;
        std::fs::write(ws.root.join(path), formatted)
            .map_err(|err| ClaimError::Io(format!("write {path}: {err}")))?;
        delta.after = formatted.into();
        delta.result_revision = crate::types::revision_of(formatted.as_bytes());
        Ok(delta.result_revision.clone())
    }

    /// All deltas belonging to one card, in observation order.
    pub fn for_card(&self, card_id: &str) -> Vec<Delta> {
        self.deltas
            .iter()
            .filter(|d| d.card_id == card_id)
            .cloned()
            .collect()
    }

    pub fn all(&self) -> &[Delta] {
        &self.deltas
    }
}

/// Apply one card's deltas into a clean checkout, keeping unclaimed dirty
/// files from the source tree so the maintainer's edit is not lost.
pub fn reconstruct(
    ws: &Workspace,
    card_id: &str,
    checkout: &Path,
) -> Result<Vec<Delta>, AttributionError> {
    let deltas = ws.deltas_for(card_id);
    if deltas.is_empty() {
        return Err(AttributionError::Ambiguous {
            path: "<none>".to_string(),
            reason: format!("no deltas recorded for card {card_id}"),
        });
    }
    // 6.07: a failed claim read must not pass for "nothing is claimed".
    let claimed: Vec<String> = ws.claims()?.into_iter().map(|c| c.path).collect();
    for entry in std::fs::read_dir(&ws.root).map_err(|e| ClaimError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ClaimError::Io(e.to_string()))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || claimed.contains(&name) || !ws.is_protected(&name) {
            continue;
        }
        if entry.path().is_file() {
            std::fs::copy(entry.path(), checkout.join(&name))
                .map_err(|e| ClaimError::Io(format!("preserve {name}: {e}")))?;
        }
    }
    for delta in &deltas {
        let target = checkout.join(&delta.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| ClaimError::Io(e.to_string()))?;
        }
        std::fs::write(&target, &delta.after)
            .map_err(|e| ClaimError::Io(format!("apply {}: {e}", delta.path)))?;
    }
    Ok(deltas)
}
