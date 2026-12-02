//! Project publication limits and prior-policy review of governing changes.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Publication modes in ascending order of restriction.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Policy {
    /// Merge automatically after all required checks pass.
    AutoMerge,
    /// Merge only after a human approves this candidate.
    HumanApproval,
    /// Open a draft; do not merge it.
    DraftPrMr,
    /// Export the patch locally; do not contact a forge.
    PatchOnly,
}

/// Trusted project settings, including files that govern required checks.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectPolicy {
    mode: Policy,
    required_checks: Vec<String>,
    governing_paths: BTreeSet<String>,
}

impl ProjectPolicy {
    pub(crate) const DEFAULT_REVIEW_CHECK: &str = "cargo test --quiet";

    pub(crate) fn with_mode(mut self, mode: Policy) -> Self {
        self.mode = mode;
        self
    }

    /// Define checks in execution order and name their governing files or directories.
    pub fn new<C: Into<String>, P: Into<String>>(
        mode: Policy,
        checks: impl IntoIterator<Item = C>,
        governing_paths: impl IntoIterator<Item = P>,
    ) -> Result<Self, &'static str> {
        let required_checks: Vec<_> = checks.into_iter().map(Into::into).collect();
        let unique: BTreeSet<_> = required_checks.iter().collect();
        if required_checks.is_empty()
            || unique.len() != required_checks.len()
            || required_checks.iter().any(|check| check.trim().is_empty())
        {
            return Err("required checks must be nonempty and unique");
        }
        let governing_paths: BTreeSet<_> = governing_paths.into_iter().map(Into::into).collect();
        if governing_paths.iter().any(|path| !canonical_path(path)) {
            return Err("governing paths must be canonical repository paths");
        }
        Ok(Self {
            mode,
            required_checks,
            governing_paths,
        })
    }

    /// A card can add restrictions but cannot grant itself a stronger capability.
    pub fn effective_mode(&self, card: Option<Policy>) -> Policy {
        self.mode.max(card.unwrap_or(self.mode))
    }

    /// Return the checks defined by the pinned project policy.
    pub fn required_checks(&self) -> &[String] {
        &self.required_checks
    }

    /// Detect edits to a governing file or any file in a governing directory.
    pub fn governs(&self, path: &str) -> bool {
        self.governing_paths.iter().any(|governing| {
            path == governing
                || path
                    .strip_prefix(governing)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        })
    }
}

impl Policy {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::PatchOnly => "patch_only",
            Self::DraftPrMr => "draft_pr",
            Self::HumanApproval => "approval",
            Self::AutoMerge => "auto_merge",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "patch_only" => Self::PatchOnly,
            "draft_pr" => Self::DraftPrMr,
            "approval" => Self::HumanApproval,
            "auto_merge" => Self::AutoMerge,
            _ => return None,
        })
    }
}

/// Recognize unambiguous Git paths before comparing or applying deltas.
pub(crate) fn canonical_path(path: &str) -> bool {
    !path.contains(['\0', '\\'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && part != ".git")
}
