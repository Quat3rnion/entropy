//! One exact replacement reservation per verified review intent.

use super::automation::{self, Admission};
use super::{board_io, Board, BoardError};
use crate::board::{BlockKind, CardStatus};
use crate::sessions::{Session, SessionStatus};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

/// The end of the block reason on a rework that could not start.
const STOPPED: &str = "Unblock this card to make the rework eligible again.";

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
         );
         CREATE TABLE IF NOT EXISTS auto_review_rework_stop_blocks (
            block_seq INTEGER PRIMARY KEY, predecessor TEXT NOT NULL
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
    ) -> Result<bool, BoardError> {
        let mut blocked = false;
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if snapshot_in(&tx, admission)?.as_ref() == Some(expected) {
            tx.execute(
                "INSERT OR IGNORE INTO auto_review_rework_stopped VALUES (?1)",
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
            // A Ready card without an admission is never dispatched. Block it
            // so that the operator sees it and can make it eligible again.
            if Board::card_in(&tx, &admission.card_id)?.status == CardStatus::Ready
                && Board::active_block_source(&tx, &admission.card_id)?.is_none()
            {
                Board::block_with_recurrence(
                    &tx,
                    &admission.card_id,
                    BlockKind::Capability,
                    &format!("{reason} {STOPPED}"),
                    false,
                )?;
                // The event identifies this block; its text does not.
                tx.execute(
                    "INSERT INTO auto_review_rework_stop_blocks (block_seq, predecessor)
                     SELECT MAX(seq), ?2 FROM events WHERE card_id=?1 AND kind='card.blocked'",
                    [&admission.card_id, &expected.predecessor],
                )
                .map_err(board_io)?;
                blocked = true;
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(blocked)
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
            "SELECT kind,detail,seq FROM events WHERE card_id=?1 AND seq>?2 AND (?3 IS NULL OR seq<?3)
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
        // A rework that was stopped and unblocked again reserved nothing.
        while let Some(row) = rows.next().map_err(board_io)? {
            let kind: String = row.get(0).map_err(board_io)?;
            let seq: i64 = row.get(2).map_err(board_io)?;
            let stop = kind == "card.blocked"
                && db
                    .prepare("SELECT 1 FROM auto_review_rework_stop_blocks WHERE block_seq=?1")
                    .and_then(|mut stmt| stmt.exists([seq]))
                    .map_err(board_io)?;
            if !stop {
                return Ok(None);
            }
            let Some(row) = rows.next().map_err(board_io)? else {
                return Ok(None);
            };
            if row.get::<_, String>(0).map_err(board_io)? != "card.unblocked" {
                return Ok(None);
            }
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
    // A stop holds until the operator unblocks the block that the latest stop
    // recorded. A stop without a recorded block holds.
    db.prepare(
        "SELECT 1 FROM auto_review_rework_consumed WHERE predecessor=?1
         UNION ALL SELECT 1 FROM auto_review_rework_stopped s WHERE s.predecessor=?1
           AND NOT EXISTS(SELECT 1 FROM auto_review_rework_stop_blocks b
               JOIN events e ON e.seq=b.block_seq
               JOIN events u ON u.card_id=e.card_id AND u.kind='card.unblocked'
                    AND u.seq>b.block_seq
               WHERE b.predecessor=s.predecessor AND b.block_seq>(SELECT MAX(n.seq) FROM events n
                   WHERE n.card_id=e.card_id AND n.kind='auto_review.rework_needs_operator'))",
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
