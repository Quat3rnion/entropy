//! Attempt-scoped review snapshots, comments and decisions.

use super::{best_of, board_io, publication, BlockKind, Board, BoardError, Card, CardStatus};
use crate::journal::Check;
use crate::policy::Policy;
use crate::verifier::CandidatePatch;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use uuid::Uuid;

pub(crate) mod automation;
pub(crate) mod rework;

const BODY_LIMIT: usize = 2048;
const FEEDBACK_LIMIT: usize = 8192;
const FORGE_TEXT_BLOCK: &str = "Forge feedback was taken back before a run read it, and the card has no other reason to run. See the card activity. Unblock the card to run it without the feedback.";

/// Which attempts gave kept forge text to a model. This release tracks each
/// attempt that it reserves. An attempt that is not tracked was reserved by an
/// older release, also after a rollback, which took the text at that time.
fn initialize_forge_reads(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS forge_text_reads (attempt TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS forge_tracked_attempts (attempt TEXT PRIMARY KEY);
         CREATE INDEX IF NOT EXISTS events_forge_reserved ON events(kind, detail)
             WHERE kind='attempt.reserved';
         INSERT OR IGNORE INTO forge_text_reads
         SELECT detail FROM events WHERE kind='attempt.reserved'
         AND detail NOT IN (SELECT attempt FROM forge_tracked_attempts);
         COMMIT;
         -- Only for this connection: an older release must not track.
         CREATE TEMP TRIGGER IF NOT EXISTS forge_track_attempt AFTER INSERT ON main.events
         WHEN NEW.kind='attempt.reserved' BEGIN
             INSERT OR IGNORE INTO forge_tracked_attempts VALUES (NEW.detail);
         END;",
    )
    .map_err(board_io)
}

fn forge_reads(db: &Connection, card: &str) -> Result<HashSet<String>, BoardError> {
    db.prepare(
        "SELECT attempt FROM forge_text_reads WHERE attempt IN
         (SELECT detail FROM events WHERE card_id=?1 AND kind='attempt.reserved')",
    )
    .map_err(board_io)?
    .query_map([card], |row| row.get(0))
    .map_err(board_io)?
    .collect::<rusqlite::Result<_>>()
    .map_err(board_io)
}

pub(super) fn initialize(db: &Connection) -> Result<(), BoardError> {
    initialize_forge_reads(db)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS review_candidates (
            attempt_id TEXT PRIMARY KEY, patch TEXT NOT NULL, revision TEXT NOT NULL,
            checks TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS review_comments (
            id TEXT PRIMARY KEY, card_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
            author_id TEXT NOT NULL, comment TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS review_comments_card ON review_comments(card_id);
        CREATE TABLE IF NOT EXISTS review_manual_queue (card_id TEXT PRIMARY KEY);",
    )
    .map_err(board_io)?;
    automation::initialize(db)?;
    rework::initialize(db)
}

pub(crate) struct Candidate<'a> {
    pub patch: &'a CandidatePatch,
    pub revision: &'a str,
    pub checks: &'a Value,
}

pub(super) fn record_candidate(
    db: &Connection,
    card: &str,
    attempt: &str,
    candidate: Candidate<'_>,
) -> Result<(), BoardError> {
    db.execute(
        "INSERT INTO review_candidates VALUES (?1, ?2, ?3, ?4)",
        params![
            attempt,
            encode(candidate.patch)?,
            candidate.revision,
            encode(candidate.checks)?
        ],
    )
    .map_err(board_io)?;
    db.execute("DELETE FROM review_manual_queue WHERE card_id = ?1", [card])
        .map_err(board_io)?;
    Ok(())
}

pub(super) fn publication_mode(db: &Connection, project: &str) -> Result<Policy, BoardError> {
    crate::publish::project_policy(db, project)
        .map(|policy| policy.effective_mode(None))
        .map_err(|err| BoardError::Io(err.to_string()))
}

pub(super) fn held_for_manual_rework(db: &Connection, card: &str) -> Result<bool, BoardError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_manual_queue WHERE card_id = ?1)",
        [card],
        |row| row.get(0),
    )
    .map_err(board_io)
}

fn encode(value: &impl Serialize) -> Result<String, BoardError> {
    serde_json::to_string(value).map_err(|err| BoardError::Corrupt(err.to_string()))
}

pub(super) fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, BoardError> {
    serde_json::from_str(value).map_err(|err| BoardError::Corrupt(err.to_string()))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Side {
    #[default]
    New,
    Old,
}

#[derive(Debug, Deserialize)]
pub(crate) struct NewComment {
    pub attempt_id: String,
    #[serde(default)]
    pub path: String,
    pub line: Option<u32>,
    #[serde(default)]
    pub side: Side,
    pub body: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CommentUpdate {
    pub body: Option<String>,
    pub resolved: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Comment {
    id: String,
    attempt_id: String,
    path: String,
    line: Option<u32>,
    side: Side,
    body: String,
    author: String,
    created_at: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
    #[serde(default)]
    outdated: bool,
}

pub(crate) struct Reviewer<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

fn check_text(text: &str, required: bool) -> Result<&str, BoardError> {
    let text = text.trim();
    if text.len() > BODY_LIMIT || (required && text.is_empty()) {
        return Err(BoardError::Io(format!(
            "review text must {}be at most {BODY_LIMIT} bytes",
            if required {
                "not be empty and must "
            } else {
                ""
            },
        )));
    }
    Ok(text)
}

fn comments(db: &Connection, card: &str) -> Result<Vec<Comment>, BoardError> {
    let mut statement = db
        .prepare("SELECT comment FROM review_comments WHERE card_id = ?1 ORDER BY rowid")
        .map_err(board_io)?;
    let rows = statement
        .query_map([card], |row| row.get::<_, String>(0))
        .map_err(board_io)?;
    rows.map(|row| decode(&row.map_err(board_io)?)).collect()
}

fn find_comment(db: &Connection, card: &str, id: &str) -> Result<(String, Comment), BoardError> {
    let (owner, row): (String, String) = db
        .query_row(
            "SELECT author_id, comment FROM review_comments WHERE card_id = ?1 AND id = ?2",
            [card, id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(board_io)?
        .ok_or_else(|| BoardError::NotFound(id.into()))?;
    Ok((owner, decode(&row)?))
}

fn save_comment(db: &Connection, comment: &Comment) -> Result<(), BoardError> {
    db.execute(
        "UPDATE review_comments SET comment = ?1 WHERE id = ?2",
        params![encode(comment)?, comment.id],
    )
    .map_err(board_io)?;
    Ok(())
}

#[derive(Serialize)]
struct AttemptSummary {
    id: String,
    number: usize,
}

struct Snapshot {
    attempt: String,
    patch: CandidatePatch,
    revision: String,
    checks: Value,
}

pub(super) fn current_attempt(db: &Connection, card: &str) -> Result<Option<String>, BoardError> {
    db.query_row(
        "SELECT a.id FROM attempts a LEFT JOIN best_of_attempts b ON b.id=a.id
         WHERE a.card_id=?1 AND (b.id IS NULL OR b.status='selected')
         ORDER BY a.rowid DESC LIMIT 1",
        [card],
        |r| r.get(0),
    )
    .optional()
    .map_err(board_io)
}

fn current_snapshot(db: &Connection, card: &str) -> Result<Option<Snapshot>, BoardError> {
    snapshot_for_attempt(db, current_attempt(db, card)?.as_deref())
}

/// Only the current review attempt can supply a commit for the winner preview.
pub(crate) fn experiment_candidate(
    db: &Connection,
    card: &str,
) -> Result<Option<(String, Value)>, BoardError> {
    if Board::card_in(db, card)?.status != CardStatus::Review {
        return Ok(None);
    }
    Ok(current_snapshot(db, card)?.map(|snapshot| (snapshot.revision, snapshot.checks)))
}

/// The changes of a folder without a Git base are already in the folder.
/// There is no commit to publish.
fn in_folder(snapshot: &Snapshot) -> bool {
    snapshot.checks["workspace"] == "folder"
}

fn snapshot_for_attempt(
    db: &Connection,
    attempt: Option<&str>,
) -> Result<Option<Snapshot>, BoardError> {
    let row: Option<(String, String, String, String)> = db
        .query_row(
            "SELECT attempt_id, patch, revision, checks FROM review_candidates WHERE attempt_id = ?1",
            [attempt],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(board_io)?;
    row.map(|(attempt, patch, revision, checks)| {
        Ok(Snapshot {
            attempt,
            patch: decode(&patch)?,
            revision,
            checks: decode(&checks)?,
        })
    })
    .transpose()
}

pub(super) fn verified_current_revision(
    db: &Connection,
    card: &str,
) -> Result<Option<(String, String)>, BoardError> {
    Ok(current_snapshot(db, card)?
        .filter(|snapshot| {
            snapshot.checks["regression"] == "passed" && !snapshot.revision.is_empty()
        })
        .map(|snapshot| (snapshot.attempt, snapshot.revision)))
}

pub(super) fn require_legacy_review(db: &Connection, card: &str) -> Result<(), BoardError> {
    if current_snapshot(db, card)?.is_some() {
        return Err(BoardError::ReviewConflict(
            "Use the approval endpoint to complete a verified review.".into(),
        ));
    }
    Ok(())
}

fn require_review(
    db: &Connection,
    card: &Card,
    expected: Option<&str>,
) -> Result<Snapshot, BoardError> {
    if card.status != CardStatus::Review {
        return Err(BoardError::ReviewConflict(
            "The card is not in review.".into(),
        ));
    }
    require_not_pending(db, &card.id)?;
    let snapshot = current_snapshot(db, &card.id)?
        .ok_or_else(|| BoardError::ReviewConflict("No verified attempt is available.".into()))?;
    if expected.is_some_and(|id| id != snapshot.attempt) {
        return Err(BoardError::ReviewConflict(
            "A different attempt is in review. Reload and try again.".into(),
        ));
    }
    Ok(snapshot)
}

fn pending_publish(db: &Connection, card: &str) -> Result<Option<Value>, BoardError> {
    publication::current_request(db, card)
}

pub(super) fn require_not_pending(db: &Connection, card: &str) -> Result<(), BoardError> {
    if pending_publish(db, card)?.is_some() {
        return Err(BoardError::ReviewConflict(
            "The approved attempt is waiting for publication.".into(),
        ));
    }
    Ok(())
}

fn diff_for(db: &Connection, attempt: &str) -> Result<String, BoardError> {
    let patch: String = db
        .query_row(
            "SELECT patch FROM review_candidates WHERE attempt_id = ?1",
            [attempt],
            |row| row.get(0),
        )
        .map_err(board_io)?;
    Ok(decode::<CandidatePatch>(&patch)?.text)
}

impl Board {
    /// Give the attempt back when its review request did not leave the
    /// controller. Only the claim of this reviewer session with no result goes.
    pub(crate) fn release_unsent_review(
        &self,
        card: &str,
        attempt: &str,
        session: &str,
    ) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let released = tx
            .execute(
                "DELETE FROM auto_review_claims
                 WHERE attempt_id=?1 AND session_id=?2 AND result IS NULL",
                [attempt, session],
            )
            .map_err(board_io)?
            == 1;
        if released {
            let detail = json!({"attempt_id": attempt, "reviewer_session": session});
            Self::event(&tx, card, "auto_review.unsent", &detail.to_string())?;
        }
        tx.commit().map_err(board_io)?;
        Ok(released)
    }

    /// The check results for the contract view: what completion reads for the
    /// candidate of the current attempt. A result of another candidate does not
    /// count.
    pub(crate) fn contract_checks(
        &self,
        card: &str,
        mut recorded: Vec<Check>,
    ) -> Result<Vec<Check>, BoardError> {
        let db = self.lock()?;
        let Some(attempt) = current_attempt(&db, card)? else {
            return Ok(recorded);
        };
        let snapshot = snapshot_for_attempt(&db, Some(&attempt))?
            .filter(|snapshot| !snapshot.revision.is_empty());
        let Some(snapshot) = snapshot else {
            return Ok(Vec::new());
        };
        recorded.retain(|check| check.revision == snapshot.revision);
        let finished: Option<String> = db
            .query_row(
                "SELECT json_extract(payload, '$.finished_at') FROM attempts WHERE id=?1",
                [&attempt],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        let time = |at: Option<String>| -> DateTime<Utc> {
            at.and_then(|at| at.parse().ok()).unwrap_or_default()
        };
        let row = |name: &str, passed: bool, recorded_at: DateTime<Utc>| Check {
            card_id: card.into(),
            name: name.into(),
            passed,
            revision: snapshot.revision.clone(),
            recorded_at,
        };
        // Completion reads only these two names from a verification.
        for name in ["regression", "base"] {
            if let Some(state @ ("passed" | "failed")) = snapshot.checks[name].as_str() {
                recorded.push(row(name, state == "passed", time(finished.clone())));
            }
        }
        // A publication adds the forge checks that passed.
        let handoff: Option<(String, String)> = db
            .query_row(
                "SELECT metadata_json, created_at FROM card_handoffs WHERE card_id=?1",
                [card],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(board_io)?;
        if let Some((metadata, at)) = handoff {
            let metadata: Value = decode(&metadata)?;
            let publication = &metadata["publication"];
            if publication["attempt_id"] == attempt.as_str()
                && publication["candidate_revision"] == snapshot.revision.as_str()
            {
                for name in metadata["checks_passed"].as_array().into_iter().flatten() {
                    let Some(name) = name.as_str() else { continue };
                    if !recorded.iter().any(|check| check.name == name) {
                        recorded.push(row(name, true, time(Some(at.clone()))));
                    }
                }
            }
        }
        Ok(recorded)
    }

    pub(crate) fn has_forge_rework(&self, event: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM forge_rework_events WHERE id=?1)",
                [event],
                |r| r.get(0),
            )
            .map_err(board_io)
    }

    /// External review and CI evidence use the M78 next-goal path, in the
    /// same transaction as the M79-style return to Ready (or dependency hold).
    pub(crate) fn forge_rework(
        &self,
        id: &str,
        event: &crate::forge_feed::Activity,
        quoted: &str,
    ) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if !matches!(
            card.status,
            CardStatus::Draft
                | CardStatus::Todo
                | CardStatus::Ready
                | CardStatus::Review
                | CardStatus::Done
        ) || best_of::active(&tx, id)?
            || super::auto_triage::is_tracker(&tx, id)?
            || !publication::prepare_forge_rework(&tx, &card, event)?
        {
            return Ok(false);
        }
        if tx
            .execute(
                "INSERT OR IGNORE INTO forge_rework_events VALUES (?1)",
                [&event.id],
            )
            .map_err(board_io)?
            == 0
        {
            return Ok(true);
        }
        let status = if Self::has_open_parent(&tx, id)? {
            CardStatus::Todo
        } else {
            CardStatus::Ready
        };
        tx.execute("DELETE FROM review_manual_queue WHERE card_id=?1", [id])
            .map_err(board_io)?;
        Self::event(&tx, id, "forge.feed_rework", quoted)?;
        Self::event(&tx, id, "forge.rework_from", card.status.as_str())?;
        if card.status == CardStatus::Done {
            Self::retire_handoff(&tx, id, Some(card.status))?;
        }
        Self::move_card(
            &tx,
            &mut card,
            status,
            "review.forge_requeued",
            "Forge feedback recorded",
        )?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    /// Block a card that only forge text made ready, after all of that text
    /// was refused. `refused` is the text that the caller saw: a card that
    /// changed since then stays as it is.
    pub(crate) fn block_forge_text(
        &self,
        id: &str,
        refused: &[String],
    ) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let card = Self::card_in(&tx, id)?;
        if !matches!(card.status, CardStatus::Ready | CardStatus::Todo)
            || Self::active_block_source(&tx, id)?.is_some()
            || best_of::active(&tx, id)?
            || publication::require_idle(&tx, id).is_err()
        {
            return Ok(false);
        }
        let events = tx
            .prepare("SELECT seq,at,card_id,kind,detail FROM events WHERE card_id=?1 ORDER BY seq")
            .map_err(board_io)?
            .query_map([id], |row| {
                Ok(super::Event {
                    seq: row.get(0)?,
                    at: row
                        .get::<_, String>(1)?
                        .parse()
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(board_io)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(board_io)?;
        let kept = crate::forge_wait::kept_forge_text(&events, &forge_reads(&tx, id)?, None);
        if !kept.reason || !kept.reviews.iter().all(|text| refused.contains(text)) {
            return Ok(false);
        }
        Self::block_with_recurrence(&tx, id, BlockKind::NeedsInput, FORGE_TEXT_BLOCK, false)?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    /// The attempts of a card that gave kept forge text to a model.
    pub(crate) fn forge_text_reads(&self, card: &str) -> Result<HashSet<String>, BoardError> {
        forge_reads(&*self.lock()?, card)
    }

    /// Record, before the request is sent, that this attempt gives the kept
    /// forge text to a model. An attempt without this record did not.
    pub(crate) fn record_forge_text_read(&self, attempt: &str) -> Result<(), BoardError> {
        self.lock()?
            .execute(
                "INSERT OR IGNORE INTO forge_text_reads VALUES (?1)",
                [attempt],
            )
            .map_err(board_io)?;
        Ok(())
    }

    /// No send of this attempt reached a model.
    pub(crate) fn withdraw_forge_text_read(&self, attempt: &str) -> Result<(), BoardError> {
        self.lock()?
            .execute("DELETE FROM forge_text_reads WHERE attempt=?1", [attempt])
            .map_err(board_io)?;
        Ok(())
    }

    /// Whether this attempt sent a request with forge text of its card.
    pub(crate) fn sent_forge_text(&self, attempt: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                // A tracked attempt has a record only when its goal held
                // forge text. Others count as read without one.
                "SELECT EXISTS(SELECT 1 FROM forge_text_reads r
                 JOIN forge_tracked_attempts t ON t.attempt=r.attempt
                 WHERE r.attempt=?1)",
                [attempt],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    /// End a reserved run that has made no model request. A run that waits
    /// ends without a block; refused text blocks the card.
    pub(crate) fn release_before_forge_text(
        &self,
        attempt: &str,
        refused: bool,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_block(
            attempt,
            refused.then_some((BlockKind::NeedsInput, FORGE_TEXT_BLOCK)),
        )
    }

    pub(crate) fn review_state(&self, id: &str) -> Result<Value, BoardError> {
        let db = self.lock()?;
        let card = Self::card_in(&db, id)?;
        let mut rows = comments(&db, id)?;
        let latest = current_snapshot(&db, id)?;
        if let Some(latest) = &latest {
            let diff = DiffIndex::new(&latest.patch.text);
            let mut old = HashMap::new();
            for row in &mut rows {
                if row.attempt_id != latest.attempt && row.line.is_some() {
                    if !old.contains_key(&row.attempt_id) {
                        let text = diff_for(&db, &row.attempt_id)?;
                        old.insert(row.attempt_id.clone(), text);
                    }
                }
            }
            let old: HashMap<_, _> = old
                .iter()
                .map(|(id, text)| (id, DiffIndex::new(text)))
                .collect();
            for row in &mut rows {
                if let Some(prior) = old.get(&row.attempt_id) {
                    row.outdated = prior.line(row) != diff.line(row);
                }
            }
        }
        let mut attempts = db
            .prepare("SELECT id FROM attempts WHERE card_id = ?1 ORDER BY rowid")
            .map_err(board_io)?;
        let attempts = attempts
            .query_map([id], |row| row.get::<_, String>(0))
            .map_err(board_io)?
            .enumerate()
            .map(|(index, id)| {
                Ok(AttemptSummary {
                    id: id?,
                    number: index + 1,
                })
            })
            .collect::<Result<Vec<_>, rusqlite::Error>>()
            .map_err(board_io)?;
        let mut events = db
            .prepare(
                "SELECT kind, at, detail FROM events WHERE card_id = ?1
             AND kind IN ('review.changes_requested', 'review.approved', 'review.publish_requested')
             ORDER BY seq",
            )
            .map_err(board_io)?;
        let history = events
            .query_map([id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(board_io)?
            .map(|row| {
                let (kind, at, detail) = row.map_err(board_io)?;
                let detail: Value = decode(&detail)?;
                Ok(json!({
                    "kind": kind, "at": at, "attempt_id": detail["attempt_id"],
                    "reviewer": detail["reviewer"], "summary": detail["rationale"],
                    "note": detail["note"], "policy": detail["policy"],
                }))
            })
            .collect::<Result<Vec<_>, BoardError>>()?;
        Ok(json!({
            "attempt_id": latest.as_ref().map(|row| &row.attempt),
            "patch": latest.as_ref().map(|row| &row.patch.text),
            "truncated": latest.as_ref().is_some_and(|row| row.patch.truncated),
            "checks": latest.as_ref().map(|row| &row.checks),
            "comments": rows, "attempts": attempts, "history": history,
            "publish_policy": if latest.as_ref().is_some_and(in_folder) {
                Policy::PatchOnly
            } else {
                publication_mode(&db, &card.project_id)?
            }.key(),
            "publish_requested": if card.status == CardStatus::Review { pending_publish(&db, id)? } else { None },
            "manual_rework": held_for_manual_rework(&db, id)?,
        }))
    }

    pub(crate) fn add_review_comment(
        &self,
        id: &str,
        input: NewComment,
        actor: Reviewer<'_>,
    ) -> Result<Comment, BoardError> {
        let body = check_text(&input.body, true)?;
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let card = Self::card_in(&tx, id)?;
        let snapshot = require_review(&tx, &card, Some(&input.attempt_id))?;
        let comment = Comment {
            id: Uuid::new_v4().to_string(),
            attempt_id: input.attempt_id,
            path: input.path,
            line: input.line,
            side: input.side,
            body: body.into(),
            author: actor.name.into(),
            created_at: Utc::now(),
            resolved_at: None,
            outdated: false,
        };
        if comment.line.is_some() {
            if DiffIndex::new(&snapshot.patch.text)
                .line(&comment)
                .is_none()
            {
                return Err(BoardError::Io(
                    "That line is not in the candidate diff.".into(),
                ));
            }
        } else if !comment.path.is_empty() || comment.side != Side::New {
            return Err(BoardError::Io(
                "A general comment has no path or side.".into(),
            ));
        }
        tx.execute(
            "INSERT INTO review_comments VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                comment.id,
                id,
                comment.attempt_id,
                actor.id,
                encode(&comment)?
            ],
        )
        .map_err(board_io)?;
        tx.commit().map_err(board_io)?;
        Ok(comment)
    }

    pub(crate) fn update_review_comment(
        &self,
        card: &str,
        id: &str,
        update: CommentUpdate,
        actor: Reviewer<'_>,
    ) -> Result<Comment, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let (owner, mut row) = find_comment(&tx, card, id)?;
        if let Some(body) = update.body {
            if owner != actor.id {
                return Err(BoardError::ReviewForbidden(
                    "Only the author can edit this comment.".into(),
                ));
            }
            row.body = check_text(&body, true)?.into();
        } else if update.resolved.is_none() {
            return Err(BoardError::Io("Supply a body or a resolved state.".into()));
        }
        if let Some(resolved) = update.resolved {
            row.resolved_at = resolved.then(|| row.resolved_at.unwrap_or_else(Utc::now));
        }
        save_comment(&tx, &row)?;
        if let Some(snapshot) = current_snapshot(&tx, card)? {
            if row.line.is_some() && row.attempt_id != snapshot.attempt {
                let old = diff_for(&tx, &row.attempt_id)?;
                row.outdated = DiffIndex::new(&old).line(&row)
                    != DiffIndex::new(&snapshot.patch.text).line(&row);
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(row)
    }

    pub(crate) fn delete_review_comment(
        &self,
        card: &str,
        id: &str,
        actor: Reviewer<'_>,
    ) -> Result<(), BoardError> {
        let db = self.lock()?;
        let (owner, _) = find_comment(&db, card, id)?;
        if owner != actor.id {
            return Err(BoardError::ReviewForbidden(
                "Only the author can delete this comment.".into(),
            ));
        }
        db.execute(
            "DELETE FROM review_comments WHERE id = ?1 AND card_id = ?2",
            [id, card],
        )
        .map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn request_review_changes(
        &self,
        id: &str,
        summary: &str,
        expected_attempt: Option<&str>,
        actor: Reviewer<'_>,
        auto_run: bool,
    ) -> Result<Card, BoardError> {
        let summary = check_text(summary, true)?;
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let snapshot = require_review(&tx, &card, expected_attempt)?;
        let feedback = review_feedback(&tx, id, summary)?;
        let to = if !auto_run || Self::has_open_parent(&tx, id)? {
            CardStatus::Todo
        } else {
            CardStatus::Ready
        };
        if !auto_run {
            tx.execute(
                "INSERT OR IGNORE INTO review_manual_queue VALUES (?1)",
                [id],
            )
            .map_err(board_io)?;
        }
        let detail = json!({
            "reviewer": actor.name, "rationale": summary, "to": to,
            "attempt_id": snapshot.attempt, "feedback": feedback,
        });
        Self::move_card(
            &tx,
            &mut card,
            to,
            "review.changes_requested",
            &detail.to_string(),
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub(crate) fn approve_review(
        &self,
        id: &str,
        note: &str,
        expected_attempt: Option<&str>,
        expected_policy: Option<Policy>,
        actor: Reviewer<'_>,
    ) -> Result<Card, BoardError> {
        let note = check_text(note, false)?;
        let project = self.project(&self.card(id)?.project_id)?;
        let destination = crate::forge::Destination::from_project(&project);
        self.approve_destination(
            id,
            note,
            expected_attempt,
            expected_policy,
            actor,
            destination,
            None,
        )
    }

    pub(crate) fn approve_destination(
        &self,
        id: &str,
        note: &str,
        expected_attempt: Option<&str>,
        expected_policy: Option<Policy>,
        actor: Reviewer<'_>,
        destination: Option<crate::forge::Destination>,
        secondary: Option<crate::forge_upstreams::publication::Approved>,
    ) -> Result<Card, BoardError> {
        let note = check_text(note, false)?;
        // Git for an experiment card runs before the lock.
        let git = crate::experiments::review_git(self, id).map_err(BoardError::ReviewConflict)?;
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let snapshot = require_review(&tx, &card, expected_attempt)?;
        let policy = if in_folder(&snapshot) {
            Policy::PatchOnly
        } else {
            publication_mode(&tx, &card.project_id)?
        };
        if secondary.as_ref().is_some_and(|target| {
            expected_attempt != Some(snapshot.attempt.as_str())
                || expected_policy != Some(policy)
                || policy == Policy::PatchOnly
                || crate::delegation::is_delegated(&card)
                || target.selection.candidate_revision != snapshot.revision
                || snapshot.checks["regression"] != "passed"
                || !crate::publish_worker::valid_sha(&snapshot.revision)
        }) {
            return Err(BoardError::ReviewConflict("Secondary approval requires this verified commit, attempt and a network publication policy.".into()));
        }
        // A publication without a check fails: do not queue it.
        if policy != Policy::PatchOnly
            && !crate::delegation::is_delegated(&card)
            && snapshot.checks["unchecked"] == true
        {
            return Err(BoardError::ReviewConflict(
                "Set a check command in the project settings and run the card again before you approve for publication, or set the publication mode to Local patch only.".into(),
            ));
        }
        if expected_policy.is_some_and(|value| value != policy) {
            return Err(BoardError::ReviewConflict(
                "The publication policy changed. Review it before approving.".into(),
            ));
        }
        let mut detail = json!({
            "attempt_id": snapshot.attempt, "candidate_revision": snapshot.revision,
            "reviewer": actor.name, "reviewer_id": actor.id, "note": note,
            "policy": policy.key(),
        });
        if let Some(target) = &secondary {
            detail["secondary_publication"] = json!(target.selection);
        }
        let now = Utc::now();
        for mut comment in comments(&tx, id)? {
            if comment.resolved_at.is_none() {
                comment.resolved_at = Some(now);
                save_comment(&tx, &comment)?;
            }
        }
        Self::event(&tx, id, "review.approved", &detail.to_string())?;
        route_approved(
            &tx,
            &mut card,
            policy,
            &detail,
            note,
            &snapshot,
            destination,
            secondary,
            git.as_ref(),
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }
}

/// The only handoff from review to the publication step. No remote work
/// starts here; a publisher can consume the durable, attempt-fenced intent.
fn route_approved(
    db: &Connection,
    card: &mut Card,
    policy: Policy,
    detail: &Value,
    note: &str,
    snapshot: &Snapshot,
    destination: Option<crate::forge::Destination>,
    secondary: Option<crate::forge_upstreams::publication::Approved>,
    git: Option<&crate::experiments::GitFacts>,
) -> Result<(), BoardError> {
    let binding = crate::experiments::publication_binding(
        db,
        &card.project_id,
        &card.id,
        &snapshot.revision,
        &snapshot.checks,
        git,
        true,
    )
    .map_err(BoardError::ReviewConflict)?;
    if binding.is_some() && secondary.is_some() {
        return Err(BoardError::ReviewConflict(
            "The experiment did not approve a secondary destination.".into(),
        ));
    }
    if policy == Policy::PatchOnly || crate::delegation::is_delegated(card) {
        let passed: Vec<_> = ["regression", "base"]
            .into_iter()
            .filter(|name| snapshot.checks[*name] == "passed")
            .collect();
        let metadata = json!({"checks_passed": passed, "review": detail});
        Board::complete_in(db, card, note, &metadata.to_string())
    } else {
        crate::card_run_lifecycle::handoff_publication(
            db,
            card,
            &snapshot.attempt,
            &snapshot.revision,
            &snapshot.checks,
            policy,
            destination,
            |pending| {
                pending.secondary = secondary;
                if let Some(pin) = binding.as_ref() {
                    pending.checks["experiment_preview"] = json!(pin);
                }
                publication::enqueue(db, card, pending)
            },
        )?;
        Board::event(
            db,
            &card.id,
            "review.publish_requested",
            &detail.to_string(),
        )
    }
}

fn review_feedback(db: &Connection, id: &str, summary: &str) -> Result<String, BoardError> {
    let redact = crate::traces::TraceStore::redact;
    let mut feedback = format!("Review requested changes:\n{}", redact(summary));
    let rows = comments(db, id)?;
    let mut patches = HashMap::new();
    for row in rows
        .iter()
        .filter(|row| row.resolved_at.is_none() && row.line.is_some())
    {
        if !patches.contains_key(&row.attempt_id) {
            patches.insert(&row.attempt_id, diff_for(db, &row.attempt_id)?);
        }
    }
    let patches: HashMap<_, _> = patches
        .iter()
        .map(|(id, text)| (*id, DiffIndex::new(text)))
        .collect();
    for row in rows.iter().filter(|row| row.resolved_at.is_none()) {
        let mut item = String::new();
        if let Some(line) = row.line {
            let path = row.path.escape_debug();
            let side = if row.side == Side::Old {
                " (old side)"
            } else {
                ""
            };
            let _ = write!(
                item,
                "\n\n{path}:{line}{side} — {}: {}",
                row.author, row.body
            );
            if let Some(excerpt) = patches
                .get(&row.attempt_id)
                .and_then(|patch| patch.excerpt(row))
            {
                let _ = write!(item, "\nDiff excerpt (data):\n{excerpt}");
            }
        } else {
            let _ = write!(item, "\n\nGeneral — {}: {}", row.author, row.body);
        }
        feedback.push_str(&redact(&item));
        if feedback.len() > FEEDBACK_LIMIT {
            const NOTICE: &str = "\n[review feedback truncated]";
            let end = crate::instructions::floor_boundary(&feedback, FEEDBACK_LIMIT - NOTICE.len());
            feedback.truncate(end);
            feedback.push_str(NOTICE);
            break;
        }
    }
    Ok(feedback)
}

#[derive(Default)]
struct DiffIndex<'a> {
    paths: HashMap<String, HashMap<(u32, Side), (usize, usize)>>,
    hunks: Vec<Vec<&'a str>>,
}

impl<'a> DiffIndex<'a> {
    fn new(text: &'a str) -> Self {
        let mut result = Self::default();
        let mut old_path = None;
        let mut path: Option<String> = None;
        let mut old = 0;
        let mut new = 0;
        let mut remaining = (0, 0);
        for row in text.split_terminator('\n') {
            if remaining != (0, 0) {
                let (side, line) = match row.as_bytes().first() {
                    Some(b'-') if remaining.0 > 0 => {
                        let line = old;
                        old += 1;
                        remaining.0 -= 1;
                        (Side::Old, line)
                    }
                    Some(b'+') if remaining.1 > 0 => {
                        let line = new;
                        new += 1;
                        remaining.1 -= 1;
                        (Side::New, line)
                    }
                    Some(b' ') if remaining.0 > 0 && remaining.1 > 0 => {
                        let line = new;
                        old += 1;
                        new += 1;
                        remaining.0 -= 1;
                        remaining.1 -= 1;
                        (Side::New, line)
                    }
                    _ => continue,
                };
                if let Some(path) = &path {
                    let hunk = result.hunks.len() - 1;
                    let index = result.hunks[hunk].len();
                    result
                        .paths
                        .entry(path.clone())
                        .or_default()
                        .insert((line, side), (hunk, index));
                }
                if let Some(hunk) = result.hunks.last_mut() {
                    hunk.push(row);
                }
            } else if row.starts_with("diff --git ") {
                path = None;
                old_path = None;
            } else if let Some(value) = row.strip_prefix("--- ") {
                old_path = diff_path(value);
            } else if let Some(value) = row.strip_prefix("+++ ") {
                path = diff_path(value).or_else(|| old_path.take());
            } else if let Some(ranges) = row.strip_prefix("@@ -") {
                let mut ranges = ranges.split_whitespace();
                if let (Some((start, count)), Some((next, added))) = (
                    ranges.next().and_then(range),
                    ranges
                        .next()
                        .and_then(|value| value.strip_prefix('+'))
                        .and_then(range),
                ) {
                    old = start;
                    new = next;
                    remaining = (count, added);
                    result.hunks.push(Vec::new());
                }
            }
        }
        result
    }

    fn anchor(&self, row: &Comment) -> Option<(usize, usize)> {
        self.paths
            .get(&row.path)?
            .get(&(row.line?, row.side))
            .copied()
    }

    fn line(&self, row: &Comment) -> Option<&str> {
        let (hunk, index) = self.anchor(row)?;
        self.hunks[hunk][index].get(1..)
    }

    fn excerpt(&self, row: &Comment) -> Option<String> {
        let (hunk, index) = self.anchor(row)?;
        let lines = &self.hunks[hunk];
        let start = index.saturating_sub(2).min(lines.len().saturating_sub(5));
        Some(lines[start..lines.len().min(start + 5)].join("\n"))
    }
}

fn range(value: &str) -> Option<(u32, u32)> {
    match value.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((value.parse().ok()?, 1)),
    }
}

fn diff_path(path: &str) -> Option<String> {
    let path = path.strip_suffix('\t').unwrap_or(path);
    let decoded;
    let path = if let Some(quoted) = path
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
    {
        let mut bytes = quoted.bytes();
        let mut output = Vec::new();
        while let Some(byte) = bytes.next() {
            if byte != b'\\' {
                output.push(byte);
                continue;
            }
            output.push(match bytes.next()? {
                b'"' => b'"',
                b'\\' => b'\\',
                b'a' => 7,
                b'b' => 8,
                b't' => 9,
                b'n' => 10,
                b'v' => 11,
                b'f' => 12,
                b'r' => 13,
                head @ b'0'..=b'3' => {
                    let mid = bytes.next()?;
                    let low = bytes.next()?;
                    if !(b'0'..=b'7').contains(&mid) || !(b'0'..=b'7').contains(&low) {
                        return None;
                    }
                    (head - b'0') * 64 + (mid - b'0') * 8 + (low - b'0')
                }
                _ => return None,
            });
        }
        decoded = String::from_utf8(output).ok()?;
        &decoded
    } else {
        path
    };
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .map(str::to_owned)
}

#[cfg(test)]
mod reopened_handoff_tests {
    use super::*;
    use crate::forge::ForgeKind;
    use crate::forge_feed::{Activity, EventKind, Item};
    use crate::forge_store::ForgeLinkKind;

    fn card(name: &str) -> (Board, String) {
        let dir = crate::controller::Controller::scratch(name);
        std::fs::create_dir_all(&dir).unwrap();
        let board = Board::open(&dir.join("board.db")).unwrap();
        let project = board.create_project("demo").unwrap().id;
        let card = board.create_card(&project, "work", "", 0, &[]).unwrap().id;
        board.ready(&card).unwrap();
        (board, card)
    }

    fn finish(board: &Board, card: &str, summary: &str) {
        board
            .transition(card, CardStatus::Running, "card.dispatched")
            .unwrap();
        board.complete(card, summary, "{}", true).unwrap();
    }

    fn reopened(board: &Board, card: &str) -> Vec<String> {
        board
            .events(card)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "card.reopened")
            .map(|event| event.detail)
            .collect()
    }

    #[test]
    fn a_done_card_that_forge_feedback_requeues_can_complete_again() {
        let (board, card) = card("forge-rework-done");
        finish(&board, &card, "first handoff");
        let url = "https://github.com/example/repo/pull/1";
        let feedback = Activity {
            id: "changes".into(),
            item: Item {
                forge: ForgeKind::GitHub,
                host: "github.com".into(),
                repo: "example/repo".into(),
                kind: ForgeLinkKind::MergeRequest,
                number: 1,
            },
            item_url: url.into(),
            kind: EventKind::ChangesRequested,
            label: "Changes requested".into(),
            author: None,
            url: url.into(),
            text: "Please revise.".into(),
            at: chrono::Utc::now(),
            not_on_allowlist: false,
            read: false,
        };
        assert!(board
            .forge_rework(&card, &feedback, "> Please revise.")
            .unwrap());
        let history = reopened(&board, &card);
        assert_eq!(history.len(), 1, "{history:?}");
        assert!(history[0].contains("first handoff"), "{history:?}");
        finish(&board, &card, "second handoff");
        assert_eq!(board.card(&card).unwrap().status, CardStatus::Done);
    }

    #[test]
    fn a_stale_handoff_of_a_requeued_card_does_not_stop_its_completion() {
        let (board, card) = card("stale-handoff");
        board
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO card_handoffs VALUES (?1, 'old handoff', '{}', '2026-01-01T00:00:00Z')",
                [&card],
            )
            .unwrap();
        finish(&board, &card, "new handoff");
        assert!(reopened(&board, &card)[0].contains("old handoff"));
    }
}

#[cfg(test)]
mod forge_index_tests {
    use super::*;

    #[test]
    fn the_start_reads_reservations_through_an_index() {
        let board = Board::open_in_memory().unwrap();
        let db = board.lock().unwrap();
        let plan: Vec<String> = db
            .prepare(
                "EXPLAIN QUERY PLAN SELECT detail FROM events WHERE kind='attempt.reserved'
                 AND detail NOT IN (SELECT attempt FROM forge_tracked_attempts)",
            )
            .unwrap()
            .query_map([], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("events_forge_reserved")),
            "{plan:?}"
        );
    }
}
