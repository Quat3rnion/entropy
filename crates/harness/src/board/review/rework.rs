//! One exact replacement reservation per verified review intent.

use super::automation::{self, Admission};
use super::{board_io, Board, BoardError};
use crate::sessions::{Session, SessionStatus};
use rusqlite::{params, Connection, TransactionBehavior};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub base_revision: String,
    pub candidate_revision: String,
    pub reviewer_session: String,
    pub rationale: String,
    pub findings: Vec<String>,
}

pub(super) fn initialize(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS auto_review_rework_consumed (
            predecessor TEXT PRIMARY KEY, successor TEXT UNIQUE NOT NULL
         );
         CREATE TABLE IF NOT EXISTS auto_review_rework_stopped (
            predecessor TEXT PRIMARY KEY
         );",
    )
    .map_err(board_io)
}

impl Board {
    pub(crate) fn preview_review_rework(
        &self,
        admission: &Admission,
    ) -> Result<Option<Snapshot>, BoardError> {
        snapshot_in(&*self.lock()?, admission)
    }

    pub(crate) fn stop_review_rework(
        &self,
        admission: &Admission,
        expected: &Snapshot,
        reason: &'static str,
    ) -> Result<(), BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if snapshot_in(&tx, admission)?.as_ref() == Some(expected) {
            tx.execute(
                "INSERT INTO auto_review_rework_stopped VALUES (?1)",
                [&admission.attempt_id],
            )
            .map_err(board_io)?;
            Board::event(
                &tx,
                &admission.card_id,
                "auto_review.rework_needs_operator",
                &serde_json::json!({"attempt_id": admission.attempt_id, "reason": reason})
                    .to_string(),
            )?;
        }
        tx.commit().map_err(board_io)
    }
}

fn snapshot_in(db: &Connection, admission: &Admission) -> Result<Option<Snapshot>, BoardError> {
    if settled_in(db, &admission.attempt_id)?
        || Board::auto_dispatch_held_in(db, &admission.card_id)?
    {
        return Ok(None);
    }
    automation::rework_snapshot_in(db, admission)
}

pub(super) fn settled_in(db: &Connection, predecessor: &str) -> Result<bool, BoardError> {
    db.prepare(
        "SELECT 1 FROM auto_review_rework_consumed WHERE predecessor=?1
                  UNION ALL SELECT 1 FROM auto_review_rework_stopped WHERE predecessor=?1",
    )
    .and_then(|mut stmt| stmt.exists([predecessor]))
    .map_err(board_io)
}

/// Must run in the same writer transaction as the actual worker reservation.
pub(crate) fn consume_in(
    db: &Connection,
    admission: &Admission,
    expected: &Snapshot,
    reviewer: &Session,
    successor: &str,
) -> Result<bool, BoardError> {
    if successor == admission.attempt_id
        || reviewer.id != expected.reviewer_session
        || reviewer.id == admission.implementer_session
        || reviewer.project != admission.project_id
        || reviewer.profile_id != admission.reviewer.profile_id
        || reviewer.agent != admission.reviewer.agent_name
        || reviewer.status != SessionStatus::Completed
        || reviewer.card_id.is_some()
        || reviewer.parent_id.is_some()
        || !reviewer.is_auto_review()
        || snapshot_in(db, admission)?.as_ref() != Some(expected)
    {
        return Ok(false);
    }
    db.execute(
        "INSERT INTO auto_review_rework_consumed (predecessor, successor) VALUES (?1,?2)",
        params![admission.attempt_id, successor],
    )
    .map_err(board_io)?;
    Board::event(
        db,
        &admission.card_id,
        "auto_review.rework_dispatched",
        &serde_json::json!({"predecessor": admission.attempt_id, "attempt_id": successor})
            .to_string(),
    )?;
    Ok(true)
}
