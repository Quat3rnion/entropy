//! Read-only change adapter selection. Keep the scoped credentials here.

use super::outcomes::unavailable_wait_log;
use super::{
    Change, ChangeStatus, Check, Forge, ForgeError, ForgeKind, Pull, Scope, ScopedToken, Target,
};
use super::{FailedCheck, ForgeOutcome, WaitFor};
use crate::controller::Controller;
use crate::forge_cli::GhCli;
use std::sync::Arc;

pub(crate) enum Reader {
    Forge(Arc<dyn Forge>),
    Rest(crate::gitlab::GitLab),
}

impl Reader {
    pub(crate) fn new(
        controller: &Controller,
        project: &str,
        pull: &Pull,
    ) -> Result<Self, ForgeError> {
        if let Some(reader) = &controller.forge_reader {
            if reader.kind() != pull.kind {
                return Err(ForgeError::Denied);
            }
            return Ok(Self::Forge(reader.clone()));
        }
        match pull.kind {
            ForgeKind::GitHub => Ok(Self::Forge(Arc::new(GhCli {
                host: Some(pull.host.clone()),
            }))),
            ForgeKind::GitLab => controller
                .gitlab_client(project, Some(&pull.host))
                .map(Self::Rest)
                .map_err(ForgeError::Read),
        }
    }

    fn scoped(pull: &Pull) -> (ScopedToken, Change) {
        let target = Target::new(&pull.path, &pull.branch);
        let token = ScopedToken::new(pull.kind, target.clone(), Scope::Draft);
        let change = Change {
            target,
            base: String::new(),
            candidate_id: pull.pr.to_string(),
            files: Default::default(),
        };
        (token, change)
    }

    pub(crate) fn status(&self, pull: &Pull) -> Result<ChangeStatus, ForgeError> {
        match self {
            Self::Forge(forge) => {
                let (token, change) = Self::scoped(pull);
                forge.status(&token, &change)
            }
            Self::Rest(rest) => rest.status(&pull.path, pull.pr),
        }
    }

    pub(crate) fn wait(
        &self,
        pull: &Pull,
        status: &ChangeStatus,
        intent: WaitFor,
        fail_fast: bool,
    ) -> ForgeOutcome {
        status.wait_outcome(intent, fail_fast, |check| self.failed_log(pull, check))
    }

    pub(crate) fn failing_checks(
        &self,
        pull: &Pull,
        status: &ChangeStatus,
        timed_out: bool,
    ) -> Vec<FailedCheck> {
        status.failed_checks(
            timed_out,
            |check| self.failed_log(pull, check),
            unavailable_wait_log,
        )
    }

    fn failed_log(&self, pull: &Pull, check: &Check) -> Result<Option<String>, ForgeError> {
        match self {
            Self::Forge(forge) => {
                let (token, change) = Self::scoped(pull);
                forge.failed_log(&token, &change, check)
            }
            Self::Rest(rest) => rest.failed_log(&pull.path, check),
        }
    }
}
