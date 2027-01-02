use super::*;

impl Controller {
    /// Signal liveness for a dispatched worker run.
    pub fn heartbeat(&self, run_id: &str, note: &str) -> Result<(), String> {
        self.lifecycle
            .heartbeat(run_id, note, None)
            .map_err(|e| e.to_string())
    }

    /// Record the mandatory terminal handoff for a worker run.
    pub fn terminal(&self, run_id: &str, kind: TerminalKind) -> Result<(), String> {
        self.lifecycle
            .terminal(run_id, kind)
            .map_err(|e| e.to_string())?;
        let run = self
            .lifecycle
            .get(run_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("no run {run_id}"))?;
        let notice_kind = match kind {
            TerminalKind::Completed => NotificationKind::Completed,
            TerminalKind::Review => NotificationKind::Question,
            TerminalKind::Blocked => NotificationKind::Blocked,
        };
        let _ = self.notifications.append(
            notice_kind,
            &format!("Worker {kind:?}"),
            &format!("Run {run_id} for card {} handed off", run.card_id),
            Some(&run.card_id),
            None,
        );
        match kind {
            TerminalKind::Completed | TerminalKind::Review => {
                let _ = self.board.request_review(&run.card_id);
            }
            TerminalKind::Blocked => {
                let _ = self.board.block(&run.card_id);
            }
        }
        Ok(())
    }

    /// Mark expired runs stale. At the failure limit, block their cards instead
    /// of allowing a retry. With a project, only the runs of its cards change.
    pub fn reclaim_stale(
        &self,
        timeout: chrono::Duration,
        failure_limit: u32,
        project_id: Option<&str>,
    ) -> Result<ReclaimResult, String> {
        let mut stale = self
            .lifecycle
            .stale_runs(timeout)
            .map_err(|e| e.to_string())?;
        if let Some(project) = project_id {
            stale.retain(|run| {
                self.board
                    .card(&run.card_id)
                    .is_ok_and(|card| card.project_id == project)
            });
        }
        let mut result = ReclaimResult::default();
        for run in stale {
            let failed = self
                .lifecycle
                .fail(&run.id, "heartbeat expired")
                .map_err(|e| e.to_string())?;
            result.failed_runs += 1;
            let failures = self
                .lifecycle
                .card_failure_count(&run.card_id)
                .map_err(|e| e.to_string())?
                .max(failed.failures);
            let card_opt = match self.board.card(&run.card_id) {
                Ok(card) => Some(card),
                Err(crate::board::BoardError::NotFound(_)) => None,
                Err(err) => return Err(err.to_string()),
            };
            let attempts = match self.board.attempts(&run.card_id) {
                Ok(attempts) => attempts,
                Err(crate::board::BoardError::NotFound(_)) => Vec::new(),
                Err(err) => return Err(err.to_string()),
            };
            let matching_open = attempts
                .iter()
                .find(|a| a.id == run.attempt_id && a.finished_at.is_none());
            let any_other_open = attempts
                .iter()
                .any(|a| a.id != run.attempt_id && a.finished_at.is_none());
            let block_card = failures >= failure_limit;
            if block_card {
                if let Some(attempt) = matching_open {
                    let closed = self
                        .board
                        .release_attempt_with_block(
                            &attempt.id,
                            Some((crate::board::BlockKind::Transient, "heartbeat expired")),
                        )
                        .map_err(|err| err.to_string())?;
                    if closed {
                        self.lifecycle
                            .mark_stale_blocked(&run.id)
                            .map_err(|e| e.to_string())?;
                        let _ = self.stop_card_sessions(&run.card_id);
                        if let Err(err) = self.resources.end_card(&run.card_id) {
                            eprintln!("{err}");
                        }
                        result.blocked.insert(run.card_id.clone());
                    }
                } else if !any_other_open
                    && card_opt
                        .as_ref()
                        .is_some_and(|card| card.status == crate::board::CardStatus::Running)
                {
                    self.board
                        .block(&run.card_id)
                        .map_err(|err| err.to_string())?;
                    self.lifecycle
                        .mark_stale_blocked(&run.id)
                        .map_err(|e| e.to_string())?;
                    let _ = self.stop_card_sessions(&run.card_id);
                    if let Err(err) = self.resources.end_card(&run.card_id) {
                        eprintln!("{err}");
                    }
                    result.blocked.insert(run.card_id.clone());
                }
            } else if let Some(attempt) = matching_open {
                let released = self
                    .board
                    .release_attempt_and_hold(&attempt.id)
                    .map_err(|err| err.to_string())?;
                if released {
                    let _ = self.stop_card_sessions(&run.card_id);
                    if let Err(err) = self.resources.end_card(&run.card_id) {
                        eprintln!("{err}");
                    }
                    result.reclaimed.insert(run.card_id.clone());
                }
            } else if !any_other_open
                && card_opt
                    .as_ref()
                    .is_none_or(|card| card.status != crate::board::CardStatus::Running)
            {
                result.reclaimed.insert(run.card_id.clone());
            }
            if let Err(err) = self.lifecycle.terminal(&run.id, TerminalKind::Blocked) {
                eprintln!("{err}");
            }
            // A hung run must not keep its slots until the maximum hold.
            if let Err(err) = self.resources.end_run(&run.id) {
                eprintln!("{err}");
            }
        }
        result.reclaimed.retain(|id| !result.blocked.contains(id));
        Ok(result)
    }

    pub fn run_state(&self, run_id: &str) -> Result<Option<RunState>, String> {
        Ok(self
            .lifecycle
            .get(run_id)
            .map_err(|e| e.to_string())?
            .map(|run| run.state))
    }

    pub(crate) fn stop_card_sessions(&self, card_id: &str) -> Result<(), String> {
        if let Some(stream) = self.card_streams.active(card_id) {
            if let Some(id) = stream.request_stop()? {
                // An agent can report completion before its verifier finishes.
                // Stop the latest linked session even if its model turn ended.
                match self.sessions.stop(&id, None) {
                    Ok(report) => {
                        if let Some(error) = report.cleanup_error {
                            // The stop committed; say so before the cleanup
                            // failure so no caller repeats the stop.
                            return Err(format!(
                                "session {id} stopped; resource cleanup failed: {error}"
                            ));
                        }
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
        }
        Ok(())
    }

    /// Cancel a card so it releases capacity and cannot be dispatched again.
    pub fn cancel(&self, card_id: &str) -> Result<(), String> {
        self.cancel_card(card_id).map_err(|e| e.to_string())?;
        self.stop_card_sessions(card_id)?;
        self.budgets.cancel(card_id).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn cancel_card(
        &self,
        card_id: &str,
    ) -> Result<crate::board::Card, crate::board::BoardError> {
        let card = self.board.cancel(card_id)?;
        self.resources
            .end_card(card_id)
            .map_err(crate::board::BoardError::Io)?;
        Ok(card)
    }

    /// Block a card and stop any guarded work started for it.
    pub fn block_card(
        &self,
        card_id: &str,
        kind: crate::board::BlockKind,
        reason: &str,
    ) -> Result<crate::board::Card, crate::board::BoardError> {
        let card = self
            .board
            .block_card(card_id, kind, reason)
            .and_then(|card| self.end_moved_card(card))?;
        self.stop_card_sessions(card_id)
            .map_err(crate::board::BoardError::Io)?;
        Ok(card)
    }

    /// Archive a card and stop any guarded work started for it.
    pub(crate) fn archive_card(
        &self,
        card_id: &str,
    ) -> Result<crate::board::Card, crate::board::BoardError> {
        let card = self
            .board
            .archive(card_id)
            .and_then(|card| self.end_moved_card(card))?;
        self.stop_card_sessions(card_id)
            .map_err(crate::board::BoardError::Io)?;
        Ok(card)
    }

    pub(crate) fn end_moved_card(
        &self,
        card: crate::board::Card,
    ) -> Result<crate::board::Card, crate::board::BoardError> {
        if card.status != crate::board::CardStatus::Running {
            self.resources
                .end_card(&card.id)
                .map_err(crate::board::BoardError::Io)?;
        }
        Ok(card)
    }
}
