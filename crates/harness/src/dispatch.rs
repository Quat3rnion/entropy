//! Deterministic dispatch: Ready authorizes work, finished dependencies and
//! free capacity make a card eligible. Highest priority wins, oldest Ready
//! card wins a tie, and one attempt is reserved atomically per dispatch.

use crate::board::{Attempt, Board, BoardError, Card, CardStatus};
use crate::lifecycle::Lifecycle;
use chrono::Utc;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    NotReady(CardStatus),
    UnfinishedDependencies(Vec<String>),
    AlreadyRunning,
    CapacityFull { active: usize, capacity: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Reserved { card_id: String, attempt_id: String },
    Waiting { card_id: String, reason: WaitReason },
}

impl Decision {
    pub fn card_id(&self) -> &str {
        match self {
            Self::Reserved { card_id, .. } => card_id,
            Self::Waiting { card_id, .. } => card_id,
        }
    }
}

pub struct Dispatcher {
    pub board: Arc<Board>,
    pub capacity: usize,
}

impl Dispatcher {
    pub fn new(board: Arc<Board>, capacity: usize) -> Self {
        Self { board, capacity }
    }

    /// Promote eligible Todo cards, then preview decisions. A planned
    /// reservation is not a claim until it is written to the board.
    pub fn plan(&self, project_id: &str) -> Result<Vec<Decision>, BoardError> {
        self.board.promote_ready(project_id)?;
        let cards = self.board.cards(project_id)?;
        let active = self.board.active_dispatch_slots(project_id)?;
        let by_id: std::collections::HashMap<&str, &Card> =
            cards.iter().map(|c| (c.id.as_str(), c)).collect();
        let mut reserved = 0usize;
        let mut decisions = Vec::new();

        for card in &cards {
            // Recipes have their own controller runner. The generic
            // dispatcher must not hand the pinned workflow to a worker as prose.
            if card.recipe.is_some() {
                continue;
            }
            if !matches!(card.status, CardStatus::Ready | CardStatus::Todo) {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::NotReady(card.status),
                });
                continue;
            }
            let mut unfinished: Vec<String> = card
                .dependencies
                .iter()
                .filter(|dep| {
                    by_id
                        .get(dep.as_str())
                        .map(|c| !matches!(c.status, CardStatus::Done | CardStatus::Archived))
                        .unwrap_or(true)
                })
                .cloned()
                .collect();
            unfinished.extend(self.board.pending_children(&card.id)?);
            if !unfinished.is_empty() {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::UnfinishedDependencies(unfinished),
                });
                continue;
            }
            if card.status == CardStatus::Todo {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::NotReady(card.status),
                });
                continue;
            }
            if self.board.best_of_active(&card.id)?
                || self
                    .board
                    .attempts(&card.id)?
                    .iter()
                    .any(|attempt| attempt.finished_at.is_none())
            {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::AlreadyRunning,
                });
                continue;
            }
            if active + reserved >= self.capacity {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::CapacityFull {
                        active,
                        capacity: self.capacity,
                    },
                });
                continue;
            }
            reserved += 1;
            decisions.push(Decision::Reserved {
                card_id: card.id.clone(),
                attempt_id: format!("attempt-{}", Uuid::new_v4()),
            });
        }
        Ok(decisions)
    }

    /// Claim eligible cards and store their lifecycle runs in the board DB.
    pub fn dispatch(&self, project_id: &str) -> Result<Vec<Attempt>, BoardError> {
        let decisions = self.plan(project_id)?;
        let mut attempts = Vec::new();
        for decision in decisions {
            if let Decision::Reserved {
                card_id,
                attempt_id,
            } = decision
            {
                if let Some(attempt) =
                    self.claim_in(project_id, &card_id, &attempt_id, None, false, None, false)?
                {
                    attempts.push(attempt);
                }
            }
        }
        Ok(attempts)
    }

    /// Commit one planned reservation with the controller's lifecycle store.
    /// On a lost race, return None without starting a run.
    ///
    /// Use a separate lifecycle DB, or use `dispatch` to write all claim
    /// state into the board DB in one transaction.
    pub fn claim(
        &self,
        project_id: &str,
        card_id: &str,
        attempt_id: &str,
        lifecycle: &Lifecycle,
    ) -> Result<Option<Attempt>, BoardError> {
        self.claim_in(
            project_id,
            card_id,
            attempt_id,
            Some(lifecycle),
            false,
            None,
            false,
        )
    }

    pub(crate) fn claim_card_run(
        &self,
        project_id: &str,
        card_id: &str,
        attempt_id: &str,
        lifecycle: &Lifecycle,
        model_phase: Option<&str>,
    ) -> Result<Option<Attempt>, BoardError> {
        self.claim_in(
            project_id,
            card_id,
            attempt_id,
            Some(lifecycle),
            false,
            model_phase,
            true,
        )
    }

    pub(crate) fn claim_best_of(
        &self,
        project_id: &str,
        card_id: &str,
        attempt_id: &str,
        lifecycle: &Lifecycle,
    ) -> Result<Option<Attempt>, BoardError> {
        self.claim_in(
            project_id,
            card_id,
            attempt_id,
            Some(lifecycle),
            true,
            None,
            false,
        )
    }

    fn claim_in(
        &self,
        project_id: &str,
        card_id: &str,
        attempt_id: &str,
        lifecycle: Option<&Lifecycle>,
        best_of: bool,
        model_phase: Option<&str>,
        card_run: bool,
    ) -> Result<Option<Attempt>, BoardError> {
        let db_error = |e: rusqlite::Error| BoardError::Io(format!("claim attempt: {e}"));
        let mut conn = self.board.conn_for_events()?;
        // Lock the SQLite writer before rechecking eligibility and capacity.
        // A mutex on Dispatcher cannot protect independent board handles.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        use crate::board::best_of as batch;
        if batch::active(&tx, card_id)? != best_of
            || (best_of && !batch::claimable(&tx, card_id, attempt_id)?)
            || batch::active_slots(&tx, project_id)? >= self.capacity
        {
            return Ok(None);
        }
        if !Board::pending_children_in(&tx, card_id)?.is_empty() {
            return Ok(None);
        }
        let payload: Option<String> = tx
            .query_row(
                "SELECT payload FROM cards WHERE id = ?1 AND project_id = ?2
                 AND ((?5 IS NULL AND (status = 'ready' OR (?3 AND status = 'running')))
                   OR (status='blocked' AND EXISTS(
                     SELECT 1 FROM blocks WHERE card_id=?1 AND kind='waiting_on_model' AND reason=?5 AND active)))
                 AND NOT EXISTS (SELECT 1 FROM attempts WHERE id = ?4 OR (card_id = ?1
                                 AND NOT ?3 AND json_extract(payload, '$.finished_at') IS NULL))
                 AND NOT EXISTS (
                     SELECT 1 FROM deps LEFT JOIN cards AS parent ON parent.id = deps.dep_id
                     WHERE deps.card_id = ?1 AND (parent.id IS NULL OR parent.project_id != ?2
                            OR parent.status NOT IN ('done', 'archived'))
                 )",
                params![card_id, project_id, best_of, attempt_id, model_phase],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let mut card: Card =
            serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        card.status = CardStatus::Running;
        let attempt = Attempt {
            id: attempt_id.to_string(),
            card_id: card_id.to_string(),
            reserved_at: Utc::now(),
            finished_at: None,
        };
        if best_of {
            batch::claimed(&tx, attempt_id, attempt.reserved_at)?;
        }
        if let Some(handoff) = model_phase {
            tx.execute(
                "UPDATE blocks SET active=0 WHERE card_id=?1 AND kind='waiting_on_model' AND reason=?2 AND active",
                params![card_id, handoff],
            ).map_err(db_error)?;
        }
        let attempt_payload =
            serde_json::to_string(&attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        let card_payload =
            serde_json::to_string(&card).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        tx.execute(
            "INSERT INTO attempts (id, card_id, status, payload) VALUES (?1, ?2, 'reserved', ?3)",
            params![attempt_id, card_id, attempt_payload],
        )
        .map_err(db_error)?;
        if card_run {
            crate::card_run_lifecycle::start_in(&tx, attempt_id)?;
        }
        tx.execute(
            "UPDATE cards SET status = 'running', payload = ?1 WHERE id = ?2",
            params![card_payload, card_id],
        )
        .map_err(db_error)?;
        for (kind, detail) in [
            ("attempt.reserved", attempt_id),
            ("card.dispatched", "running"),
        ] {
            tx.execute(
                "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
                params![attempt.reserved_at.to_rfc3339(), card_id, kind, detail],
            )
            .map_err(db_error)?;
        }
        let worker = if best_of {
            format!("worker-{attempt_id}")
        } else {
            format!("worker-{card_id}")
        };
        if !card_run {
            let run = if let Some(lifecycle) = lifecycle {
                lifecycle.start(card_id, attempt_id, &worker)
            } else {
                Lifecycle::initialize(&tx)
                    .and_then(|()| Lifecycle::start_in(&tx, card_id, attempt_id, &worker))
            };
            run.map_err(|e| BoardError::Io(e.to_string()))?;
        }
        tx.commit().map_err(db_error)?;
        Ok(Some(attempt))
    }
}
