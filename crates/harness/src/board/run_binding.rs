//! Durable identities for automatic implementation, recorded before model I/O.

use super::review::automation::{Admission, Identity};
use super::{board_io, review, Board, BoardError, CardStatus};
use crate::sessions::{Session, SessionStatus};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub implementer: Identity,
    pub reviewer: Identity,
    pub work_policy_stamp: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Bound {
    pub project_id: String,
    pub card_id: String,
    pub attempt_id: String,
    pub session_id: String,
    pub pending: Pending,
}

pub(super) fn initialize(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS autonomous_run_bindings (
            attempt_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, card_id TEXT NOT NULL,
            pending TEXT NOT NULL, continuation_of TEXT, session_id TEXT
         );
         CREATE INDEX IF NOT EXISTS autonomous_run_bindings_session
           ON autonomous_run_bindings(session_id);",
    )
    .map_err(board_io)
}

impl Board {
    pub(crate) fn store_autonomous_run_binding_in(
        db: &Connection,
        attempt_id: &str,
        project_id: &str,
        card_id: &str,
        pending: &Pending,
        continuation_of: Option<&str>,
    ) -> Result<(), BoardError> {
        let encoded =
            serde_json::to_string(pending).map_err(|err| BoardError::Corrupt(err.to_string()))?;
        db.execute(
            "INSERT INTO autonomous_run_bindings
             (attempt_id, project_id, card_id, pending, continuation_of)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![attempt_id, project_id, card_id, encoded, continuation_of],
        )
        .map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn bind_autonomous_run_session(
        &self,
        attempt_id: &str,
        session: &Session,
    ) -> Result<bool, BoardError> {
        if session.id.is_empty()
            || session.parent_id.is_some()
            || session.status != SessionStatus::Running
        {
            return Ok(false);
        }
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let row: Option<(String, String, String, Option<String>, String)> = tx
            .query_row(
                "SELECT b.project_id, b.card_id, b.pending, b.continuation_of, a.payload
                 FROM autonomous_run_bindings b JOIN attempts a ON a.id=b.attempt_id
                 JOIN cards c ON c.id=b.card_id
                 WHERE b.attempt_id=?1 AND b.session_id IS NULL
                   AND a.card_id=b.card_id AND a.status='reserved' AND c.status='running'
                   AND c.project_id=b.project_id AND json_extract(a.payload,'$.finished_at') IS NULL
                   AND a.rowid=(SELECT MAX(rowid) FROM attempts WHERE card_id=b.card_id)",
                [attempt_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(board_io)?;
        let Some((project, card, pending, continuation_of, attempt)) = row else {
            return Ok(false);
        };
        let pending = decode(&pending)?;
        if session.project != project
            || session.card_id.as_deref() != Some(&card)
            || session.profile_id != pending.implementer.profile_id
            || session.agent != pending.implementer.agent_name
            || Self::card_in(&tx, &card)?.owner_profile != pending.implementer.profile_id
            || Self::auto_review_policy_stamp_in(&tx, &project)? != pending.work_policy_stamp
        {
            return Ok(false);
        }
        if let Some(previous) = continuation_of {
            let Some(bound) = Self::autonomous_run_binding_in(&tx, &previous)? else {
                return Ok(false);
            };
            if bound.project_id != project
                || bound.card_id != card
                || bound.session_id != session.id
                || bound.pending != pending
            {
                return Ok(false);
            }
        } else {
            let attempt: super::Attempt = serde_json::from_str(&attempt)
                .map_err(|err| BoardError::Corrupt(err.to_string()))?;
            if session.created_at < attempt.reserved_at
                || tx
                    .prepare("SELECT 1 FROM autonomous_run_bindings WHERE session_id=?1")
                    .and_then(|mut stmt| stmt.exists([&session.id]))
                    .map_err(board_io)?
            {
                return Ok(false);
            }
        }
        tx.execute(
            "UPDATE autonomous_run_bindings SET session_id=?2 WHERE attempt_id=?1",
            params![attempt_id, session.id],
        )
        .map_err(board_io)?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(crate) fn autonomous_run_binding_in(
        db: &Connection,
        attempt_id: &str,
    ) -> Result<Option<Bound>, BoardError> {
        let row: Option<(String, String, String, String)> = db
            .query_row(
                "SELECT project_id,card_id,session_id,pending FROM autonomous_run_bindings
                 WHERE attempt_id=?1 AND session_id IS NOT NULL",
                [attempt_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(board_io)?;
        row.map(|(project_id, card_id, session_id, pending)| {
            Ok(Bound {
                project_id,
                card_id,
                attempt_id: attempt_id.into(),
                session_id,
                pending: decode(&pending)?,
            })
        })
        .transpose()
    }

    pub(crate) fn autonomous_run_binding(
        &self,
        attempt_id: &str,
    ) -> Result<Option<Bound>, BoardError> {
        Self::autonomous_run_binding_in(&*self.lock()?, attempt_id)
    }

    /// The sessions bound to this attempt and to the attempt it continues.
    pub(crate) fn autonomous_run_sessions(
        &self,
        attempt_id: &str,
    ) -> Result<Vec<String>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare(
                "SELECT session_id FROM autonomous_run_bindings
                 WHERE session_id IS NOT NULL AND (attempt_id=?1 OR attempt_id=(
                     SELECT continuation_of FROM autonomous_run_bindings WHERE attempt_id=?1))",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([attempt_id], |row| row.get(0))
            .map_err(board_io)?;
        rows.collect::<Result<_, _>>().map_err(board_io)
    }

    pub(crate) fn autonomous_attempt_matches(
        &self,
        project: &str,
        card: &str,
        attempt: &str,
        session: &str,
        binding: &Pending,
    ) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(board_io)?;
        let running: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts a JOIN cards c ON c.id=a.card_id
             WHERE a.id=?1 AND c.id=?2 AND c.status='running' AND a.status='reserved')",
                params![attempt, card],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        Ok(running
            && Self::auto_review_policy_stamp_in(&tx, project)? == binding.work_policy_stamp
            && Self::autonomous_run_binding_in(&tx, attempt)?.is_some_and(|row| {
                row.project_id == project
                    && row.card_id == card
                    && row.session_id == session
                    && row.pending == *binding
            }))
    }

    /// Project the actual worker binding only for the current verified review
    /// candidate. The runner must still revalidate both identities, the
    /// actual session and this candidate when it claims and applies review.
    pub(crate) fn autonomous_review_admission(
        &self,
        card_id: &str,
    ) -> Result<Option<Admission>, BoardError> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(board_io)?;
        let card = Self::card_in(&tx, card_id)?;
        if card.status == CardStatus::Ready && review::rework::retry_in(&tx, card_id)?.is_some() {
            drop(tx);
            drop(db);
            return Ok(self
                .pending_auto_review_rework(card_id)?
                .filter(|a| !a.manual));
        }
        if card.status != CardStatus::Review && !(card.status == CardStatus::Ready && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM auto_review_claims WHERE card_id=?1 AND attempt_id=?2 AND result='\"rework_pending\"')",
            params![card_id, review::current_attempt(&tx, card_id)?], |row| row.get::<_, bool>(0)
        ).map_err(board_io)?) {
            return Ok(None);
        }
        match review::require_not_pending(&tx, card_id) {
            Ok(()) => {}
            Err(BoardError::ReviewConflict(_)) => return Ok(None),
            Err(error) => return Err(error),
        }
        let Some((attempt, candidate_revision)) = review::verified_current_revision(&tx, card_id)?
        else {
            return Ok(None);
        };
        let Some(bound) = Self::autonomous_run_binding_in(&tx, &attempt)? else {
            return Ok(None);
        };
        if bound.project_id != card.project_id
            || bound.card_id != card_id
            || bound.pending.implementer.profile_id != card.owner_profile
            || Self::auto_review_policy_stamp_in(&tx, &card.project_id)?
                != bound.pending.work_policy_stamp
            || !tx
                .prepare("SELECT 1 FROM attempts WHERE id=?1 AND card_id=?2 AND status='finished'")
                .and_then(|mut stmt| stmt.exists(params![attempt, card_id]))
                .map_err(board_io)?
        {
            return Ok(None);
        }
        Ok(Some(Admission {
            project_id: bound.project_id,
            card_id: bound.card_id,
            attempt_id: bound.attempt_id,
            candidate_revision,
            implementer_session: bound.session_id,
            implementer: bound.pending.implementer,
            reviewer: bound.pending.reviewer,
            work_policy_stamp: bound.pending.work_policy_stamp,
            manual: false,
        }))
    }
}

fn decode(text: &str) -> Result<Pending, BoardError> {
    serde_json::from_str(text).map_err(|err| BoardError::Corrupt(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentScope;
    use crate::auto_triage::decision::Decision;
    use crate::controller::Controller;
    use crate::sandbox::ProjectSettings;

    #[test]
    fn autonomous_run_binding_accepts_only_the_actual_fresh_session_or_exact_continuation() {
        let c = Controller::open_fixture(&Controller::scratch("run-binding"), 1).unwrap();
        let project = c.board.create_project("Binding").unwrap().id;
        let settings = ProjectSettings {
            auto_triage: true,
            auto_review_profile: Some("reviewer-profile".into()),
            auto_review_binding: Some("reviewer-fixture".into()),
            ..Default::default()
        };
        c.board.set_project_settings(&project, &settings).unwrap();
        let card = c
            .board
            .create_triage_card(&project, "Update", "", 1)
            .unwrap();
        let claim = c.board.claim_auto_triage(&card).unwrap().unwrap();
        c.board.apply_auto_triage(&claim, &Decision::parse(
            r#"{"kind":"single","specification":{"goal":"Update","approach":"Edit it","acceptance_checks":["Verify it"]}}"#,
        ).unwrap()).unwrap();
        c.board
            .promote_auto_triaged_if_clear(&project, &card.id, &settings)
            .unwrap();
        let stamp = c.board.auto_review_policy_stamp(&project).unwrap();
        let identity = |profile: &str, agent: &str| Identity {
            profile_id: profile.into(),
            agent_name: agent.into(),
            scope: AgentScope::Project(project.clone()),
            fingerprint: format!("{agent}-fixture"),
        };
        let pending = Pending {
            implementer: identity(crate::profiles::GENERAL, "worker"),
            reviewer: identity("reviewer-profile", "reviewer"),
            work_policy_stamp: stamp,
        };
        let stale_session = c.sessions.create_card_profile("worker", &card).unwrap();
        let claim = |attempt: &str, phase: Option<&str>, continuation, binding: &Pending| {
            c.dispatcher
                .claim_autonomous_card_run(
                    &project,
                    &card.id,
                    attempt,
                    &c.lifecycle,
                    phase,
                    &settings,
                    binding,
                    continuation,
                    None,
                )
                .unwrap()
                .is_some()
        };
        assert!(claim("first", None, None, &pending));
        assert!(!c
            .board
            .bind_autonomous_run_session("first", &stale_session)
            .unwrap());
        let session = c.sessions.create_card_profile("worker", &card).unwrap();
        let wrong_worker = Session {
            agent: "another".into(),
            ..session.clone()
        };
        assert!(!c
            .board
            .bind_autonomous_run_session("first", &wrong_worker)
            .unwrap());
        let wrong_card = Session {
            card_id: None,
            ..session.clone()
        };
        assert!(!c
            .board
            .bind_autonomous_run_session("first", &wrong_card)
            .unwrap());
        assert!(c
            .board
            .bind_autonomous_run_session("first", &session)
            .unwrap());
        assert!(!c
            .board
            .bind_autonomous_run_session("first", &session)
            .unwrap());

        let phase = "the exact parked phase";
        c.board.release_for_model_phase("first", phase).unwrap();
        let mut drift = pending.clone();
        drift.implementer.fingerprint = "different generation".into();
        assert!(!claim(
            "drift",
            Some(phase),
            Some(("first", &session.id)),
            &drift
        ));
        assert!(!claim(
            "spoof",
            Some(phase),
            Some(("first", "different-session")),
            &pending
        ));
        assert!(claim(
            "resumed",
            Some(phase),
            Some(("first", &session.id)),
            &pending
        ));
        let another = c.sessions.create_card_profile("worker", &card).unwrap();
        assert!(!c
            .board
            .bind_autonomous_run_session("resumed", &another)
            .unwrap());
        assert!(c
            .board
            .bind_autonomous_run_session("resumed", &session)
            .unwrap());
        assert_eq!(
            c.board
                .autonomous_run_binding("resumed")
                .unwrap()
                .unwrap()
                .session_id,
            session.id
        );
        c.board.release_for_model_phase("resumed", phase).unwrap();
        assert!(!claim(
            "old-predecessor",
            Some(phase),
            Some(("first", &session.id)),
            &pending
        ));

        c.board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    auto_triage: false,
                    ..settings.clone()
                },
            )
            .unwrap();
        c.board.set_project_settings(&project, &settings).unwrap();
        assert!(!claim(
            "stale-policy",
            Some(phase),
            Some(("resumed", &session.id)),
            &pending
        ));
        assert!(c
            .board
            .autonomous_run_binding("stale-policy")
            .unwrap()
            .is_none());
    }
}
