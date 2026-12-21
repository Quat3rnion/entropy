//! Publisher-only forge interface and adapter selection.

use super::{ChangeState, ChangeStatus, Check, Destination, ForgeError, ForgeKind, ForgeOutcome};
use crate::controller::Controller;
use crate::forge_cli::{GhCli, GlabCli};
use std::{path::Path, sync::Arc};

#[derive(Clone, Debug)]
pub struct PublishedPr {
    pub number: u64,
    pub head: String,
}

/// The worker owns this adapter. Card tools cannot call it or get its credentials.
pub trait PublishForge: Send + Sync {
    fn forge_kind(&self) -> ForgeKind;
    fn base(&self, dest: &Destination) -> Result<String, ForgeError>;
    fn find(&self, dest: &Destination, branch: &str) -> Result<Option<PublishedPr>, ForgeError>;
    fn fetch_base(&self, dest: &Destination, repo: &Path) -> Result<(), ForgeError>;
    /// Fetch the target branch into the objects of `repo` and return its tip.
    fn fetch_target(&self, _dest: &Destination, _repo: &Path) -> Result<String, ForgeError> {
        Err(ForgeError::Read(
            "This publisher cannot fetch the target branch.".into(),
        ))
    }
    fn push(
        &self,
        dest: &Destination,
        repo: &Path,
        branch: &str,
        candidate: &str,
        previous: Option<&str>,
    ) -> Result<(), ForgeError>;
    fn open(
        &self,
        dest: &Destination,
        branch: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<PublishedPr, ForgeError>;
    fn status(&self, dest: &Destination, number: u64) -> Result<ChangeStatus, ForgeError>;
    fn approved(
        &self,
        _dest: &Destination,
        _number: u64,
        status: &ChangeStatus,
    ) -> Result<bool, ForgeError> {
        Ok(reported_approval(status))
    }
    /// Report an approval only when it applies to the observed head.
    fn head_review(
        &self,
        dest: &Destination,
        number: u64,
        status: &ChangeStatus,
    ) -> Result<ForgeOutcome, ForgeError> {
        Ok(review_outcome(status, self.approved(dest, number, status)?))
    }
    fn update_body(
        &self,
        _dest: &Destination,
        _number: u64,
        _body: &str,
    ) -> Result<(), ForgeError> {
        Ok(())
    }
    fn merge(
        &self,
        dest: &Destination,
        number: u64,
        candidate: &str,
        base: &str,
    ) -> Result<(), ForgeError>;
    fn failed_log(
        &self,
        _dest: &Destination,
        _number: u64,
        _check: &Check,
    ) -> Result<Option<String>, ForgeError> {
        Ok(None)
    }
}

pub(crate) fn publisher(
    controller: &Controller,
    dest: &Destination,
) -> Result<Arc<dyn PublishForge>, ForgeError> {
    let forge = controller
        .publish_forge
        .clone()
        .unwrap_or_else(|| match dest.kind {
            ForgeKind::GitHub => Arc::new(GhCli {
                host: Some(dest.host.clone()),
            }),
            ForgeKind::GitLab => Arc::new(GlabCli {
                host: dest.host.clone(),
            }),
        });
    if forge.forge_kind() != dest.kind {
        return Err(ForgeError::Denied);
    }
    Ok(forge)
}

pub(super) fn reported_approval(status: &ChangeStatus) -> bool {
    matches!(
        status.review_decision.as_deref(),
        Some("APPROVED" | "approved")
    )
}

pub(super) fn review_outcome(status: &ChangeStatus, approved: bool) -> ForgeOutcome {
    if approved {
        ForgeOutcome::Approved {
            head: status.head_sha.clone(),
        }
    } else if status.review_decision.as_deref() == Some("CHANGES_REQUESTED") {
        ForgeOutcome::ChangesRequested
    } else {
        ForgeOutcome::ReviewPending
    }
}

pub(crate) enum MergeIntent {
    AfterApproval,
    WhenReady,
}

const MAINTAINER_REASON: &str =
    "Waiting for a maintainer to merge on GitLab (Entropy can't confirm which revision was approved)";

/// Return the review outcome if a gate applies. An automatic merge of a
/// non-draft has no review gate. Call only after checks and the base guard.
pub(super) fn review_gate(
    kind: ForgeKind,
    intent: MergeIntent,
    status: &ChangeStatus,
    review: impl FnOnce() -> Result<ForgeOutcome, ForgeError>,
) -> Result<Option<ForgeOutcome>, ForgeError> {
    if matches!(intent, MergeIntent::AfterApproval) && kind == ForgeKind::GitLab {
        return Ok(Some(ForgeOutcome::WaitingForMaintainer {
            reason: MAINTAINER_REASON,
        }));
    }
    if status.state == ChangeState::Draft {
        return Ok(Some(ForgeOutcome::ReviewPending));
    }
    match intent {
        MergeIntent::AfterApproval => review().map(Some),
        MergeIntent::WhenReady => Ok(None),
    }
}

impl dyn PublishForge + '_ {
    pub(crate) fn checks(
        &self,
        dest: &Destination,
        number: u64,
        status: &ChangeStatus,
    ) -> ForgeOutcome {
        status.check_outcome(
            true,
            |check| self.failed_log(dest, number, check),
            || Ok(None),
        )
    }

    pub(crate) fn review_gate(
        &self,
        dest: &Destination,
        number: u64,
        status: &ChangeStatus,
        intent: MergeIntent,
    ) -> Result<Option<ForgeOutcome>, ForgeError> {
        review_gate(dest.kind, intent, status, || {
            self.head_review(dest, number, status)
        })
    }
}
