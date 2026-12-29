//! Durable planning claims and ordinary Board mutations for automatic triage.

use super::{agent_writes, board_io, review, Board, BoardError, Card, CardStatus};
use crate::auto_triage::decision::{Child, Decision};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

pub(super) fn initialize(conn: &Connection) -> Result<(), BoardError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS auto_triage_claims (
            card_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, token TEXT NOT NULL,
            fence INTEGER NOT NULL, invalidated INTEGER NOT NULL DEFAULT 0, result TEXT
         );
         CREATE INDEX IF NOT EXISTS auto_triage_claims_project ON auto_triage_claims(project_id);
         CREATE TABLE IF NOT EXISTS auto_triage_children (
            card_id TEXT PRIMARY KEY, source_id TEXT NOT NULL, position INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS auto_triage_children_source
             ON auto_triage_children(source_id, position);
         CREATE INDEX IF NOT EXISTS auto_dispatch_integration_events
             ON events(card_id, seq)
             WHERE kind IN ('auto_dispatch.integration_waiting','auto_dispatch.integration_ready');
         DROP TRIGGER IF EXISTS auto_triage_project_changed;
         CREATE TRIGGER auto_triage_project_changed AFTER UPDATE ON projects
         WHEN OLD.directory IS NOT NEW.directory OR OLD.git_url IS NOT NEW.git_url
           OR OLD.default_branch IS NOT NEW.default_branch OR OLD.instructions IS NOT NEW.instructions
           OR OLD.worker_settings IS NOT NEW.worker_settings
           OR OLD.formatter_settings IS NOT NEW.formatter_settings
           OR OLD.ssh_location IS NOT NEW.ssh_location
         BEGIN
            UPDATE auto_triage_claims SET invalidated=1 WHERE project_id=NEW.id AND result IS NULL;
         END;
         CREATE TRIGGER IF NOT EXISTS auto_triage_publish_changed AFTER UPDATE ON publish_policy
         WHEN OLD.settings IS NOT NEW.settings
         BEGIN
            UPDATE auto_triage_claims SET invalidated=1 WHERE project_id=NEW.project AND result IS NULL;
         END;
         CREATE TRIGGER IF NOT EXISTS auto_triage_publish_set AFTER INSERT ON publish_policy
         BEGIN
            UPDATE auto_triage_claims SET invalidated=1 WHERE project_id=NEW.project AND result IS NULL;
         END;",
    )
    .map_err(board_io)
}

#[derive(Debug)]
pub(crate) struct Claim {
    card: Card,
    token: String,
    request_permission_taken: AtomicBool,
}

impl Claim {
    pub(crate) fn card(&self) -> &Card {
        &self.card
    }

    pub(crate) fn take_request_permission(&self) -> bool {
        !self.request_permission_taken.swap(true, Ordering::AcqRel)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ApplyResult {
    Single { card_id: String },
    Split { card_ids: Vec<String> },
    Clarification,
    Failed,
    Stale,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Failure {
    Unavailable(&'static str),
    Denied(&'static str),
    InvalidDecision(&'static str),
    Interrupted,
    ControllerStopped,
}

impl Failure {
    fn detail(self) -> String {
        match self {
            Self::Unavailable(reason) | Self::Denied(reason) => {
                format!("{reason} Specify this card manually.")
            }
            Self::InvalidDecision(reason) => format!("Automatic triage returned an invalid result. {reason} Specify this card manually."),
            Self::Interrupted => "The automatic triage request may have run. It was not retried. Specify this card manually.".into(),
            Self::ControllerStopped => "The controller stopped during automatic triage. The request may have run. It was not retried. Specify this card manually.".into(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Provenance {
    Single,
    Child { source_id: String },
    Tracker,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SplitPrerequisite {
    pub card_id: String,
    pub attempt_id: Option<String>,
    pub revision: Option<String>,
    pub base: Option<String>,
}

pub(crate) const INTEGRATION_GUIDANCE: &str =
    "Integrate each exact verified prerequisite commit into this card's selected local execution base. Keep its changed paths intact. This check does not apply, publish, or fetch changes.";

fn provenance(
    conn: &Connection,
    project_id: &str,
    card_id: &str,
) -> Result<Option<Provenance>, BoardError> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT json_extract(a.result, '$.kind'), child.source_id
             FROM cards c
             LEFT JOIN auto_triage_claims a ON a.card_id=c.id AND a.project_id=c.project_id
             LEFT JOIN auto_triage_children child ON child.card_id=c.id
             WHERE c.project_id=?1 AND c.id=?2",
            params![project_id, card_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(board_io)?;
    Ok(match row {
        Some((Some(kind), _)) if kind == "single" => Some(Provenance::Single),
        Some((Some(kind), _)) if kind == "split" => Some(Provenance::Tracker),
        Some((_, Some(source_id))) => Some(Provenance::Child { source_id }),
        _ => None,
    })
}

pub(super) fn is_tracker(conn: &Connection, id: &str) -> Result<bool, BoardError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM auto_triage_claims
         WHERE card_id=?1 AND json_extract(result,'$.kind')='split')",
        [id],
        |row| row.get(0),
    )
    .map_err(board_io)
}

pub(super) fn require_early_close_allowed(
    conn: &Connection,
    card: &Card,
) -> Result<(), BoardError> {
    if is_tracker(conn, &card.id)? {
        return Err(BoardError::PlanConflict(format!(
            "Cannot close auto-triage tracker {} before it settles. Its children must record their handoffs and the tracker must satisfy its completion checks.",
            card.id
        )));
    }
    let tracker: Option<String> = conn
        .query_row(
            "SELECT child.source_id FROM auto_triage_children child WHERE child.card_id=?1
             AND (
                 NOT EXISTS (SELECT 1 FROM card_handoffs WHERE card_id=?1)
                 OR NOT EXISTS (
                     SELECT 1 FROM cards tracker WHERE tracker.id=child.source_id
                     AND tracker.status IN ('done','archived')
                 )
             )",
            [&card.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)?;
    if let Some(tracker) = tracker {
        return Err(BoardError::PlanConflict(format!(
            "Cannot close this auto-triage child in an early phase. Its tracker needs a handoff from finished work, not an earlier attempt. Open tracker card {tracker} to see the split."
        )));
    }
    Ok(())
}

impl Board {
    pub(crate) fn split_prerequisites(
        &self,
        card: &str,
    ) -> Result<Vec<SplitPrerequisite>, BoardError> {
        Self::split_prerequisites_in(&*self.lock()?, card)
    }

    pub(crate) fn split_prerequisites_in(
        db: &Connection,
        card: &str,
    ) -> Result<Vec<SplitPrerequisite>, BoardError> {
        // UNION (not UNION ALL) makes cycles safe. Triage accepts at most
        // eight children; the extra row is a fail-closed corruption guard.
        let mut stmt = db.prepare(
            "WITH RECURSIVE related(id) AS (
                SELECT card_id FROM auto_triage_children WHERE card_id=?1
                UNION
                SELECT deps.dep_id FROM related JOIN deps ON deps.card_id=related.id
                JOIN auto_triage_children peer ON peer.card_id=deps.dep_id
                JOIN auto_triage_children child ON child.card_id=?1 AND child.source_id=peer.source_id
                LIMIT ?2
             ), completed AS (
                SELECT r.id,
                       CASE WHEN json_extract(h.metadata_json,'$.publication.state') IN ('merged','secondary_published')
                            THEN json_extract(h.metadata_json,'$.publication.attempt_id')
                            ELSE json_extract(h.metadata_json,'$.review.attempt_id') END attempt,
                       CASE WHEN json_extract(h.metadata_json,'$.publication.state') IN ('merged','secondary_published')
                            THEN json_extract(h.metadata_json,'$.publication.candidate_revision')
                            ELSE json_extract(h.metadata_json,'$.review.candidate_revision') END revision
                FROM related r LEFT JOIN cards c ON c.id=r.id
                LEFT JOIN card_handoffs h ON h.card_id=r.id AND c.status IN ('done','archived')
                WHERE r.id!=?1
             )
             SELECT c.id, a.id, v.revision, json_extract(v.checks,'$.base_revision')
             FROM completed c
             LEFT JOIN attempts a ON a.id=c.attempt AND a.card_id=c.id AND a.status='finished'
             LEFT JOIN review_candidates v ON v.attempt_id=a.id AND v.revision=c.revision
                AND json_extract(v.checks,'$.regression')='passed'
                AND json_type(v.checks,'$.base_revision')='text'
             ORDER BY c.id",
        ).map_err(board_io)?;
        let rows = stmt
            .query_map(
                params![card, crate::auto_triage::decision::MAX_CHILDREN as i64 + 1],
                |row| {
                    Ok(SplitPrerequisite {
                        card_id: row.get(0)?,
                        attempt_id: row.get(1)?,
                        revision: row.get(2)?,
                        base: row.get(3)?,
                    })
                },
            )
            .map_err(board_io)?;
        rows.map(|row| row.map_err(board_io)).collect()
    }

    pub(crate) fn record_split_integration_in(
        db: &Connection,
        card_id: &str,
        ready: bool,
    ) -> Result<(), BoardError> {
        let last: Option<String> = db
            .query_row(
                "SELECT kind FROM events WHERE card_id=?1
             AND kind IN ('auto_dispatch.integration_waiting','auto_dispatch.integration_ready')
             ORDER BY seq DESC LIMIT 1",
                [card_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let (event, status, reason) = if ready {
            (
                "auto_dispatch.integration_ready",
                "integration_ready",
                "The selected local execution base satisfies the integration requirement.",
            )
        } else {
            (
                "auto_dispatch.integration_waiting",
                "waiting_on_integration",
                INTEGRATION_GUIDANCE,
            )
        };
        if last.as_deref() != Some(event) && (!ready || last.is_some()) {
            Self::event(
                db,
                card_id,
                event,
                &serde_json::json!({"status": status, "reason":reason}).to_string(),
            )?;
        }
        Ok(())
    }

    pub(crate) fn record_split_integration_wait(&self, card_id: &str) -> Result<(), BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if matches!(
            Self::card_in(&tx, card_id)?.status,
            CardStatus::Todo | CardStatus::Ready | CardStatus::Blocked
        ) {
            Self::record_split_integration_in(&tx, card_id, false)?;
        }
        tx.commit().map_err(board_io)
    }

    /// Persist admission before inference. A lost or ambiguous claim is not
    /// reclaimed, even after a controller restart.
    pub(crate) fn claim_auto_triage(&self, source: &Card) -> Result<Option<Claim>, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if source.status != CardStatus::Triage
            || source.recipe.is_some()
            || source.plan.is_some()
            || Self::card_in(&tx, &source.id)? != *source
            || !Self::read_project_configuration(&tx, &source.project_id)?.1.auto_triage_enabled()
            || tx
                .query_row(
                    "SELECT EXISTS (
                       SELECT 1 FROM auto_triage_claims WHERE card_id=?1
                       UNION ALL SELECT 1 FROM auto_triage_children WHERE card_id=?1
                       UNION ALL SELECT 1 FROM card_specs WHERE card_id=?1
                       UNION ALL SELECT 1 FROM attempts WHERE card_id=?1
                       UNION ALL SELECT 1 FROM blocks WHERE card_id=?1 AND active
                       UNION ALL SELECT 1 FROM delegated_assignments WHERE card_id=?1 OR parent_id=?1
                     )",
                    [&source.id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(board_io)?
        {
            return Ok(None);
        }

        let token = Uuid::new_v4().to_string();
        let announced = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE card_id=?1 AND kind='auto_triage.claimed')",
                [&source.id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?;
        if !announced {
            Self::event(
                &tx,
                &source.id,
                "auto_triage.claimed",
                "Automatic triage claimed this card. If no result arrives, specify it manually.",
            )?;
        }
        let fence: i64 = tx
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                row.get(0)
            })
            .map_err(board_io)?;
        tx.execute(
            "INSERT INTO auto_triage_claims (card_id, project_id, token, fence)
             VALUES (?1, ?2, ?3, ?4)",
            params![source.id, source.project_id, token, fence],
        )
        .map_err(board_io)?;
        tx.commit().map_err(board_io)?;
        Ok(Some(Claim {
            card: source.clone(),
            token,
            request_permission_taken: AtomicBool::new(false),
        }))
    }

    /// Read one Board snapshot, without retaining a lock during model I/O.
    pub(crate) fn auto_triage_claim_is_current(
        &self,
        claim: &Claim,
        expected: &crate::sandbox::ProjectSettings,
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(board_io)?;
        let source = claim.card();
        let fence: Option<i64> = tx
            .query_row(
                "SELECT fence FROM auto_triage_claims
                 WHERE card_id=?1 AND project_id=?2 AND token=?3 AND NOT invalidated
                   AND result IS NULL",
                params![source.id, source.project_id, claim.token],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let Some(fence) = fence else {
            return Ok(false);
        };
        Ok(expected.auto_triage_enabled()
            && Self::read_project_configuration(&tx, &source.project_id)?.1 == *expected
            && unchanged_source(&tx, source, fence)?)
    }

    /// Call only if no provider request started. An old token cannot clear a
    /// new claim, a final result, or a claim invalidated by project changes.
    pub(crate) fn defer_auto_triage(&self, claim: &Claim) -> Result<bool, BoardError> {
        // Deferral and request admission compete for the same one-use token.
        if !claim.take_request_permission() {
            return Ok(false);
        }
        self.lock()?
            .execute(
                "DELETE FROM auto_triage_claims WHERE card_id=?1 AND project_id=?2 AND token=?3
                 AND result IS NULL AND NOT invalidated",
                params![claim.card.id, claim.card.project_id, claim.token],
            )
            .map(|changed| changed != 0)
            .map_err(board_io)
    }

    /// Release a claim after its request was admitted. Call only when the
    /// transport proved that no byte reached the provider.
    pub(crate) fn release_unsent_auto_triage(&self, claim: &Claim) -> Result<bool, BoardError> {
        self.lock()?
            .execute(
                "DELETE FROM auto_triage_claims WHERE card_id=?1 AND project_id=?2 AND token=?3
                 AND result IS NULL AND NOT invalidated",
                params![claim.card.id, claim.card.project_id, claim.token],
            )
            .map(|changed| changed != 0)
            .map_err(board_io)
    }

    pub(crate) fn apply_auto_triage(
        &self,
        claim: &Claim,
        decision: &Decision,
    ) -> Result<ApplyResult, BoardError> {
        self.finish_auto_triage(claim, Ok(decision))
    }

    pub(crate) fn fail_auto_triage(
        &self,
        claim: &Claim,
        failure: Failure,
    ) -> Result<ApplyResult, BoardError> {
        self.finish_auto_triage(claim, Err(failure))
    }

    /// Fail each claim that has no result. Only call this while no thread or
    /// process can still hold a claim. Returns the cards that need the
    /// operator.
    pub(crate) fn settle_orphaned_triage_claims(&self) -> Result<Vec<Card>, BoardError> {
        let claims: Vec<(String, String)> = {
            let conn = self.lock()?;
            let mut stmt = conn
                .prepare("SELECT card_id, token FROM auto_triage_claims WHERE result IS NULL")
                .map_err(board_io)?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(board_io)?;
            rows.collect::<Result<_, _>>().map_err(board_io)?
        };
        let mut cards = Vec::new();
        for (id, token) in claims {
            let settled = self.card(&id).and_then(|card| {
                let claim = Claim {
                    card,
                    token,
                    request_permission_taken: AtomicBool::new(true),
                };
                self.fail_auto_triage(&claim, Failure::ControllerStopped)?;
                Ok(claim.card)
            });
            match settled {
                Ok(card) if card.status == CardStatus::Triage => cards.push(card),
                Ok(_) => {}
                Err(error) => eprintln!("Could not settle automatic triage of {id}: {error}"),
            }
        }
        Ok(cards)
    }

    fn finish_auto_triage(
        &self,
        claim: &Claim,
        decision: Result<&Decision, Failure>,
    ) -> Result<ApplyResult, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let source = &claim.card;
        let row: Option<(i64, bool, Option<String>)> = tx
            .query_row(
                "SELECT fence, invalidated, result FROM auto_triage_claims
                 WHERE card_id=?1 AND project_id=?2 AND token=?3",
                params![source.id, source.project_id, claim.token],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(board_io)?;
        let Some((fence, invalidated, prior)) = row else {
            return Ok(ApplyResult::Stale);
        };
        if let Some(prior) = prior {
            return review::decode(&prior);
        }
        if let Ok(decision) = decision {
            decision
                .validate()
                .map_err(|error| BoardError::PlanConflict(error.into()))?;
        }
        // A stopped controller changes no card, so a later edit of the source
        // cannot make this record stale.
        let stale = !matches!(decision, Err(Failure::ControllerStopped))
            && (invalidated
                || !unchanged_source(&tx, source, fence)?
                || !Self::read_project_configuration(&tx, &source.project_id)?
                    .1
                    .auto_triage_enabled());
        let (output, kind, detail) = if stale {
            (
                ApplyResult::Stale,
                "auto_triage.stale",
                "Automatic triage ignored a result because the source card or project changed. Specify the card manually if it is still in triage."
                    .into(),
            )
        } else {
            match decision {
                Ok(Decision::Single { specification }) => {
                    record_spec(
                        &tx,
                        &source.id,
                        &specification.goal,
                        &specification.approach,
                        &specification.acceptance_checks,
                    )?;
                    Self::move_card(
                        &tx,
                        &mut source.clone(),
                        CardStatus::Todo,
                        "card.specified",
                        "Automatic triage",
                    )?;
                    (
                        ApplyResult::Single {
                            card_id: source.id.clone(),
                        },
                        "auto_triage.single",
                        "Automatic triage specified this card as one Todo.".into(),
                    )
                }
                Ok(Decision::Split {
                    specification,
                    children,
                }) => {
                    record_spec(
                        &tx,
                        &source.id,
                        &specification.goal,
                        &specification.approach,
                        &specification.acceptance_checks,
                    )?;
                    let card_ids = insert_children(&tx, source, children)?;
                    let detail = serde_json::json!({ "card_ids": card_ids }).to_string();
                    (ApplyResult::Split { card_ids }, "auto_triage.split", detail)
                }
                Ok(Decision::Clarification { reason }) => (
                    ApplyResult::Clarification,
                    "auto_triage.clarification",
                    format!(
                        "Clarify and specify this card manually: {}",
                        crate::traces::TraceStore::redact(reason)
                    ),
                ),
                Err(failure) => (ApplyResult::Failed, "auto_triage.failed", failure.detail()),
            }
        };
        let json =
            serde_json::to_string(&output).map_err(|err| BoardError::Corrupt(err.to_string()))?;
        tx.execute(
            "UPDATE auto_triage_claims SET result=?2 WHERE card_id=?1",
            params![source.id, json],
        )
        .map_err(board_io)?;
        Self::event(&tx, &source.id, kind, &detail)?;
        tx.commit().map_err(board_io)?;
        Ok(output)
    }

    pub(crate) fn auto_triage_provenance(
        &self,
        project_id: &str,
        card_id: &str,
    ) -> Result<Option<Provenance>, BoardError> {
        provenance(&*self.lock()?, project_id, card_id)
    }

    pub(crate) fn autonomous_admission_in(
        conn: &Connection,
        project_id: &str,
        card_id: &str,
        expected: &crate::sandbox::ProjectSettings,
    ) -> Result<bool, BoardError> {
        Ok(expected.auto_triage
            && Self::read_project_configuration(conn, project_id)?.1 == *expected
            && actionable(conn, project_id, card_id)?)
    }

    pub(crate) fn awaits_autonomous_dispatch(
        &self,
        project_id: &str,
        card_id: &str,
    ) -> Result<bool, BoardError> {
        Self::awaits_autonomous_dispatch_in(&*self.lock()?, project_id, card_id)
    }

    pub(crate) fn awaits_autonomous_dispatch_in(
        db: &Connection,
        project_id: &str,
        card_id: &str,
    ) -> Result<bool, BoardError> {
        if !Self::read_project_configuration(db, project_id)?
            .1
            .auto_triage
            || !actionable(db, project_id, card_id)?
        {
            return Ok(false);
        }
        // A human returning a reviewed attempt for changes has authorized
        // the ordinary follow-up path. A model rejection does not emit this
        // event and must still reserve its exact predecessor from Review.
        let human_follow_up = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events
               WHERE card_id=?1 AND kind='review.changes_requested'
                 AND seq > COALESCE((SELECT MAX(seq) FROM events
                     WHERE card_id=?1 AND kind='card.review'), 0))",
                [card_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?;
        Ok(!human_follow_up)
    }

    pub(crate) fn record_auto_dispatch_failure(
        &self,
        card_id: &str,
        claimed: bool,
        reason: &str,
    ) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let event = if claimed {
            "auto_dispatch.worker_interrupted"
        } else {
            "auto_dispatch.preflight_failed"
        };
        let already_recorded = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events
               WHERE card_id=?1 AND kind=?2 AND detail=?3
                 AND seq > COALESCE((SELECT MAX(seq) FROM events
                     WHERE card_id=?1 AND kind='attempt.reserved'), 0))",
                params![card_id, event, reason],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?;
        if !already_recorded {
            Self::event(&tx, card_id, event, reason)?;
        }
        tx.commit().map_err(board_io)?;
        Ok(!already_recorded)
    }

    /// Returns the model-proposed goal and approach, not a verified result.
    pub(crate) fn auto_triage_spec(
        &self,
        card_id: &str,
    ) -> Result<Option<(String, String)>, BoardError> {
        self.lock()?
            .query_row(
                "SELECT goal, approach FROM card_specs WHERE card_id=?1 AND (
                     EXISTS(SELECT 1 FROM auto_triage_children WHERE card_id=?1)
                     OR EXISTS(SELECT 1 FROM auto_triage_claims WHERE card_id=?1
                               AND json_extract(result,'$.kind') IN ('single','split'))
                 )",
                [card_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(board_io)
    }

    pub(crate) fn promote_auto_triaged_if_clear(
        &self,
        project_id: &str,
        card_id: &str,
        expected: &crate::sandbox::ProjectSettings,
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if !Self::autonomous_admission_in(&tx, project_id, card_id, expected)? {
            return Ok(false);
        }
        let mut card = Self::card_in(&tx, card_id)?;
        let promoted = Self::promote_if_clear(&tx, &mut card)?;
        tx.commit().map_err(board_io)?;
        Ok(promoted)
    }

    pub(crate) fn settle_auto_triage_trackers(&self, project_id: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        settle_trackers_in(&tx, project_id)?;
        tx.commit().map_err(board_io)
    }
}

fn actionable(conn: &Connection, project_id: &str, card_id: &str) -> Result<bool, BoardError> {
    Ok(matches!(
        provenance(conn, project_id, card_id)?,
        Some(Provenance::Single | Provenance::Child { .. })
    ))
}

fn unchanged_source(conn: &Connection, source: &Card, fence: i64) -> Result<bool, BoardError> {
    Ok(Board::card_in(conn, &source.id)? == *source
        && !conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE seq>?1 AND card_id=?2
                 AND kind!='card.inspected')",
                params![fence, source.id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?)
}

pub(super) fn settle_trackers_in(conn: &Connection, project_id: &str) -> Result<(), BoardError> {
    let ids = {
        let mut stmt = conn
            .prepare(
                "SELECT a.card_id FROM auto_triage_claims a JOIN cards c ON c.id=a.card_id
                 WHERE a.project_id=?1 AND c.project_id=?1 AND c.status='triage'
                   AND json_extract(a.result,'$.kind')='split'
                   AND EXISTS (SELECT 1 FROM auto_triage_children WHERE source_id=c.id)
                   AND NOT EXISTS (
                       SELECT 1 FROM auto_triage_children x
                       LEFT JOIN cards child ON child.id=x.card_id
                       LEFT JOIN card_handoffs handoff ON handoff.card_id=x.card_id
                       WHERE x.source_id=c.id AND (child.id IS NULL OR child.project_id!=?1
                           OR child.status NOT IN ('done','archived') OR handoff.card_id IS NULL)
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM deps LEFT JOIN cards parent ON parent.id=deps.dep_id
                       WHERE deps.card_id=c.id AND (parent.id IS NULL OR parent.project_id!=?1
                           OR parent.status NOT IN ('done','archived'))
                   )
                 ORDER BY c.created_at, c.id",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([project_id], |row| row.get::<_, String>(0))
            .map_err(board_io)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(board_io)?
    };
    for id in ids {
        let mut card = Board::card_in(conn, &id)?;
        match Board::check_completion_contract(conn, &id, &[]) {
            Ok(()) => {
                Board::complete_in(conn, &mut card, "All split child cards completed.", "{}")?
            }
            Err(BoardError::MissingCompletionChecks(_)) => {
                let already_visible = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM events WHERE card_id=?1
                         AND kind='auto_triage.tracker_needs_input')",
                        [&id],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(board_io)?;
                if !already_visible {
                    Board::event(
                        conn,
                        &id,
                        "auto_triage.tracker_needs_input",
                        "All split children completed, but the tracker has its own completion checks. Review the tracker before clearing its completion contract.",
                    )?;
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn record_spec(
    conn: &Connection,
    card_id: &str,
    goal: &str,
    approach: &str,
    checks: &[String],
) -> Result<(), BoardError> {
    let mut fields = agent_writes::fields(conn, card_id)?;
    for check in checks {
        if !fields.acceptance_checks.contains(check) {
            fields.acceptance_checks.push(check.clone());
        }
    }
    agent_writes::save_fields(conn, card_id, &fields)?;
    conn.execute(
        "INSERT INTO card_specs (card_id, goal, approach, acceptance) VALUES (?1,?2,?3,?4)",
        params![card_id, goal, approach, checks.join("\n")],
    )
    .map_err(board_io)?;
    Ok(())
}

fn insert_children(
    conn: &Connection,
    source: &Card,
    children: &[Child],
) -> Result<Vec<String>, BoardError> {
    let mut ids: Vec<String> = Vec::with_capacity(children.len());
    for (index, child) in children.iter().enumerate() {
        let dependencies = source
            .dependencies
            .iter()
            .map(String::as_str)
            .chain(
                child
                    .depends_on
                    .iter()
                    .map(|position| ids[position - 1].as_str()),
            )
            .collect::<Vec<_>>();
        let mut card = Board::insert_card_in(
            conn,
            None,
            None,
            &source.project_id,
            &child.title,
            &child.goal,
            source.priority,
            &dependencies,
            CardStatus::Todo,
            &child.title,
        )?;
        if card.owner_profile != source.owner_profile {
            card.owner_profile.clone_from(&source.owner_profile);
            Board::save(conn, &card)?;
        }
        record_spec(conn, &card.id, &child.goal, "", &child.acceptance_checks)?;
        conn.execute(
            "INSERT INTO auto_triage_children (card_id, source_id, position) VALUES (?1,?2,?3)",
            params![card.id, source.id, (index + 1) as i64],
        )
        .map_err(board_io)?;
        Board::event(conn, &card.id, "auto_triage.child", &source.id)?;
        ids.push(card.id);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auto_triage::decision::Decision;
    use crate::dispatch::{Decision as DispatchDecision, Dispatcher, WaitReason};
    use crate::sandbox::ProjectSettings;
    use std::sync::Arc;

    fn set_enabled(board: &Board, project: &str, enabled: bool) {
        board
            .set_project_settings(
                project,
                &ProjectSettings {
                    auto_triage: enabled,
                    auto_dispatch: false,
                    ..ProjectSettings::default()
                },
            )
            .unwrap();
    }

    fn setup() -> (Arc<Board>, String, Card) {
        let board = Arc::new(Board::open_in_memory().unwrap());
        let project = board.create_project("Work").unwrap().id;
        set_enabled(&board, &project, true);
        let source = board
            .create_triage_card(&project, "Source", "Original request", 2)
            .unwrap();
        (board, project, source)
    }

    fn single() -> Decision {
        Decision::parse(
            r#"{"kind":"single","specification":{"goal":"Fix the defect","approach":"Keep the API stable","acceptance_checks":["The regression test passes"]}}"#,
        )
        .unwrap()
    }

    fn split() -> Decision {
        Decision::parse(
            r#"{"kind":"split","specification":{"goal":"Apply both fixes","approach":"Start with the fixture","acceptance_checks":["Both regressions pass"]},"children":[{"title":"Fixture","goal":"Add a fixture","acceptance_checks":["Fixture loads"]},{"title":"Fix","goal":"Fix the defect","acceptance_checks":["Regression passes"],"depends_on":[1]}]}"#,
        )
        .unwrap()
    }

    fn dispatches(decisions: &[DispatchDecision], id: &str) -> bool {
        decisions.iter().any(
            |decision| matches!(decision, DispatchDecision::Reserved { card_id, .. } if card_id == id),
        )
    }

    #[test]
    fn only_enabled_unchanged_triage_can_be_claimed_once_across_handles() {
        let path = Board::scratch_db("auto-triage-claim");
        let board = Board::open(&path).unwrap();
        let project = board.create_project("Work").unwrap();
        let source = board
            .create_triage_card(&project.id, "Source", "Original request", 2)
            .unwrap();
        set_enabled(&board, &project.id, false);
        assert!(board.claim_auto_triage(&source).unwrap().is_none());
        set_enabled(&board, &project.id, true);
        let prerequisite = board
            .create_card(&project.id, "Prerequisite", "", 1, &[])
            .unwrap();
        board.add_dependency(&source.id, &prerequisite.id).unwrap();
        assert!(board.claim_auto_triage(&source).unwrap().is_none());

        let current = board.card(&source.id).unwrap();
        let claim = board.claim_auto_triage(&current).unwrap().unwrap();
        assert_eq!(claim.card(), &current);
        drop(board);
        let reopened = Board::open(&path).unwrap();
        assert!(reopened.claim_auto_triage(&current).unwrap().is_none());
        assert_eq!(reopened.card(&source.id).unwrap(), current);
        assert_eq!(
            reopened
                .events(&source.id)
                .unwrap()
                .iter()
                .filter(|event| event.kind == "auto_triage.claimed")
                .count(),
            1
        );
    }

    #[test]
    fn dispatch_does_not_triage_a_recurrent_failure_with_released_attempts() {
        let board = Arc::new(Board::open_in_memory().unwrap());
        let project = board.create_project("Work").unwrap().id;
        board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    auto_triage: false,
                    auto_dispatch: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let source = board
            .create_card(&project, "Work item", "", 0, &[])
            .unwrap();
        board.ready(&source.id).unwrap();
        let dispatcher = Dispatcher::new(board.clone(), 1);
        for expected in [CardStatus::Blocked, CardStatus::Triage] {
            let attempt = dispatcher.dispatch(&project).unwrap().pop().unwrap();
            assert_eq!(
                board
                    .finish_card_run(&attempt.id, "Unavailable", Some("Unavailable"), None)
                    .unwrap(),
                expected
            );
            if expected == CardStatus::Blocked {
                board.unblock_card(&source.id).unwrap();
            }
        }
        let events = board.events(&source.id).unwrap();
        assert_eq!(events.last().unwrap().kind, "block.recurrence_triage");
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "attempt.released")
                .count(),
            2
        );
        let current = board.card(&source.id).unwrap();
        assert!(board.claim_auto_triage(&current).unwrap().is_none());
        assert_eq!(board.events(&source.id).unwrap(), events);
    }

    #[test]
    fn single_preserves_source_and_replays_without_writes() {
        let (board, project, source) = setup();
        let claim = board.claim_auto_triage(&source).unwrap().unwrap();
        let expected = ApplyResult::Single {
            card_id: source.id.clone(),
        };
        assert_eq!(
            board.apply_auto_triage(&claim, &single()).unwrap(),
            expected
        );
        assert_eq!(
            board.card(&source.id).unwrap(),
            Card {
                status: CardStatus::Todo,
                ..source.clone()
            }
        );
        assert_eq!(
            board.auto_triage_spec(&source.id).unwrap(),
            Some(("Fix the defect".into(), "Keep the API stable".into()))
        );
        assert_eq!(
            board
                .agent_card_fields(&source.id)
                .unwrap()
                .acceptance_checks,
            ["The regression test passes"]
        );
        assert_eq!(
            board.auto_triage_provenance(&project, &source.id).unwrap(),
            Some(Provenance::Single)
        );
        let events = board.events(&source.id).unwrap();
        assert_eq!(board.apply_auto_triage(&claim, &split()).unwrap(), expected);
        assert_eq!(board.events(&source.id).unwrap(), events);
        assert_eq!(board.cards(&project).unwrap().len(), 1);
        let expected_settings = board.project_settings(&project).unwrap();
        assert!(board
            .promote_auto_triaged_if_clear(&project, &source.id, &expected_settings)
            .unwrap());
        assert!(dispatches(
            &Dispatcher::new(board.clone(), 8)
                .plan_for(&project, Some(&source.id), true)
                .unwrap(),
            &source.id
        ));
    }

    #[test]
    fn split_children_have_structural_links_and_real_dependency_gates() {
        let (board, project, source) = setup();
        let other = board.create_project("Unrelated").unwrap();
        let other_card = board
            .create_triage_card(&other.id, "Elsewhere", "", 0)
            .unwrap();
        let prerequisite = board
            .create_card(&project, "Prerequisite", "", 1, &[])
            .unwrap();
        board.add_dependency(&source.id, &prerequisite.id).unwrap();
        let dependent = board
            .create_triage_card(&project, "Must wait for source", "", 1)
            .unwrap();
        board.add_dependency(&dependent.id, &source.id).unwrap();
        board.specify_card(&dependent.id, "wait", "", "").unwrap();
        let source = board.card(&source.id).unwrap();
        let claim = board.claim_auto_triage(&source).unwrap().unwrap();
        let result = board.apply_auto_triage(&claim, &split()).unwrap();
        let ApplyResult::Split { card_ids } = &result else {
            panic!("expected split");
        };
        let [first, second] = card_ids.as_slice() else {
            panic!("expected two children");
        };
        assert_eq!(board.apply_auto_triage(&claim, &split()).unwrap(), result);
        assert_eq!(board.cards(&project).unwrap().len(), 5);
        assert_eq!(board.cards(&other.id).unwrap(), [other_card]);
        assert_eq!(board.card(&source.id).unwrap(), source);
        assert!(board.claim_auto_triage(&source).unwrap().is_none());
        assert!(board.specify_card(&source.id, "duplicate", "", "").is_err());
        assert!(board
            .force_block(&source.id, super::super::BlockKind::NeedsInput, "reopen")
            .is_err());
        assert!(board.archive(&source.id).is_err());
        for (id, name) in [(&source.id, "tracker"), (first, "child"), (second, "child")] {
            let card = board.card(id).unwrap();
            let moves = board.card_moves(&card).unwrap();
            assert!(!moves.allowed_moves.contains(&CardStatus::Canceled));
            assert!(!moves.allowed_moves.contains(&CardStatus::Archived));
            let agent = board.inspect_for_agent(&project, id).unwrap();
            assert!(!agent["allowed_moves"]
                .as_array()
                .unwrap()
                .iter()
                .any(|move_to| { move_to == "canceled" || move_to == "archived" }));
            for result in [board.cancel(id), board.archive(id)] {
                let error = result.unwrap_err().to_string();
                assert!(
                    error.contains(&source.id) && error.contains(name) && error.contains("handoff"),
                    "{error}"
                );
                assert_eq!(board.card(id).unwrap(), card);
                assert_eq!(board.card(&dependent.id).unwrap().status, CardStatus::Todo);
            }
        }
        assert!(board
            .delegate_batch("duplicate", &source.id, Vec::new(), false)
            .is_err());
        assert!(matches!(
            board.add_dependency(first, &source.id),
            Err(BoardError::Cycle(_))
        ));
        assert!(!board
            .card_moves(&source)
            .unwrap()
            .allowed_actions
            .contains(&"specify"));
        assert_eq!(
            board.card(first).unwrap().dependencies,
            [prerequisite.id.clone()]
        );
        assert_eq!(
            board.card(second).unwrap().dependencies,
            [prerequisite.id.clone(), first.clone()]
        );
        // The inherited dependency is a Board gate, not a same-split Git
        // prerequisite. The second child has an exact sibling to prove.
        assert!(board.split_prerequisites(first).unwrap().is_empty());
        let missing_evidence = SplitPrerequisite {
            card_id: first.clone(),
            attempt_id: None,
            revision: None,
            base: None,
        };
        assert_eq!(
            board.split_prerequisites(second).unwrap(),
            [missing_evidence]
        );
        assert_eq!(
            board.auto_triage_provenance(&project, second).unwrap(),
            Some(Provenance::Child {
                source_id: source.id.clone()
            })
        );
        assert_eq!(
            board.auto_triage_provenance(&other.id, second).unwrap(),
            None
        );
        assert_eq!(
            board.auto_triage_provenance(&project, &source.id).unwrap(),
            Some(Provenance::Tracker)
        );
        let dispatcher = Dispatcher::new(board.clone(), 8);
        let before = dispatcher.plan(&project).unwrap();
        assert!(before.contains(&DispatchDecision::Waiting {
            card_id: source.id.clone(),
            reason: WaitReason::NotReady(CardStatus::Triage),
        }));
        assert!(!dispatches(&before, first));
        assert!(!dispatches(&before, second));
        assert!(!dispatches(&before, &dependent.id));
        let expected_settings = board.project_settings(&project).unwrap();
        assert!(!board
            .promote_auto_triaged_if_clear(&project, first, &expected_settings)
            .unwrap());
        finish(&board, &prerequisite.id);
        let after_prerequisite = dispatcher.plan_for(&project, Some(first), true).unwrap();
        assert!(dispatches(&after_prerequisite, first));
        assert!(!dispatches(
            &dispatcher.plan_for(&project, Some(second), true).unwrap(),
            second
        ));
        assert!(!dispatches(
            &dispatcher.plan(&project).unwrap(),
            &dependent.id
        ));
        finish(&board, first);
        board.archive(first).unwrap();
        let archived = board.split_prerequisites(second).unwrap();
        assert_eq!(archived[0].card_id, *first);
        assert!(archived[0].revision.is_none());
        assert!(dispatches(
            &dispatcher.plan_for(&project, Some(second), true).unwrap(),
            second
        ));
        board
            .set_completion_contract(&source.id, &["manual validation"])
            .unwrap();
        finish(&board, second);
        assert!(!dispatches(
            &dispatcher.plan(&project).unwrap(),
            &dependent.id
        ));
        assert_eq!(board.card(&source.id).unwrap().status, CardStatus::Triage);
        assert!(
            board.archive(&source.id).is_err(),
            "the tracker's own completion checks still gate its dependents"
        );
        board.set_completion_contract(&source.id, &[]).unwrap();
        assert!(dispatches(
            &dispatcher.plan(&project).unwrap(),
            &dependent.id
        ));
        assert_eq!(board.card(&source.id).unwrap().status, CardStatus::Done);
        assert!(!dispatches(&dispatcher.plan(&project).unwrap(), &source.id));
        assert_eq!(
            board.archive(&source.id).unwrap().status,
            CardStatus::Archived
        );
    }

    fn finish(board: &Board, id: &str) {
        if board.card(id).unwrap().status == CardStatus::Draft {
            board.ready(id).unwrap();
        }
        board.mark_running(id).unwrap();
        board.complete_card(id, "Complete", "{}").unwrap();
    }

    #[test]
    fn split_prerequisites_read_secondary_published_evidence() {
        let board = Arc::new(Board::open_in_memory().unwrap());
        let project = board.create_project("Work").unwrap();
        let source = board
            .create_card(&project.id, "Source", "", 1, &[])
            .unwrap();
        let prereq = board
            .create_card(&project.id, "Prerequisite", "", 1, &[])
            .unwrap();
        let dependent = board
            .create_card(&project.id, "Dependent", "", 1, &[])
            .unwrap();
        let revision = "a".repeat(40);
        let base = "b".repeat(40);
        let db = board.lock().unwrap();
        db.execute(
            "INSERT INTO auto_triage_children VALUES (?1, ?2, 1), (?3, ?2, 2)",
            params![dependent.id, source.id, prereq.id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO deps VALUES (?1, ?2)",
            params![dependent.id, prereq.id],
        )
        .unwrap();
        db.execute(
            "UPDATE cards SET status='done' WHERE id=?1",
            [prereq.id.clone()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO attempts VALUES ('att-secondary', ?1, 'finished', '{}')",
            [prereq.id.clone()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO review_candidates VALUES ('att-secondary', '{}', ?1, ?2)",
            params![
                revision,
                serde_json::json!({"regression": "passed", "base_revision": base}).to_string()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO card_handoffs VALUES (?1, 'Published to the secondary', ?2, '2026-01-01T00:00:00Z')",
            params![
                prereq.id,
                serde_json::json!({
                    "checks_passed": ["regression", "base"],
                    "publication": {
                        "state": "secondary_published",
                        "attempt_id": "att-secondary",
                        "candidate_revision": revision,
                        "base_revision": base
                    }
                })
                .to_string()
            ],
        )
        .unwrap();
        drop(db);
        // The exact verified commit is readable evidence: the dependent is gated
        // by the local integration proof, not left waiting on missing evidence.
        assert_eq!(
            board.split_prerequisites(&dependent.id).unwrap(),
            [SplitPrerequisite {
                card_id: prereq.id.clone(),
                attempt_id: Some("att-secondary".into()),
                revision: Some(revision),
                base: Some(base),
            }]
        );
    }

    #[test]
    fn forge_requeued_split_child_cannot_close_with_an_old_handoff() {
        use crate::forge::ForgeKind;
        use crate::forge_feed::{Activity, EventKind, Item};
        use crate::forge_store::ForgeLinkKind;

        let (board, project, source) = setup();
        let mut plan = split();
        let Decision::Split { children, .. } = &mut plan else {
            unreachable!();
        };
        children[1].depends_on.clear();
        let claim = board.claim_auto_triage(&source).unwrap().unwrap();
        let ApplyResult::Split { card_ids } = board.apply_auto_triage(&claim, &plan).unwrap()
        else {
            panic!("expected split");
        };
        let [first, second] = card_ids.as_slice() else {
            panic!("expected two children");
        };
        let dependent = board
            .create_triage_card(&project, "Wait for tracker", "", 0)
            .unwrap();
        board.add_dependency(&dependent.id, &source.id).unwrap();
        board.specify_card(&dependent.id, "wait", "", "").unwrap();
        board.promote_ready(&project).unwrap();
        finish(&board, first);
        let dependency = board
            .create_card(&project, "Wait for rework", "", 0, &[])
            .unwrap();
        board.add_dependency(first, &dependency.id).unwrap();
        let url = "https://github.com/example/repo/pull/1";
        let feedback = Activity {
            id: "changes-requested".into(),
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
            .forge_rework(first, &feedback, "> Please revise.")
            .unwrap());
        let requeued = board.card(first).unwrap();
        assert_eq!(requeued.status, CardStatus::Todo);
        for result in [board.archive(first), board.cancel(first)] {
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains(&source.id) && error.contains("handoff"),
                "{error}"
            );
        }
        finish(&board, second);
        board.promote_ready(&project).unwrap();
        assert_eq!(board.card(&source.id).unwrap().status, CardStatus::Triage);
        assert_eq!(board.card(&dependent.id).unwrap().status, CardStatus::Todo);
        finish(&board, &dependency.id);
        // Completion keeps one handoff per card; drop the old one so the
        // reworked child can hand off again.
        board
            .lock()
            .unwrap()
            .execute("DELETE FROM card_handoffs WHERE card_id=?1", [first])
            .unwrap();
        finish(&board, first);
        board.promote_ready(&project).unwrap();
        assert_eq!(board.card(&source.id).unwrap().status, CardStatus::Done);
        assert_eq!(board.card(&dependent.id).unwrap().status, CardStatus::Ready);
    }

    #[test]
    fn manual_move_or_project_policy_change_fences_old_plan() {
        let (board, project, source) = setup();
        let claim = board.claim_auto_triage(&source).unwrap().unwrap();
        let manual = board
            .specify_card(&source.id, "Manual spec", "", "")
            .unwrap();
        assert_eq!(
            board.apply_auto_triage(&claim, &split()).unwrap(),
            ApplyResult::Stale
        );
        assert_eq!(board.card(&source.id).unwrap(), manual);
        assert_eq!(
            board.auto_triage_provenance(&project, &source.id).unwrap(),
            None
        );

        let pending = board
            .create_triage_card(&project, "Pending", "", 0)
            .unwrap();
        let claim = board.claim_auto_triage(&pending).unwrap().unwrap();
        set_enabled(&board, &project, false);
        set_enabled(&board, &project, true);
        assert_eq!(
            board.apply_auto_triage(&claim, &split()).unwrap(),
            ApplyResult::Stale
        );
        assert_eq!(board.card(&pending.id).unwrap(), pending);
        assert!(board.claim_auto_triage(&pending).unwrap().is_none());
        assert_eq!(board.cards(&project).unwrap().len(), 2);
    }

    #[test]
    fn malformed_input_does_not_write_and_failure_and_clarification_need_an_operator() {
        let (board, project, source) = setup();
        let claim = board.claim_auto_triage(&source).unwrap().unwrap();
        let mut malformed = split();
        let Decision::Split { children, .. } = &mut malformed else {
            unreachable!();
        };
        children[0].depends_on = vec![2];
        let events = board.events(&source.id).unwrap();
        assert!(board.apply_auto_triage(&claim, &malformed).is_err());
        assert_eq!(board.events(&source.id).unwrap(), events);
        assert_eq!(board.cards(&project).unwrap(), [source.clone()]);
        assert_eq!(
            board
                .fail_auto_triage(
                    &claim,
                    Failure::InvalidDecision("Invalid triage decision JSON.")
                )
                .unwrap(),
            ApplyResult::Failed
        );
        assert_eq!(
            board.apply_auto_triage(&claim, &single()).unwrap(),
            ApplyResult::Failed
        );
        assert!(board
            .events(&source.id)
            .unwrap()
            .iter()
            .any(|event| event.kind == "auto_triage.failed" && event.detail.contains("manually")));
        assert!(board.claim_auto_triage(&source).unwrap().is_none());
        assert!(board.specify_card(&source.id, "Manual", "", "").is_ok());

        let question = board
            .create_triage_card(&project, "Question", "", 0)
            .unwrap();
        let claim = board.claim_auto_triage(&question).unwrap().unwrap();
        let decision = Decision::Clarification {
            reason: "Which API version?".into(),
        };
        assert_eq!(
            board.apply_auto_triage(&claim, &decision).unwrap(),
            ApplyResult::Clarification
        );
        assert!(board
            .events(&question.id)
            .unwrap()
            .iter()
            .any(|event| event.detail.contains("Which API version?")));
        assert_eq!(board.card(&question.id).unwrap(), question);
        assert!(board.specify_card(&question.id, "Use v2", "", "").is_ok());
        assert_eq!(board.cards(&project).unwrap().len(), 2);
    }

    #[test]
    fn pre_request_deferral_does_not_reuse_or_clear_an_old_claim_token() {
        let (board, _, source) = setup();
        let claim = board.claim_auto_triage(&source).unwrap().unwrap();
        assert!(board.defer_auto_triage(&claim).unwrap());
        let replacement = board.claim_auto_triage(&source).unwrap().unwrap();
        assert_eq!(
            board
                .events(&source.id)
                .unwrap()
                .iter()
                .filter(|event| event.kind == "auto_triage.claimed")
                .count(),
            1
        );
        assert!(!board.defer_auto_triage(&claim).unwrap());
        assert_eq!(
            board.apply_auto_triage(&claim, &split()).unwrap(),
            ApplyResult::Stale
        );
        assert!(matches!(
            board.apply_auto_triage(&replacement, &single()).unwrap(),
            ApplyResult::Single { .. }
        ));
        assert!(!board.defer_auto_triage(&replacement).unwrap());
    }

    #[test]
    fn archiving_a_canceled_child_does_not_complete_the_tracker() {
        let (board, project, source) = setup();
        let claim = board.claim_auto_triage(&source).unwrap().unwrap();
        let ApplyResult::Split { card_ids } = board.apply_auto_triage(&claim, &split()).unwrap()
        else {
            panic!("expected split");
        };
        board.promote_ready(&project).unwrap();
        board.cancel(&card_ids[0]).unwrap();
        board.archive(&card_ids[0]).unwrap();
        finish(&board, &card_ids[1]);
        board.settle_auto_triage_trackers(&project).unwrap();
        assert_eq!(board.card(&source.id).unwrap().status, CardStatus::Triage);
    }
}
