//! Forge references, operations and deterministic in-process adapters.

mod activity;
pub(crate) mod connected;
mod disposition;
pub(crate) mod gitea_api;
pub(crate) mod github_access;
pub(crate) mod github_client;
pub(crate) mod gitlab_access;
pub(crate) mod merged_base;
#[cfg(test)]
mod outcome_tests;
mod outcomes;
mod publication;
mod reading;
mod remote;

pub(crate) use activity::{
    feed_reader, gh_run, github_item, github_items, BOT_CHECK, RUN_DENIED, RUN_GONE,
};
pub use activity::{EventKind, FeedForge, Observation, RemoteEvent};
pub(crate) use disposition::{card_change, CardChange, Context as CardContext};
pub(crate) use outcomes::{log_tail, WaitFor};
pub(crate) use publication::{publisher, MergeIntent};
pub use publication::{PublishForge, PublishedPr};
pub(crate) use reading::Reader;
pub(crate) use remote::{github_remote, safe_part, Pull};
pub use remote::{Destination, Item};

use crate::types::Revision;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// The forge that owns a review.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ForgeKind {
    GitHub,
    GitLab,
}

pub(crate) enum ProjectPatOp<'a> {
    Status,
    Save { origin: &'a str, token: &'a str },
    Remove { origin: &'a str },
}

/// One operation on a project's legacy GitLab token replacement binding.
pub(crate) enum LegacyTokenOp<'a> {
    Status,
    Set { token: &'a str },
    Rotate { token: &'a str },
    Remove,
}

/// One project and target branch, not an account-wide scope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Target {
    pub project_id: String,
    pub branch: String,
    /// The explicit port of an SSH origin. Git pushes and fetches use it;
    /// the web and API host never does. Rows stored without it have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
}

impl Target {
    /// Identify a target branch in a project.
    pub fn new(project_id: impl Into<String>, branch: impl Into<String>) -> Self {
        Self {
            project_id: project_id.into(),
            branch: branch.into(),
            ssh_port: None,
        }
    }
}

/// Required capability for the requested forge operation.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Scope {
    /// Look up, create, or return drafts, but never merge.
    Draft,
    /// Manage drafts and perform a conditional merge.
    Merge,
}

/// In-process credential model. Move it to the publisher; do not log or persist it.
pub struct ScopedToken {
    kind: ForgeKind,
    target: Target,
    scope: Scope,
}

impl ScopedToken {
    /// Model a grant provisioned for one forge, project, and branch.
    pub fn new(kind: ForgeKind, target: Target, scope: Scope) -> Self {
        Self {
            kind,
            target,
            scope,
        }
    }

    pub(crate) fn authorize(
        &self,
        kind: ForgeKind,
        target: &Target,
        scope: Scope,
    ) -> Result<(), ForgeError> {
        if self.kind == kind
            && &self.target == target
            && (scope == Scope::Draft || self.scope == Scope::Merge)
        {
            return Ok(());
        }
        Err(ForgeError::Denied)
    }
}

/// Immutable payload used for lookup, review, and conditional merge.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Change {
    pub target: Target,
    pub base: Revision,
    pub candidate_id: Revision,
    pub files: BTreeMap<String, String>,
}

/// Remote review lifecycle.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ReviewState {
    Draft,
    Returned,
    Merged { revision: Revision },
}

/// Remote review and the exact payload that it accepted.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Review {
    pub id: String,
    pub kind: ForgeKind,
    pub change: Change,
    pub state: ReviewState,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeState {
    Open,
    Merged,
    Closed,
    Draft,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Queued,
    Running,
    Success,
    Failure,
    Cancelled,
    Skipped,
}

impl CheckState {
    pub fn failed(self) -> bool {
        matches!(self, Self::Failure | Self::Cancelled)
    }

    pub fn pending(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Overall {
    Pending,
    Success,
    Failure,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Check {
    pub name: String,
    pub status: CheckState,
    pub url: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChangeStatus {
    pub state: ChangeState,
    pub mergeable: Option<bool>,
    pub head_sha: Revision,
    pub checks: Vec<Check>,
    pub overall: Overall,
    pub review_decision: Option<String>,
    pub merge_commit: Option<Revision>,
}

impl ChangeStatus {
    pub fn overall(checks: &[Check]) -> Overall {
        if checks.iter().any(|check| check.status.failed()) {
            Overall::Failure
        } else if checks.is_empty() || checks.iter().any(|check| check.status.pending()) {
            Overall::Pending
        } else {
            Overall::Success
        }
    }
}

/// A normalized observation. Transport failures are separate from outcomes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ForgeOutcome {
    ChecksPending,
    ChecksPassed,
    ChecksFailed { checks: Vec<FailedCheck> },
    MergePending,
    ReviewPending,
    Approved { head: Revision },
    ChangesRequested,
    Merged { commit: Option<Revision> },
    Closed,
    WaitingForMaintainer { reason: &'static str },
}

/// Failed check evidence. Preserve log errors without losing the check result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailedCheck {
    pub name: String,
    pub url: Option<String>,
    pub log: Result<Option<String>, ForgeError>,
}

/// Forge outcomes that prevent publication or require reconciliation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ForgeError {
    Denied,
    LostResponse,
    Stale {
        actual: Revision,
    },
    MissingReview,
    ReviewConflict,
    RateLimited(std::time::Duration),
    Read(String),
    /// A temporary failure of a step that sent no write.
    Unavailable(String),
}

impl ForgeError {
    /// Classify the error of a read: a later attempt can succeed.
    pub(crate) fn temporary(self) -> Self {
        match self {
            Self::Read(message) => Self::Unavailable(message),
            other => other,
        }
    }
}

impl std::fmt::Display for ForgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(message) | Self::Unavailable(message) => f.write_str(message),
            _ => write!(f, "{self:?}"),
        }
    }
}

/// Remote operations available only with the publisher's credential.
pub trait Forge: Send + Sync {
    fn kind(&self) -> ForgeKind;
    fn head(&self, token: &ScopedToken, target: &Target) -> Result<Revision, ForgeError>;
    fn lookup(&self, token: &ScopedToken, change: &Change) -> Result<Option<Review>, ForgeError>;
    fn draft(&self, token: &ScopedToken, change: &Change) -> Result<Review, ForgeError>;
    fn return_for_revision(
        &self,
        token: &ScopedToken,
        change: &Change,
    ) -> Result<Review, ForgeError>;
    /// Compare the target to `change.base` in the same operation as the merge.
    fn merge(&self, token: &ScopedToken, change: &Change) -> Result<Review, ForgeError>;
    fn status(&self, token: &ScopedToken, change: &Change) -> Result<ChangeStatus, ForgeError>;
    fn failed_log(
        &self,
        _token: &ScopedToken,
        _change: &Change,
        _check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        Ok(None)
    }
}

struct FakeRemote {
    target: Target,
    head: Revision,
    reviews: HashMap<Revision, Review>,
    statuses: HashMap<Revision, ChangeStatus>,
    failed_logs: HashMap<(Revision, String), String>,
    lost_draft: bool,
    lost_merge: bool,
    advance_on_merge: Option<Revision>,
}

impl FakeRemote {
    fn check_base(&self, change: &Change) -> Result<(), ForgeError> {
        if self.head == change.base {
            return Ok(());
        }
        Err(ForgeError::Stale {
            actual: self.head.clone(),
        })
    }

    fn review(&self, change: &Change) -> Result<Option<Review>, ForgeError> {
        match self.reviews.get(&change.candidate_id) {
            Some(review) if &review.change != change => Err(ForgeError::ReviewConflict),
            review => Ok(review.cloned()),
        }
    }
}

macro_rules! fake_adapter {
    ($(#[$meta:meta])* $adapter:ident, $kind:ident, $prefix:literal) => {
        $(#[$meta])*
        #[derive(Clone)]
        pub struct $adapter(Arc<Mutex<FakeRemote>>);

        impl $adapter {
            /// Start an isolated remote for the given target and initial revision.
            pub fn new(target: Target, head: Revision) -> Self {
                Self(Arc::new(Mutex::new(FakeRemote {
                    target,
                    head,
                    reviews: HashMap::new(),
                    statuses: HashMap::new(),
                    failed_logs: HashMap::new(),
                    lost_draft: false,
                    lost_merge: false,
                    advance_on_merge: None,
                })))
            }

            /// Simulate a target update from outside the publisher.
            pub fn advance(&self, actual: Revision) {
                self.0.lock().unwrap().head = actual;
            }

            /// Simulate a target update between the publisher's read and merge.
            pub fn advance_on_next_merge(&self, actual: Revision) {
                self.0.lock().unwrap().advance_on_merge = Some(actual);
            }

            /// Commit the next draft remotely but discard its response.
            pub fn lose_next_draft_response(&self) {
                self.0.lock().unwrap().lost_draft = true;
            }

            /// Commit the next merge remotely but discard its response.
            pub fn lose_next_merge_response(&self) {
                self.0.lock().unwrap().lost_merge = true;
            }

            /// Inspect the target directly from the fake's test control plane.
            pub fn target_revision(&self) -> Revision {
                self.0.lock().unwrap().head.clone()
            }

            /// Count remote reviews, including returned and merged reviews.
            pub fn review_count(&self) -> usize {
                self.0.lock().unwrap().reviews.len()
            }

            pub fn set_status(&self, candidate: &str, status: ChangeStatus) {
                self.0.lock().unwrap().statuses.insert(candidate.into(), status);
            }

            pub fn set_failed_log(&self, candidate: &str, check: &str, log: &str) {
                self.0.lock().unwrap().failed_logs.insert((candidate.into(), check.into()), log.into());
            }

            fn authorized(
                &self,
                token: &ScopedToken,
                target: &Target,
                scope: Scope,
            ) -> Result<std::sync::MutexGuard<'_, FakeRemote>, ForgeError> {
                token.authorize(self.kind(), target, scope)?;
                let remote = self.0.lock().unwrap();
                if &remote.target != target {
                    return Err(ForgeError::Denied);
                }
                Ok(remote)
            }
        }

        impl Forge for $adapter {
            fn kind(&self) -> ForgeKind {
                ForgeKind::$kind
            }

            fn status(&self, token: &ScopedToken, change: &Change) -> Result<ChangeStatus, ForgeError> {
                let remote = self.authorized(token, &change.target, Scope::Draft)?;
                if let Some(status) = remote.statuses.get(&change.candidate_id) {
                    return Ok(status.clone());
                }
                let review = remote.review(change)?.ok_or(ForgeError::MissingReview)?;
                let (state, merge_commit) = match review.state {
                    ReviewState::Draft => (ChangeState::Draft, None),
                    ReviewState::Returned => (ChangeState::Open, None),
                    ReviewState::Merged { revision } => (ChangeState::Merged, Some(revision)),
                };
                Ok(ChangeStatus {
                    state,
                    mergeable: Some(remote.head == change.base),
                    head_sha: change.candidate_id.clone(),
                    checks: vec![],
                    overall: Overall::Pending,
                    review_decision: None,
                    merge_commit,
                })
            }

            fn failed_log(&self, token: &ScopedToken, change: &Change, check: &Check) -> Result<Option<String>, ForgeError> {
                Ok(self.authorized(token, &change.target, Scope::Draft)?
                    .failed_logs.get(&(change.candidate_id.clone(), check.name.clone())).cloned())
            }

            fn head(&self, token: &ScopedToken, target: &Target) -> Result<Revision, ForgeError> {
                Ok(self.authorized(token, target, Scope::Draft)?.head.clone())
            }

            fn lookup(&self, token: &ScopedToken, change: &Change) -> Result<Option<Review>, ForgeError> {
                self.authorized(token, &change.target, Scope::Draft)?.review(change)
            }

            fn draft(&self, token: &ScopedToken, change: &Change) -> Result<Review, ForgeError> {
                let mut remote = self.authorized(token, &change.target, Scope::Draft)?;
                if let Some(review) = remote.review(change)? {
                    return Ok(review);
                }
                remote.check_base(change)?;
                let review = Review {
                    id: format!("{}{}", $prefix, remote.reviews.len() + 1),
                    kind: self.kind(),
                    change: change.clone(),
                    state: ReviewState::Draft,
                };
                remote.reviews.insert(change.candidate_id.clone(), review.clone());
                if std::mem::take(&mut remote.lost_draft) {
                    return Err(ForgeError::LostResponse);
                }
                Ok(review)
            }

            fn return_for_revision(
                &self,
                token: &ScopedToken,
                change: &Change,
            ) -> Result<Review, ForgeError> {
                let mut remote = self.authorized(token, &change.target, Scope::Draft)?;
                let mut review = remote.review(change)?.ok_or(ForgeError::MissingReview)?;
                if matches!(review.state, ReviewState::Merged { .. }) {
                    return Err(ForgeError::ReviewConflict);
                }
                review.state = ReviewState::Returned;
                remote.reviews.insert(change.candidate_id.clone(), review.clone());
                Ok(review)
            }

            fn merge(&self, token: &ScopedToken, change: &Change) -> Result<Review, ForgeError> {
                let mut remote = self.authorized(token, &change.target, Scope::Merge)?;
                let mut review = remote.review(change)?.ok_or(ForgeError::MissingReview)?;
                match review.state {
                    ReviewState::Merged { .. } => return Ok(review),
                    ReviewState::Returned => return Err(ForgeError::ReviewConflict),
                    ReviewState::Draft => {}
                }
                if let Some(actual) = remote.advance_on_merge.take() {
                    remote.head = actual;
                }
                remote.check_base(change)?;
                remote.head.clone_from(&change.candidate_id);
                review.state = ReviewState::Merged { revision: remote.head.clone() };
                remote.reviews.insert(change.candidate_id.clone(), review.clone());
                if std::mem::take(&mut remote.lost_merge) {
                    return Err(ForgeError::LostResponse);
                }
                Ok(review)
            }
        }
    };
}

fake_adapter!(
    /// GitHub-style in-process adapter with draft pull requests.
    GitHub,
    GitHub,
    "PR#"
);
fake_adapter!(
    /// GitLab-style in-process adapter with draft merge requests.
    GitLab,
    GitLab,
    "MR!"
);
