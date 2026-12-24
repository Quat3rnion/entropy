//! Read-only forge activity interface and adapter selection.

use super::{ForgeError, ForgeOutcome, Item};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

mod transport;
pub(crate) use transport::{feed_reader, gh_run, github_item, github_items};

// Values of `RemoteEvent::access_pending` that are not a lookup subject of
// their own. A forge username cannot contain a colon.
/// Prefix: the forge did not say whether the account is a bot.
pub(crate) const BOT_CHECK: &str = "bot:";
/// Final: the token cannot read the workflow run of a check.
pub(crate) const RUN_DENIED: &str = "run-denied:";
/// Final: the workflow run of a check does not exist.
pub(crate) const RUN_GONE: &str = "run-gone:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Comment,
    Approved,
    ChangesRequested,
    ReviewComment,
    Opened,
    Closed,
    Merged,
    Reopened,
    Labels,
    Assignees,
    CheckFinished,
    CheckFailed,
    Push,
}

impl EventKind {
    pub(crate) fn outcome(self) -> Option<ForgeOutcome> {
        match self {
            // Activity has event evidence, not a verified head or check rollup.
            Self::CheckFailed => Some(ForgeOutcome::ChecksFailed { checks: vec![] }),
            Self::ChangesRequested => Some(ForgeOutcome::ChangesRequested),
            Self::Merged => Some(ForgeOutcome::Merged { commit: None }),
            Self::Closed => Some(ForgeOutcome::Closed),
            Self::Comment
            | Self::Approved
            | Self::ReviewComment
            | Self::Opened
            | Self::Reopened
            | Self::Labels
            | Self::Assignees
            | Self::CheckFinished
            | Self::Push => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Comment => "Comment",
            Self::Approved => "Review approved",
            Self::ChangesRequested => "Changes requested",
            Self::ReviewComment => "Review comment",
            Self::Opened => "Opened",
            Self::Closed => "Closed",
            Self::Merged => "Merged",
            Self::Reopened => "Reopened",
            Self::Labels => "Labels changed",
            Self::Assignees => "Assignees changed",
            Self::CheckFinished => "Check finished",
            Self::CheckFailed => "Check failed",
            Self::Push => "PR head updated",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemoteEvent {
    pub id: String,
    pub kind: EventKind,
    pub author: Option<String>,
    pub bot: bool,
    /// Write access of the author to the repository; `None` when unknown.
    /// `Some(false)` on a check marks a change from outside the repository.
    pub write_access: Option<bool>,
    /// A lookup that failed and that decides the access: `write_access` is
    /// not final until the forge answers for this subject.
    pub access_pending: Option<String>,
    pub url: String,
    pub text: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub struct Observation {
    pub identity: String,
    pub events: Vec<RemoteEvent>,
    pub state: Option<String>,
    /// A temporary failure left some events out. The next poll reads from the
    /// same time again.
    pub incomplete: bool,
}

/// Read-only transport seam. Neither workers nor CallPolicy have access to it.
pub trait FeedForge: Send + Sync {
    fn poll(&self, item: &Item, since: DateTime<Utc>) -> Result<Observation, ForgeError>;

    fn people(&self, item: &Item) -> Result<Vec<String>, ForgeError>;

    fn validate_user(&self, item: &Item, username: &str) -> Result<String, ForgeError>;

    fn failed_log(&self, _item: &Item, _url: &str) -> Result<Option<String>, ForgeError> {
        Ok(None)
    }

    /// The present write access of an account or `access_pending` subject.
    /// `Ok(None)` means that this forge connection cannot tell. An error is
    /// temporary.
    fn write_access(&self, _item: &Item, _subject: &str) -> Result<Option<bool>, ForgeError> {
        Ok(None)
    }
}
