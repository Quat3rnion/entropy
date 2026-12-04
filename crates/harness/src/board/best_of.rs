//! Durable batch intent and attempt outcomes. Queue entries are only wakeups:
//! a claim may go from queued to running once, in the dispatch transaction.
use super::*;
use crate::model_routing::ModelTarget;
use serde_json::{json, Value};

pub(super) fn initialize(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS best_of_batches (
             id TEXT PRIMARY KEY, card TEXT NOT NULL, base TEXT NOT NULL, directory TEXT NOT NULL, scratch TEXT NOT NULL,
             state TEXT NOT NULL, pause_reason TEXT, pick_attempt TEXT, pick_token TEXT
         );
         CREATE UNIQUE INDEX IF NOT EXISTS best_of_active_card ON best_of_batches(card)
             WHERE state IN ('active', 'awaiting_pick');
         CREATE TABLE IF NOT EXISTS best_of_attempts (
             id TEXT PRIMARY KEY, batch TEXT NOT NULL, choice TEXT NOT NULL, status TEXT NOT NULL,
             model TEXT NOT NULL, route_provider TEXT NOT NULL, started TEXT, finished TEXT,
             checks TEXT, error TEXT, unsealed_edits INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS best_of_attempts_batch ON best_of_attempts(batch);",
    )
    .map_err(board_io)
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub agent: Option<String>,
    pub model: Option<ModelTarget>,
    pub route: Option<String>,
}

pub(crate) struct Job {
    pub id: String,
    pub card: String,
    pub project: String,
    pub base: String,
    pub directory: String,
    pub scratch: String,
    pub choice: Choice,
    pub provider: String,
}

pub(crate) fn active(db: &Connection, card: &str) -> Result<bool, BoardError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM best_of_batches WHERE card=?1 AND state IN ('active','awaiting_pick'))",
        [card],
        |r| r.get(0),
    ).map_err(board_io)
}

pub(super) fn require_idle(db: &Connection, card: &str) -> Result<(), BoardError> {
    if active(db, card)? {
        return Err(BoardError::ReviewConflict(
            "This card has an active best-of batch.".into(),
        ));
    }
    Ok(())
}

pub(crate) fn active_slots(db: &Connection, project: &str) -> Result<usize, BoardError> {
    db.query_row(
        "SELECT COALESCE(SUM(MAX(1, (SELECT COUNT(*) FROM best_of_attempts a
          JOIN best_of_batches b ON b.id=a.batch WHERE b.card=c.id AND a.status='running'))),0)
          FROM cards c WHERE c.project_id=?1 AND c.status='running'",
        [project],
        |r| r.get::<_, u32>(0),
    )
    .map(|count| count as usize)
    .map_err(board_io)
}

pub(crate) fn claimable(db: &Connection, card: &str, id: &str) -> Result<bool, BoardError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM best_of_attempts a JOIN best_of_batches b ON b.id=a.batch
         WHERE a.id=?1 AND b.card=?2 AND a.status='queued' AND b.state='active' AND b.pause_reason IS NULL)",
        params![id, card], |r| r.get(0),
    ).map_err(board_io)
}

pub(crate) fn claimed(db: &Connection, id: &str, now: DateTime<Utc>) -> Result<(), BoardError> {
    db.execute(
        "UPDATE best_of_attempts SET status='running', started=?2 WHERE id=?1",
        params![id, now.to_rfc3339()],
    )
    .map_err(board_io)?;
    Ok(())
}

fn settle(db: &Connection, card: &mut Card, batch: &str) -> Result<(), BoardError> {
    let (pending, running, verified, pause): (bool, bool, bool, Option<String>) = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM best_of_attempts WHERE batch=?1 AND status='queued'),
                EXISTS(SELECT 1 FROM best_of_attempts WHERE batch=?1 AND status='running'),
                EXISTS(SELECT 1 FROM best_of_attempts WHERE batch=?1 AND status='verified'),
                pause_reason FROM best_of_batches WHERE id=?1",
            [batch],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(board_io)?;
    if running {
        return Ok(());
    }
    if let Some(reason) = pause {
        *card = Board::block_in(db, &card.id, BlockKind::SpendingLimit, &reason)?;
    } else if pending {
        Board::move_card(db, card, CardStatus::Ready, "best_of.queued", batch)?;
    } else if verified {
        db.execute(
            "UPDATE best_of_batches SET state='awaiting_pick' WHERE id=?1",
            [batch],
        )
        .map_err(board_io)?;
        Board::move_card(db, card, CardStatus::Paused, "best_of.awaiting_pick", batch)?;
    } else {
        db.execute(
            "UPDATE best_of_batches SET state='failed' WHERE id=?1",
            [batch],
        )
        .map_err(board_io)?;
        *card = Board::block_in(
            db,
            &card.id,
            BlockKind::Transient,
            "No best-of attempt passed verification.",
        )?;
    }
    Ok(())
}

fn job(row: &rusqlite::Row<'_>) -> rusqlite::Result<(Job, String)> {
    let raw: String = row.get(5)?;
    let choice = serde_json::from_str(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok((
        Job {
            id: row.get(0)?,
            card: row.get(1)?,
            project: row.get(2)?,
            base: row.get(3)?,
            directory: row.get(4)?,
            scratch: row.get(8)?,
            choice,
            provider: row.get(6)?,
        },
        row.get(7)?,
    ))
}

const JOBS: &str =
    "SELECT a.id,b.card,c.project_id,b.base,b.directory,a.choice,a.route_provider,a.status,b.scratch
    FROM best_of_attempts a JOIN best_of_batches b ON b.id=a.batch JOIN cards c ON c.id=b.card";

impl Board {
    pub(crate) fn best_of_paused_projects(&self) -> Result<Vec<String>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare(
                "SELECT DISTINCT c.project_id FROM best_of_batches b JOIN cards c ON c.id=b.card
             WHERE b.state='active' AND b.pause_reason IS NOT NULL AND c.status='blocked'",
            )
            .map_err(board_io)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(board_io)?;
        rows.collect::<Result<_, _>>().map_err(board_io)
    }

    pub(crate) fn best_of_unselected(
        &self,
        card: &str,
    ) -> Result<std::collections::HashSet<String>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare(
                "SELECT a.id FROM best_of_attempts a JOIN best_of_batches b ON a.batch=b.id
            WHERE b.card=?1 AND a.status!='selected'",
            )
            .map_err(board_io)?;
        let rows = stmt.query_map([card], |r| r.get(0)).map_err(board_io)?;
        rows.collect::<Result<_, _>>().map_err(board_io)
    }

    pub(crate) fn best_of_paused_edits(
        &self,
        project: &str,
        card: Option<&str>,
    ) -> Result<u32, BoardError> {
        self.lock()?
            .query_row(
                "SELECT COUNT(*) FROM best_of_attempts a
             JOIN best_of_batches b ON b.id=a.batch JOIN cards c ON c.id=b.card
             WHERE a.unsealed_edits AND b.pause_reason IS NOT NULL
             AND c.project_id=?1 AND (?2 IS NULL OR c.id=?2)",
                params![project, card],
                |r| r.get(0),
            )
            .map_err(board_io)
    }

    pub(crate) fn best_of_active(&self, card: &str) -> Result<bool, BoardError> {
        active(&*self.lock()?, card)
    }

    pub(crate) fn active_dispatch_slots(&self, project: &str) -> Result<usize, BoardError> {
        active_slots(&*self.lock()?, project)
    }

    pub(crate) fn best_of_known(&self, card: &str, id: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM best_of_batches WHERE card=?1 AND id=?2)",
                params![card, id],
                |r| r.get(0),
            )
            .map_err(board_io)
    }

    pub(crate) fn start_best_of(
        &self,
        card_id: &str,
        id: &str,
        directory: &str,
        base: &str,
        scratch: &str,
        choices: &[(Choice, ModelTarget)],
        plan_required: bool,
        plan_revision: Option<u64>,
    ) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, card_id)?;
        if tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM best_of_batches WHERE card=?1 AND id=?2)",
                params![card_id, id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(board_io)?
        {
            return Ok(());
        }
        require_idle(&tx, card_id)?;
        publication::require_idle(&tx, card_id)?;
        if !matches!(card.status, CardStatus::Ready | CardStatus::Todo)
            || Self::has_open_parent(&tx, card_id)?
            || Self::active_block_source(&tx, card_id)?.is_some()
            || !Self::pending_children_in(&tx, card_id)?.is_empty()
            || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM delegated_card_links WHERE parent_id=?1 OR card_id=?1)",
                [card_id], |r| r.get::<_, bool>(0),
            ).map_err(board_io)?
            || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE card_id=?1 AND json_extract(payload,'$.finished_at') IS NULL)",
                [card_id], |r| r.get::<_, bool>(0),
            ).map_err(board_io)?
        {
            return Err(BoardError::ReviewConflict(
                "Start best-of on a Ready or Todo card with no open dependencies, runs, or delegated work.".into(),
            ));
        }
        if card.plan.as_ref().map(|p| p.revision) != plan_revision
            || card
                .plan
                .as_ref()
                .map_or(plan_required, |p| p.state != plan::State::Approved)
        {
            return Err(BoardError::ReviewConflict(
                "Approve this card's plan before starting best-of.".into(),
            ));
        }
        tx.execute("INSERT INTO best_of_batches (id,card,base,directory,scratch,state) VALUES (?1,?2,?3,?4,?5,'active')",
            params![id,card_id,base,directory,scratch]).map_err(board_io)?;
        for (i, (choice, model)) in choices.iter().enumerate() {
            let key = format!("attempt-{id}-{}", i + 1);
            tx.execute(
                "INSERT INTO best_of_attempts (id,batch,choice,status,model,route_provider)
                 VALUES (?1,?2,?3,'queued',?4,?5)",
                params![
                    key,
                    id,
                    serde_json::to_string(choice)
                        .map_err(|e| BoardError::Corrupt(e.to_string()))?,
                    model.model,
                    model.provider_id
                ],
            )
            .map_err(board_io)?;
        }
        Self::move_card(&tx, &mut card, CardStatus::Ready, "best_of.started", id)?;
        tx.commit().map_err(board_io)
    }

    pub(crate) fn best_of_jobs(
        &self,
        statuses: &str,
        queued: bool,
    ) -> Result<Vec<Job>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db.prepare(&format!(
            "{JOBS} WHERE instr(',' || ?1 || ',', ',' || a.status || ',') > 0
             AND (NOT ?2 OR (b.state='active' AND b.pause_reason IS NULL AND c.status IN ('ready','running')))
             ORDER BY b.rowid,a.rowid",
        )).map_err(board_io)?;
        let rows = stmt
            .query_map(params![statuses, queued], job)
            .map_err(board_io)?;
        rows.map(|r| r.map(|(job, _)| job).map_err(board_io))
            .collect()
    }

    pub(crate) fn queued_best_of(&self, id: &str) -> Result<Option<Job>, BoardError> {
        let db = self.lock()?;
        db.query_row(
            &format!(
                "{JOBS} WHERE a.id=?1 AND a.status='queued' AND b.state='active'
             AND b.pause_reason IS NULL AND c.status IN ('ready','running')"
            ),
            [id],
            job,
        )
        .optional()
        .map(|r| r.map(|(job, _)| job))
        .map_err(board_io)
    }

    pub(crate) fn best_of_provider(
        &self,
        id: &str,
        target: &ModelTarget,
    ) -> Result<(), BoardError> {
        self.lock()?.execute(
            "UPDATE best_of_attempts SET route_provider=?2,model=?3 WHERE id=?1 AND status='queued'",
            params![id,target.provider_id,target.model],
        ).map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn finish_best_of(
        &self,
        id: &str,
        status: &str,
        error: Option<&str>,
        checks: &Value,
        candidate: Option<review::Candidate<'_>>,
        unsealed_edits: bool,
    ) -> Result<CardStatus, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let state = finish_in(&tx, id, status, error, checks, candidate, unsealed_edits)?
            .ok_or_else(|| {
                BoardError::ReviewConflict("Best-of attempt no longer owns its claim.".into())
            })?;
        tx.commit().map_err(board_io)?;
        Ok(state)
    }

    pub(crate) fn best_of_view(
        &self,
        card: &str,
        batch: Option<&str>,
    ) -> Result<Value, BoardError> {
        let db = self.lock()?;
        let card = Self::card_in(&db, card)?;
        let row: Option<(String, String, String, Option<String>)> = db
            .query_row(
                "SELECT id,base,state,pause_reason FROM best_of_batches
             WHERE card=?1 AND (?2 IS NULL OR id=?2) ORDER BY rowid DESC LIMIT 1",
                params![card.id, batch],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(board_io)?;
        let Some((id, base, state, pause)) = row else {
            return if let Some(batch) = batch {
                Err(BoardError::NotFound(batch.into()))
            } else {
                Ok(Value::Null)
            };
        };
        let mut stmt = db.prepare(
            "SELECT a.id,a.choice,a.status,a.model,a.started,a.finished,a.checks,a.error,r.patch
             FROM best_of_attempts a LEFT JOIN review_candidates r ON r.attempt_id=a.id
             WHERE a.batch=?1 ORDER BY a.rowid"
        ).map_err(board_io)?;
        let rows = stmt
            .query_map([&id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })
            .map_err(board_io)?;
        let attempts = rows.map(|r| {
            let (id,choice,status,model,started,finished,checks,error,patch) = r.map_err(board_io)?;
            let elapsed = started.as_deref().and_then(|at| at.parse::<DateTime<Utc>>().ok())
                .map(|at| finished.as_deref().and_then(|end| end.parse::<DateTime<Utc>>().ok())
                    .unwrap_or_else(Utc::now).signed_duration_since(at).num_milliseconds().max(0));
            let patch = patch.as_deref().map(review::decode::<crate::verifier::CandidatePatch>).transpose()?;
            Ok(json!({
                "id":id,"choice":review::decode::<Choice>(&choice)?,"status":status,"model":model,
                "duration_ms":elapsed,"checks":checks.as_deref().map(review::decode::<Value>).transpose()?,
                "error":error,"patch":patch.as_ref().map(|p| &p.text),
                "truncated":patch.is_some_and(|p|p.truncated),
            }))
        }).collect::<Result<Vec<_>, BoardError>>()?;
        let mut history = db
            .prepare("SELECT id,state FROM best_of_batches WHERE card=?1 ORDER BY rowid DESC")
            .map_err(board_io)?;
        let history = history
            .query_map([&card.id], |r| {
                Ok(json!({"id":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?}))
            })
            .map_err(board_io)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(board_io)?;
        Ok(
            json!({"id":id,"base_revision":base,"state":state,"pause_reason":pause,"attempts":attempts,"batches":history}),
        )
    }

    pub(crate) fn pick_best_of(
        &self,
        card_id: &str,
        attempt: &str,
        confirmation: Option<&str>,
    ) -> Result<Option<String>, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, card_id)?;
        let conflict = || {
            BoardError::ReviewConflict(
                "Only a verified attempt in a batch awaiting a pick can be selected.".into(),
            )
        };
        if card.status != CardStatus::Paused {
            return Err(conflict());
        }
        let (batch, token, target): (String, Option<String>, Option<String>) = tx
            .query_row(
                "SELECT b.id,b.pick_token,b.pick_attempt FROM best_of_batches b
             JOIN best_of_attempts a ON a.batch=b.id JOIN review_candidates r ON a.id=r.attempt_id
             WHERE b.card=?1 AND b.state='awaiting_pick' AND a.id=?2 AND a.status='verified'",
                params![card_id, attempt],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(board_io)?
            .ok_or_else(conflict)?;
        let result = if let Some(provided) = confirmation {
            if token.as_deref() != Some(provided) || target.as_deref() != Some(attempt) {
                return Err(BoardError::ReviewConflict(
                    "Confirm the same attempt that you picked.".into(),
                ));
            }
            tx.execute(
                "UPDATE best_of_batches SET state='selected', pick_token=NULL WHERE id=?1",
                [&batch],
            )
            .map_err(board_io)?;
            tx.execute(
                "UPDATE best_of_attempts SET status=CASE WHEN id=?1 THEN 'selected' ELSE 'archived' END
                 WHERE batch=?2", params![attempt,batch],
            ).map_err(board_io)?;
            tx.execute(
                "UPDATE attempts SET status='archived' WHERE id IN
                (SELECT id FROM best_of_attempts WHERE batch=?1 AND status='archived')",
                [batch],
            )
            .map_err(board_io)?;
            Self::move_card(
                &tx,
                &mut card,
                CardStatus::Review,
                "best_of.selected",
                attempt,
            )?;
            None
        } else {
            let token = Uuid::new_v4().to_string();
            tx.execute(
                "UPDATE best_of_batches SET pick_attempt=?2,pick_token=?3 WHERE id=?1",
                params![batch, attempt, token],
            )
            .map_err(board_io)?;
            Some(token)
        };
        tx.commit().map_err(board_io)?;
        Ok(result)
    }
}

pub(super) fn finish_in(
    db: &Connection,
    id: &str,
    status: &str,
    error: Option<&str>,
    checks: &Value,
    candidate: Option<review::Candidate<'_>>,
    unsealed_edits: bool,
) -> Result<Option<CardStatus>, BoardError> {
    let row: Option<(String,String,String)> = db.query_row(
        "SELECT b.id,b.card,a.status FROM best_of_attempts a JOIN best_of_batches b ON b.id=a.batch WHERE a.id=?1",
        [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).optional().map_err(board_io)?;
    let Some((batch, card_id, current)) = row else {
        return Ok(None);
    };
    let mut card = Board::card_in(db, &card_id)?;
    if current != "running" || card.status != CardStatus::Running {
        return Err(BoardError::ReviewConflict(
            "Best-of attempt no longer owns its claim.".into(),
        ));
    }
    let raw: String = db
        .query_row("SELECT payload FROM attempts WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .map_err(board_io)?;
    let mut attempt = review::decode::<Attempt>(&raw)?;
    attempt.finished_at = Some(Utc::now());
    db.execute(
        "UPDATE attempts SET status=?2,payload=?3 WHERE id=?1",
        params![
            id,
            status,
            serde_json::to_string(&attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?
        ],
    )
    .map_err(board_io)?;
    db.execute(
        "UPDATE best_of_attempts SET status=?2,finished=?3,error=?4,checks=?5,unsealed_edits=?6 WHERE id=?1",
        params![
            id,
            status,
            attempt.finished_at.unwrap().to_rfc3339(),
            error,
            checks.to_string(),
            unsealed_edits
        ],
    )
    .map_err(board_io)?;
    if let Some(candidate) = candidate {
        review::record_candidate(db, &card.id, id, candidate)?;
    }
    if status == "spending_paused" {
        db.execute(
            "UPDATE best_of_batches SET pause_reason=?2 WHERE id=?1",
            params![batch, error],
        )
        .map_err(board_io)?;
    }
    Board::event(
        db,
        &card.id,
        "best_of.attempt_outcome",
        &json!({"attempt_id":id,"status":status}).to_string(),
    )?;
    settle(db, &mut card, &batch)?;
    use crate::card_run_lifecycle::Exit;
    let exit = match status {
        "verified" => Exit::Review,
        "spending_paused" => Exit::Spend,
        "unknown" => Exit::Unknown,
        _ => Exit::Failed,
    };
    crate::card_run_lifecycle::close_in(db, id, exit, card.status)?;
    Ok(Some(card.status))
}

impl Board {
    pub(crate) fn best_of_keeps_edits(&self, id: &str) -> Result<bool, BoardError> {
        self.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM best_of_attempts a JOIN best_of_batches b ON b.id=a.batch
             WHERE a.id=?1 AND a.unsealed_edits AND b.pause_reason IS NOT NULL)",
            [id], |r| r.get(0),
        ).map_err(board_io)
    }

    pub(crate) fn best_of_released_checkouts(&self) -> Result<Vec<Job>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare(&format!(
                "{JOBS} WHERE a.unsealed_edits AND b.pause_reason IS NULL",
            ))
            .map_err(board_io)?;
        let rows = stmt.query_map([], job).map_err(board_io)?;
        rows.map(|r| r.map(|(job, _)| job).map_err(board_io))
            .collect()
    }

    pub(crate) fn best_of_checkout_removed(&self, id: &str) -> Result<(), BoardError> {
        self.lock()?
            .execute(
                "UPDATE best_of_attempts SET unsealed_edits=0 WHERE id=?1",
                [id],
            )
            .map_err(board_io)?;
        Ok(())
    }
}

pub(super) fn resume_in(db: &Connection, card: &mut Card) -> Result<(), BoardError> {
    let id: Option<String> = db
        .query_row(
            "UPDATE best_of_batches SET pause_reason=NULL WHERE card=?1 AND state='active'
         AND pause_reason IS NOT NULL RETURNING id",
            [&card.id],
            |r| r.get(0),
        )
        .optional()
        .map_err(board_io)?;
    if let Some(batch) = id {
        settle(db, card, &batch)?;
    }
    Ok(())
}
