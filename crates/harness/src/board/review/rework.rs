//! One exact replacement reservation per verified review intent.

use super::automation::{self, Admission};
use super::{board_io, Board, BoardError};
use crate::sessions::{Session, SessionStatus};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// The current attempt owns one reservation, even on a retry.
    pub predecessor: String,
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
                [&expected.predecessor],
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

pub(super) fn snapshot_in(
    db: &Connection,
    admission: &Admission,
) -> Result<Option<Snapshot>, BoardError> {
    let Some(current) = super::current_attempt(db, &admission.card_id)? else {
        return Ok(None);
    };
    if settled_in(db, &current)? || Board::auto_dispatch_held_in(db, &admission.card_id)? {
        return Ok(None);
    }
    automation::rework_snapshot_in(db, admission)
}

/// Walk only completed, explicitly unblocked failures. A release alone,
/// a parked interaction, or an unknown outcome never grants a new attempt.
pub(crate) struct Retry {
    pub source: String,
    pub first_dispatch: i64,
}

pub(crate) fn retry_in(db: &Connection, card: &str) -> Result<Option<Retry>, BoardError> {
    let Some(mut current) = super::current_attempt(db, card)? else {
        return Ok(None);
    };
    let mut first_dispatch = None;
    loop {
        let link: Option<(String,i64)> = db.query_row(
            "SELECT r.predecessor, d.seq FROM auto_review_rework_consumed r
             JOIN attempts a ON a.id=r.successor AND a.card_id=?1
             JOIN attempts p ON p.id=r.predecessor AND p.card_id=?1 AND p.rowid<a.rowid
             JOIN events d ON d.card_id=?1 AND d.kind='auto_review.rework_dispatched'
               AND json_extract(d.detail,'$.attempt_id')=a.id
             WHERE r.successor=?2 AND a.status='released' AND json_extract(a.payload,'$.finished_at') IS NOT NULL",
            params![card,current], |row| Ok((row.get(0)?, row.get(1)?))
        ).optional().map_err(board_io)?;
        let Some((previous, dispatch)) = link else {
            break;
        };
        // Require the exact lifecycle between reservations. Do not ignore
        // review edits, policy/contract changes, other attempts or moves.
        let mut stmt = db.prepare(
            "SELECT kind,detail FROM events WHERE card_id=?1 AND seq>?2 AND (?3 IS NULL OR seq<?3)
             AND ((kind LIKE 'card.%' AND kind!='card.inspected') OR kind LIKE 'review.%'
               OR kind IN ('completion.contract_set','attempt.reserved','attempt.run_outcome','attempt.released'))
             ORDER BY seq"
        ).map_err(board_io)?;
        let mut rows = stmt
            .query(params![card, dispatch, first_dispatch])
            .map_err(board_io)?;
        for kind in [
            "attempt.reserved",
            "card.dispatched",
            "attempt.run_outcome",
            "attempt.released",
            "card.blocked",
            "card.unblocked",
        ] {
            let Some(row) = rows.next().map_err(board_io)? else {
                return Ok(None);
            };
            let actual: String = row.get(0).map_err(board_io)?;
            let detail: String = row.get(1).map_err(board_io)?;
            if actual != kind {
                return Ok(None);
            }
            let valid = match kind {
                "attempt.reserved" | "attempt.released" => detail == current,
                "attempt.run_outcome" => serde_json::from_str::<serde_json::Value>(&detail)
                    .is_ok_and(|v| v["attempt_id"] == current && v["error"].is_string()),
                "card.blocked" => serde_json::from_str::<serde_json::Value>(&detail)
                    .is_ok_and(|v| v["source_phase"] == "running" && v["kind"] == "transient"),
                "card.unblocked" => detail == "ready",
                _ => true,
            };
            if !valid {
                return Ok(None);
            }
        }
        if rows.next().map_err(board_io)?.is_some() {
            return Ok(None);
        }
        current = previous;
        first_dispatch = Some(dispatch);
    }
    Ok(first_dispatch.map(|first_dispatch| Retry {
        source: current,
        first_dispatch,
    }))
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
        || successor == expected.predecessor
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
        params![expected.predecessor, successor],
    )
    .map_err(board_io)?;
    Board::event(
        db,
        &admission.card_id,
        "auto_review.rework_dispatched",
        &serde_json::json!({"predecessor": admission.attempt_id, "attempt_id": successor, "reserved_from":expected.predecessor})
            .to_string(),
    )?;
    Ok(true)
}
