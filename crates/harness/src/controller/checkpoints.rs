use super::*;

impl Controller {
    /// A stored root must still be the session's enrolled workspace or the
    /// card's recorded worktree. Rewind never provisions a checkout.
    fn checkpoint_root(
        &self,
        root: &std::path::Path,
        project: &str,
        card: Option<&str>,
    ) -> Result<(), String> {
        if root.as_os_str().is_empty() {
            return Ok(());
        }
        let mut locations = self
            .board
            .project(project)
            .map_err(|err| err.to_string())?
            .directory
            .into_iter()
            .collect::<Vec<_>>();
        if let Some(card) = card {
            if let Some((path, ..)) = self.forge.worktree_get(card)? {
                locations.push(path);
            }
        }
        if locations
            .iter()
            .any(|path| std::fs::canonicalize(path).is_ok_and(|path| path == root))
        {
            Ok(())
        } else {
            Err("The checkpoint workspace is no longer enrolled.".into())
        }
    }

    fn chat_rewind_project(&self, session: &str) -> Result<String, String> {
        if self
            .sessions
            .is_card_run(session)
            .map_err(|err| err.to_string())?
        {
            return Err("Restore card runs from the card transcript.".into());
        }
        let session = self
            .sessions
            .get(session)
            .map_err(|err| err.to_string())?
            .ok_or("Chat session not found.")?;
        if session.is_auto_review() {
            return Err(crate::sessions::AUTO_REVIEW_READ_ONLY.into());
        }
        Ok(session.project)
    }

    fn chat_rewind_rows(
        &self,
        id: &str,
        boundary: i64,
        retry: bool,
        step: usize,
        entries: &[crate::sessions::TranscriptEntry],
    ) -> Result<Vec<crate::checkpoints::Checkpoint>, String> {
        let active: std::collections::HashSet<_> = entries
            .iter()
            .filter(|entry| entry.role != crate::harness_notice::ROLE)
            .filter(|entry| !entry.reverted || (retry && entry.redoable))
            .map(|entry| entry.index)
            .collect();
        Ok(self
            .checkpoints
            .list(Some(id), None)?
            .into_iter()
            .filter(|row| {
                row.message_index.is_some_and(|index| {
                    active.contains(&index)
                        && (index > boundary || (index == boundary && row.step >= step))
                })
            })
            .collect())
    }

    fn apply_session_undo(
        &self,
        id: &str,
        boundary: Option<i64>,
        rows: Vec<crate::checkpoints::Checkpoint>,
        prior: Option<(String, Option<i64>, String)>,
        force: bool,
    ) -> Result<crate::checkpoints::RestoreReport, String> {
        let (report, mut reverse) = self.checkpoints.restore(rows, force)?;
        let marker = if let Some((marker, _, plan)) = prior {
            reverse.merge(serde_json::from_str(&plan).map_err(|err| err.to_string())?);
            marker
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        self.sessions
            .mark_reverted(
                id,
                &marker,
                boundary,
                &serde_json::to_string(&reverse).map_err(|err| err.to_string())?,
            )
            .map_err(|err| err.to_string())?;
        Ok(report)
    }

    pub(crate) fn rewind_session(
        &self,
        id: &str,
        redo: bool,
        force: bool,
    ) -> Result<crate::checkpoints::RestoreReport, String> {
        let _lease = self.checkpoints.session_lease(id)?;
        let session = self
            .sessions
            .get(id)
            .map_err(|err| err.to_string())?
            .ok_or("Session not found.")?;
        if session.is_auto_review() {
            return Err(crate::sessions::AUTO_REVIEW_READ_ONLY.into());
        }
        let card = self
            .sessions
            .card_for_session(id)
            .map_err(|err| err.to_string())?;
        if let Some(card) = card.as_deref() {
            self.check_card_idle(card)?;
        }
        if redo {
            let (marker, _, json) = self
                .sessions
                .rewind(id)
                .map_err(|err| err.to_string())?
                .ok_or("There is no undo to redo.")?;
            let plan: crate::checkpoints::Plan =
                serde_json::from_str(&json).map_err(|err| err.to_string())?;
            self.checkpoint_root(&plan.root, &session.project, card.as_deref())?;
            let report = self.checkpoints.redo(&plan, force)?;
            self.sessions
                .mark_redone(id, &marker)
                .map_err(|err| err.to_string())?;
            return Ok(report);
        }
        if let Some(card) = card.as_deref() {
            let rows = self
                .checkpoints
                .list(None, Some(card))?
                .into_iter()
                .filter(|row| row.session_id.as_deref() == Some(id))
                .collect::<Vec<_>>();
            if rows.is_empty() {
                return Err("There is no checkpoint for this card run.".into());
            }
            for row in &rows {
                self.checkpoint_root(&row.root, &session.project, Some(card))?;
            }
            return self.apply_session_undo(id, None, rows, None, force);
        }
        let entries = self
            .sessions
            .transcript(id)
            .map_err(|err| err.to_string())?;
        let boundary = entries
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, entry)| {
                if entry.reverted {
                    return None;
                }
                if matches!(entry.role.as_str(), "steer" | "queued" | "forge_event") {
                    return Some(entry.index);
                }
                if entry.role != "user" {
                    return None;
                }
                let command = entries[i + 1..]
                    .iter()
                    .find(|next| {
                        !matches!(
                            next.role.as_str(),
                            "attachments" | crate::harness_notice::ROLE
                        )
                    })
                    .is_some_and(|next| {
                        next.role == "system" && next.text.starts_with("custom command: ")
                    });
                (!entry.text.trim_start().starts_with('/') || command).then_some(entry.index)
            })
            .ok_or("There is no agent turn to undo.")?;
        let rows = self.chat_rewind_rows(id, boundary, false, 0, &entries)?;
        for row in &rows {
            self.checkpoint_root(&row.root, &session.project, None)?;
        }
        self.apply_session_undo(id, Some(boundary), rows, None, force)
    }

    fn check_card_idle(&self, id: &str) -> Result<crate::board::Card, String> {
        let card = self.board.card(id).map_err(|err| err.to_string())?;
        if card.status == crate::board::CardStatus::Running {
            Err("Wait for the card run to finish before restoring.".into())
        } else {
            Ok(card)
        }
    }

    pub(crate) fn checkpoint_action(
        &self,
        checkpoint: &crate::checkpoints::Checkpoint,
        force: Option<bool>,
    ) -> Result<serde_json::Value, String> {
        if let Some(card_id) = checkpoint.card_id.as_deref() {
            let session = checkpoint.session_id.as_deref();
            let _lease = session
                .map(|id| self.checkpoints.session_lease(id))
                .transpose()?;
            let card = self.check_card_idle(card_id)?;
            self.checkpoint_root(&checkpoint.root, &card.project_id, Some(card_id))?;
            return match force {
                Some(force) => {
                    let rows = self.checkpoints.card_rows(checkpoint)?;
                    let report = if let Some(session) = session {
                        self.apply_session_undo(session, None, rows, None, force)?
                    } else {
                        self.checkpoints.restore(rows, force)?.0
                    };
                    Ok(serde_json::json!(report))
                }
                None => self
                    .checkpoints
                    .card_preview(checkpoint)
                    .map(|preview| serde_json::json!(preview)),
            };
        }
        let id = checkpoint
            .session_id
            .as_deref()
            .ok_or("Checkpoint has no chat session.")?;
        let boundary = checkpoint
            .message_index
            .ok_or("Checkpoint has no message index.")?;
        let _lease = self.checkpoints.session_lease(id)?;
        let project = self.chat_rewind_project(id)?;
        let entries = self
            .sessions
            .transcript(id)
            .map_err(|err| err.to_string())?;
        let entry = entries
            .iter()
            .find(|entry| entry.index == boundary)
            .ok_or("Checkpoint turn not found.")?;
        let prior = self
            .sessions
            .rewind(id)
            .map_err(|err| err.to_string())?
            .filter(|(_, index, _)| *index == Some(boundary));
        let retry = prior.is_some() && entry.redoable;
        if entry.reverted && !retry {
            return Err("This turn is already reverted.".into());
        }
        let rows = self.chat_rewind_rows(id, boundary, retry, checkpoint.step, &entries)?;
        for row in &rows {
            self.checkpoint_root(&row.root, &project, None)?;
        }
        match force {
            Some(force) => self
                .apply_session_undo(id, Some(boundary), rows, prior, force)
                .map(|report| serde_json::json!(report)),
            None => self
                .checkpoints
                .preview(Some(checkpoint), rows)
                .map(|preview| serde_json::json!(preview)),
        }
    }
}
