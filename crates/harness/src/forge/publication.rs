//! Publisher-only forge interface and adapter selection.

use super::{ChangeStatus, Check, Destination, ForgeError, ForgeKind};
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
        Ok(matches!(
            status.review_decision.as_deref(),
            Some("APPROVED" | "approved")
        ))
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
