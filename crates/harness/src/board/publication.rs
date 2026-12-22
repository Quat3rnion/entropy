use super::{board_io, review, BlockKind, Board, BoardError, Card, CardStatus};
use crate::forge::CardChange;
use crate::publish_worker::{Publication, State};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::json;

pub(super) fn initialize(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS card_publications (
            card TEXT PRIMARY KEY, attempt TEXT NOT NULL, active INTEGER NOT NULL,
            poll_at TEXT NOT NULL, payload TEXT NOT NULL
        );",
    )
    .map_err(board_io)
}

fn decode(raw: &str) -> Result<Publication, BoardError> {
    serde_json::from_str(raw).map_err(|error| BoardError::Corrupt(error.to_string()))
}

pub(super) fn read(db: &Connection, card: &str) -> Result<Option<Publication>, BoardError> {
    db.query_row(
        "SELECT payload FROM card_publications WHERE card=?1",
        [card],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(board_io)?
    .as_deref()
    .map(decode)
    .transpose()
}

pub(super) fn require_idle(db: &Connection, card: &str) -> Result<(), BoardError> {
    if read(db, card)?.is_some_and(|row| row.state.active() || row.state == State::Closed) {
        return Err(BoardError::ReviewConflict(
            "Use the publication controls for this card.".into(),
        ));
    }
    Ok(())
}

/// Stop only a matching publication that is waiting for a human. The merge
/// reservation and this decision race in the same database transaction.
pub(super) fn prepare_forge_rework(
    db: &Connection,
    card: &Card,
    event: &crate::forge_feed::Activity,
) -> Result<bool, BoardError> {
    let Some(mut row) = read(db, &card.id)? else {
        return Ok(true);
    };
    let own_link = row
        .forge_link(card, Utc::now())
        .is_some_and(|link| event.item_url.eq_ignore_ascii_case(&link.web_url));
    if own_link
        && row.failure_context.is_some()
        && event.kind == crate::forge_feed::EventKind::CheckFailed
        && row.latest.as_ref().is_some_and(|status| {
            status.checks.iter().any(|check| {
                check.status.failed() && check.url.as_deref() == Some(event.url.as_str())
            })
        })
    {
        // M80 has already put this check's evidence in the next goal.
        return Ok(false);
    }
    if !row.state.active() {
        return Ok(row.state != State::Closed);
    }
    if !own_link || !matches!(row.state, State::DraftOpen | State::WaitingForReview) {
        return Ok(false);
    }
    row.state = State::Abandoned;
    row.reason = Some("Rework requested on the forge.".into());
    Board::event(db, &card.id, row.state.event(), &row.summary().to_string())?;
    write(db, card, &row)?;
    Ok(true)
}

pub(super) fn enqueue(
    db: &Connection,
    card: &Card,
    publication: &mut Publication,
) -> Result<(), BoardError> {
    if read(db, &card.id)?.is_some() {
        // A rework attempt uses a new branch, not the old attempt's open or closed PR.
        publication.branch.push('-');
        publication
            .branch
            .push_str(publication.attempt.trim_start_matches("attempt-"));
    }
    write(db, card, publication)
}

fn write(db: &Connection, card: &Card, row: &Publication) -> Result<(), BoardError> {
    let raw = serde_json::to_string(row).map_err(|e| BoardError::Corrupt(e.to_string()))?;
    db.execute(
        "INSERT INTO card_publications VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(card) DO UPDATE SET attempt=excluded.attempt, active=excluded.active,
         poll_at=excluded.poll_at, payload=excluded.payload",
        params![
            card.id,
            row.attempt,
            row.state.active(),
            row.poll_at.to_rfc3339(),
            raw
        ],
    )
    .map_err(board_io)?;
    Ok(())
}

fn current_attempt(db: &Connection, card: &str, attempt: &str) -> Result<bool, BoardError> {
    Ok(review::current_attempt(db, card)?.as_deref() == Some(attempt))
}

impl Board {
    /// Publications that have no link yet. `linked` holds the stored link ids,
    /// so that the timer sweep does not read a linked publication again.
    pub(crate) fn published_forge_links(
        &self,
        linked: &[String],
    ) -> Result<Vec<crate::forge_store::ForgeLink>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare(
                "SELECT p.card,p.payload,
               (SELECT at FROM events WHERE card_id=p.card AND kind='publish.pr_open'
                AND json_extract(detail,'$.attempt_id')=p.attempt ORDER BY rowid LIMIT 1)
             FROM card_publications p WHERE json_extract(p.payload,'$.number') IS NOT NULL
               AND 'flnk-published-' || p.attempt NOT IN (SELECT value FROM json_each(?1))",
            )
            .map_err(board_io)?;
        let linked =
            serde_json::to_string(linked).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        let rows = stmt
            .query_map([linked], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(board_io)?;
        let mut links = Vec::new();
        for row in rows {
            let (id, payload, at) = row.map_err(board_io)?;
            let card = Self::card_in(&db, &id)?;
            let row = decode(&payload)?;
            if let Some(link) = row.forge_link(
                &card,
                at.and_then(|at| at.parse().ok()).unwrap_or_else(Utc::now),
            ) {
                links.push(link);
            }
        }
        Ok(links)
    }

    pub(crate) fn publication(&self, card: &str) -> Result<Option<Publication>, BoardError> {
        let db = self.lock()?;
        let card = Self::card_in(&db, card)?;
        publication_in(&db, &card)
    }

    pub(crate) fn due_publications(&self, now: DateTime<Utc>) -> Result<Vec<String>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db.prepare("SELECT card FROM card_publications WHERE active AND poll_at <= ?1 ORDER BY poll_at, card")
            .map_err(board_io)?;
        let rows = stmt
            .query_map([now.to_rfc3339()], |row| row.get(0))
            .map_err(board_io)?;
        rows.collect::<Result<_, _>>().map_err(board_io)
    }

    pub(crate) fn check_publication_contract(
        &self,
        id: &str,
        row: &Publication,
    ) -> Result<(), BoardError> {
        let db = self.lock()?;
        Self::check_completion_contract(&db, id, &row.passed_checks())
    }

    /// Publication state, the matching M78 block and the next card phase
    /// are committed together. A result cannot affect a successor attempt.
    pub(crate) fn save_publication(
        &self,
        id: &str,
        row: &Publication,
        disposition: Option<CardChange>,
    ) -> Result<(), BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let prev = publication_in(&tx, &card)?.ok_or_else(|| BoardError::NotFound(id.into()))?;
        if prev.attempt != row.attempt
            || (prev.state == State::Abandoned && row.state != State::Abandoned)
            || !current_attempt(&tx, id, &row.attempt)?
            || !matches!(
                card.status,
                CardStatus::Review | CardStatus::Blocked | CardStatus::Ready
            )
        {
            return Err(BoardError::ReviewConflict(
                "Publication no longer owns the card.".into(),
            ));
        }
        if prev.state != row.state
            || prev.candidate_revision != row.candidate_revision
            || prev.reason != row.reason
        {
            Self::event(&tx, id, row.state.event(), &row.summary().to_string())?;
        }

        if let Some(wait) = row.parked() {
            let raw =
                serde_json::to_string(&wait).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            if card.status == CardStatus::Review {
                Self::block_in(&tx, id, BlockKind::WaitingOnForge, &raw)?;
            } else if card.status == CardStatus::Blocked {
                tx.execute(
                    "DELETE FROM blocks WHERE card_id=?1 AND kind='waiting_on_forge' AND active",
                    [id],
                )
                .map_err(board_io)?;
                tx.execute(
                    "INSERT INTO blocks (card_id,kind,reason,count,source_phase,created_at,active)
                     VALUES (?1,'waiting_on_forge',?2,1,'review',?3,1)
                     ON CONFLICT(card_id,kind,reason) DO UPDATE SET active=1",
                    params![id, raw, Utc::now().to_rfc3339()],
                )
                .map_err(board_io)?;
            }
        } else {
            if card.status == CardStatus::Blocked {
                let own: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM blocks WHERE card_id=?1 AND active
                     AND (kind='forge_needs_input' AND ?2
                          OR kind='waiting_on_forge' AND json_valid(reason) AND json_extract(reason,'$.publication')=1))",
                    params![id, prev.state == State::Closed], |r| r.get(0),
                ).map_err(board_io)?;
                if !own {
                    return Err(BoardError::ReviewConflict(
                        "Another block owns this card.".into(),
                    ));
                }
                Self::unblock_in(&tx, &mut card, Some("review"), "card.unblocked")?;
            } else if card.status == CardStatus::Ready && row.state == State::Requested {
                Self::move_card(
                    &tx,
                    &mut card,
                    CardStatus::Review,
                    "card.review",
                    "Publish retry",
                )?;
            }
            match disposition {
                Some(CardChange::Complete) => {
                    let meta =
                        json!({"checks_passed": row.passed_checks(), "publication": row.summary()});
                    Self::complete_in(
                        &tx,
                        &mut card,
                        &if row.state == State::SecondaryPublished {
                            row.number.map_or_else(
                                || format!("Published branch {}", row.branch),
                                |n| format!("Opened secondary draft #{n}"),
                            )
                        } else {
                            format!("Merged PR #{}", row.number.unwrap_or_default())
                        },
                        &meta.to_string(),
                    )?;
                }
                Some(CardChange::Requeue) => {
                    Self::event(
                        &tx,
                        id,
                        "forge.wait_resolved",
                        row.failure_context.as_deref().unwrap(),
                    )?;
                    Self::move_card(
                        &tx,
                        &mut card,
                        CardStatus::Ready,
                        "card.ready",
                        "Forge checks failed",
                    )?;
                }
                Some(CardChange::NeedsInput) => {
                    Self::block_in(
                        &tx,
                        id,
                        BlockKind::ForgeNeedsInput,
                        row.reason.as_deref().unwrap_or("PR closed"),
                    )?;
                }
                None if row.state == State::Abandoned => {
                    Self::move_card(
                        &tx,
                        &mut card,
                        CardStatus::Ready,
                        "card.ready",
                        "Publication abandoned",
                    )?;
                }
                None => {}
                Some(change) => {
                    unreachable!("invalid terminal publication disposition: {change:?}")
                }
            }
        }
        write(&tx, &card, row)?;
        tx.commit().map_err(board_io)
    }

    pub(crate) fn publication_action(
        &self,
        id: &str,
        retry: bool,
    ) -> Result<Publication, BoardError> {
        let mut row = self
            .publication(id)?
            .ok_or_else(|| BoardError::NotFound(id.into()))?;
        let allowed = if retry {
            row.state == State::Failed
        } else {
            row.state.active() || matches!(row.state, State::Failed | State::Closed)
        };
        if !allowed {
            return Err(BoardError::ReviewConflict(
                "This publication cannot take that action.".into(),
            ));
        }
        row.operator_action(retry);
        self.save_publication(id, &row, None)?;
        Ok(row)
    }
}

fn publication_in(db: &Connection, card: &Card) -> Result<Option<Publication>, BoardError> {
    if let Some(row) = read(db, &card.id)? {
        return Ok(Some(row));
    }
    if card.status != CardStatus::Review {
        return Ok(None);
    }
    // M79 could approve a patch digest before sealing Git commits existed.
    // It is not safe to synthesize evidence or a destination after the fact.
    let Some(event) = current_request(db, &card.id)? else {
        return Ok(None);
    };
    let attempt = event["attempt_id"].as_str().unwrap_or_default();
    let revision = event["candidate_revision"].as_str().unwrap_or_default();
    let policy = event["policy"]
        .as_str()
        .and_then(crate::policy::Policy::from_key)
        .ok_or_else(|| BoardError::Corrupt("Unknown legacy publication policy".into()))?;
    let mut row = Publication::requested(card, attempt, revision, &json!({}), policy, None);
    row.state = State::Failed;
    row.reason = Some(
        "This approval predates Git verification evidence. Abandon and run a new attempt.".into(),
    );
    Ok(Some(row))
}

pub(super) fn current_request(
    db: &Connection,
    id: &str,
) -> Result<Option<serde_json::Value>, BoardError> {
    let row: Option<String> = db
        .query_row(
            "SELECT detail FROM events WHERE card_id=?1 AND kind='review.publish_requested'
         AND json_extract(detail,'$.attempt_id')=?2
         ORDER BY seq DESC LIMIT 1",
            params![id, review::current_attempt(db, id)?],
            |r| r.get(0),
        )
        .optional()
        .map_err(board_io)?;
    // A terminal success or an abandonment resolved the request. Active,
    // failed and closed publications still own the card.
    if read(db, id)?.is_some_and(|p| {
        matches!(
            p.state,
            State::Abandoned | State::Merged | State::SecondaryPublished
        )
    }) {
        return Ok(None);
    }
    row.as_deref().map(review::decode).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Policy;

    fn done_card_with(state: State) -> (Board, Card) {
        let board = Board::open_in_memory().unwrap();
        let project = board.create_project("Work").unwrap();
        let card = board
            .create_card(&project.id, "Published", "", 1, &[])
            .unwrap();
        let db = board.lock().unwrap();
        db.execute(
            "INSERT INTO attempts VALUES ('att-1', ?1, 'finished', ?2)",
            params![
                card.id.clone(),
                json!({"finished_at": "2026-01-01T00:00:00Z"}).to_string()
            ],
        )
        .unwrap();
        db.execute(
            "UPDATE cards SET status='done' WHERE id=?1",
            [card.id.clone()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO events (at, card_id, kind, detail)
             VALUES ('2026-01-01T00:00:00Z', ?1, 'review.publish_requested', ?2)",
            params![card.id, json!({"attempt_id": "att-1"}).to_string()],
        )
        .unwrap();
        let mut row = Publication::requested(
            &card,
            "att-1",
            &"a".repeat(40),
            &json!({"regression": "passed"}),
            Policy::AutoMerge,
            None,
        );
        row.state = state;
        write(&db, &card, &row).unwrap();
        drop(db);
        (board, card)
    }

    #[test]
    fn successful_publication_allows_reopen_while_pending_guards_stay() {
        for state in [State::Merged, State::SecondaryPublished] {
            let (board, card) = done_card_with(state);
            let reopened = board.move_card_status(&card.id, CardStatus::Ready);
            assert!(
                reopened.is_ok(),
                "{state:?} must not block reopening: {reopened:?}"
            );
            assert_eq!(reopened.unwrap().status, CardStatus::Ready);
        }
        for state in [State::DraftOpen, State::Failed, State::Closed] {
            let (board, card) = done_card_with(state);
            let blocked = board.move_card_status(&card.id, CardStatus::Ready);
            assert!(blocked.is_err(), "{state:?} still owns the card");
        }
    }
}
