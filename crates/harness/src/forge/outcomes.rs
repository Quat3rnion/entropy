use super::{ChangeState, ChangeStatus, Check, FailedCheck, ForgeError, ForgeOutcome, Overall};

/// Select which result a read-only wait can resolve with.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WaitFor {
    Checks,
    Merge,
    Either,
}

impl ChangeStatus {
    pub(crate) fn terminal_outcome(&self) -> Option<ForgeOutcome> {
        match self.state {
            ChangeState::Merged => Some(ForgeOutcome::Merged {
                commit: self.merge_commit.clone(),
            }),
            ChangeState::Closed => Some(ForgeOutcome::Closed),
            ChangeState::Open | ChangeState::Draft => None,
        }
    }

    pub(crate) fn wait_outcome(
        &self,
        intent: WaitFor,
        fail_fast: bool,
        log: impl FnMut(&Check) -> Result<Option<String>, ForgeError>,
    ) -> ForgeOutcome {
        if let Some(terminal) = self.terminal_outcome() {
            if terminal == ForgeOutcome::Closed || intent != WaitFor::Checks {
                return terminal;
            }
        }
        if intent == WaitFor::Merge {
            return ForgeOutcome::MergePending;
        }
        self.check_outcome(fail_fast, log, unavailable_wait_log)
    }

    pub(crate) fn check_outcome(
        &self,
        fail_fast: bool,
        log: impl FnMut(&Check) -> Result<Option<String>, ForgeError>,
        limited: impl Fn() -> Result<Option<String>, ForgeError>,
    ) -> ForgeOutcome {
        match self.overall {
            Overall::Success => ForgeOutcome::ChecksPassed,
            Overall::Failure
                if fail_fast || !self.checks.iter().any(|check| check.status.pending()) =>
            {
                ForgeOutcome::ChecksFailed {
                    checks: self.failed_checks(false, log, limited),
                }
            }
            Overall::Pending | Overall::Failure => ForgeOutcome::ChecksPending,
        }
    }

    pub(crate) fn failed_checks(
        &self,
        mut logs_limited: bool,
        mut log: impl FnMut(&Check) -> Result<Option<String>, ForgeError>,
        limited: impl Fn() -> Result<Option<String>, ForgeError>,
    ) -> Vec<FailedCheck> {
        self.checks
            .iter()
            .filter(|check| check.status.failed())
            .map(|check| {
                let log = if logs_limited { limited() } else { log(check) };
                logs_limited |= matches!(log, Err(ForgeError::RateLimited(_)));
                FailedCheck {
                    name: check.name.clone(),
                    url: check.url.clone(),
                    log,
                }
            })
            .collect()
    }
}

pub(super) fn unavailable_wait_log() -> Result<Option<String>, ForgeError> {
    Err(ForgeError::Read(
        "log not requested after wait timeout or forge rate limit".into(),
    ))
}

pub(crate) fn log_tail(log: &str) -> String {
    const MAX_TAIL: usize = 4096;
    let log = crate::traces::TraceStore::redact(log);
    let mut start = log.len().saturating_sub(MAX_TAIL);
    while !log.is_char_boundary(start) {
        start += 1;
    }
    log[start..].to_owned()
}
