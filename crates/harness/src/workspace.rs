//! Workspace service: the trust boundary for attributed edits.
//!
//! M1.1 establishes the service shape and the failing same-file regression.
//! M1.2 replaces the placeholder claim rule with atomic whole-file claims.

use crate::types::{file_revision, ClaimError, FileClaim};
use std::path::PathBuf;
use std::sync::Mutex;

pub struct Workspace {
    pub root: PathBuf,
    claims: Mutex<Vec<FileClaim>>,
}

impl Workspace {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            claims: Mutex::new(Vec::new()),
        }
    }

    /// Placeholder claim rule: records a claim without checking whether the
    /// same path is already owned. The M1.1 regression is expected to fail
    /// against this implementation; M1.2 makes it atomic.
    pub fn claim(&self, path: &str, owner: &str) -> Result<FileClaim, ClaimError> {
        let base_revision = file_revision(&self.root, path)?;
        let mut claims = self
            .claims
            .lock()
            .map_err(|e| ClaimError::Io(format!("claim lock poisoned: {e}")))?;
        let generation = claims.iter().filter(|c| c.path == path).count() as u64;
        let claim = FileClaim {
            path: path.to_string(),
            owner: owner.to_string(),
            generation,
            base_revision,
        };
        claims.push(claim.clone());
        Ok(claim)
    }

    pub fn claims(&self) -> Vec<FileClaim> {
        self.claims.lock().expect("claims lock").clone()
    }
}
