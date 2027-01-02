//! Deterministic dispatch: Ready authorizes work, finished dependencies and
//! free capacity make a card eligible. Highest priority wins, oldest Ready
//! card wins a tie, and one attempt is reserved atomically per dispatch.

use crate::board::review::{automation::Admission, rework::Snapshot};
use crate::board::run_binding::Pending;
use crate::board::{Attempt, Board, BoardError, Card, CardStatus, DispatchSnapshot};
use crate::card_run_lifecycle::split_base::SplitBase;
use crate::lifecycle::Lifecycle;
use crate::sandbox::ProjectSettings;
use chrono::Utc;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use std::sync::Arc;
use uuid::Uuid;

pub(crate) const AUTONOMOUS_ATTEMPT_EVENT: &str = "attempt.autonomous_dispatched";

enum CardRunOrigin<'a> {
    Assembly,
    Manual {
        unattended: bool,
    },
    Autonomous {
        settings: &'a ProjectSettings,
        binding: &'a Pending,
        continuation: Option<(&'a str, &'a str)>,
        rework: Option<(&'a Admission, &'a Snapshot, &'a crate::sessions::Session)>,
        split_base: Option<&'a SplitBase>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    NotReady(CardStatus),
    UnfinishedDependencies(Vec<String>),
    AlreadyRunning,
    AutonomousDispatch,
    CapacityFull { active: usize, capacity: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Reserved { card_id: String, attempt_id: String },
    Waiting { card_id: String, reason: WaitReason },
}

impl Decision {
    pub(crate) fn candidate(card_id: String) -> Self {
        Self::Reserved {
            card_id,
            attempt_id: format!("attempt-{}", Uuid::new_v4()),
        }
    }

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
        self.plan_for(project_id, None, false)
    }

    /// Read-only decision preview for board reads (audit 1.12): every
    /// decision input comes from one snapshot captured in a single
    /// transaction, so no promotion happens and no decision can mix two
    /// board states.
    pub(crate) fn plan_read_only(&self, snapshot: &DispatchSnapshot) -> Vec<Decision> {
        decide(snapshot, self.capacity, None, false)
    }

    pub(crate) fn plan_for(
        &self,
        project_id: &str,
        target: Option<&str>,
        manual: bool,
    ) -> Result<Vec<Decision>, BoardError> {
        self.board.promote_ready(project_id)?;
        let snapshot = self.board.dispatch_snapshot(project_id, target, manual)?;
        Ok(decide(&snapshot, self.capacity, target, manual))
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
                    self.claim_in(project_id, &card_id, &attempt_id, None, false, None, None)?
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
            None,
        )
    }

    pub(crate) fn claim_card_run(
        &self,
        project_id: &str,
        card_id: &str,
        attempt_id: &str,
        lifecycle: &Lifecycle,
        model_phase: Option<&str>,
        unattended: bool,
    ) -> Result<Option<Attempt>, BoardError> {
        self.claim_in(
            project_id,
            card_id,
            attempt_id,
            Some(lifecycle),
            false,
            model_phase,
            Some(CardRunOrigin::Manual { unattended }),
        )
    }

    pub(crate) fn claim_assembly(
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
            Some(CardRunOrigin::Assembly),
        )
    }

    pub(crate) fn claim_autonomous_card_run(
        &self,
        project_id: &str,
        card_id: &str,
        attempt_id: &str,
        lifecycle: &Lifecycle,
        model_phase: Option<&str>,
        settings: &ProjectSettings,
        binding: &Pending,
        continuation: Option<(&str, &str)>,
        split_base: Option<&SplitBase>,
    ) -> Result<Option<Attempt>, BoardError> {
        self.claim_in(
            project_id,
            card_id,
            attempt_id,
            Some(lifecycle),
            false,
            model_phase,
            Some(CardRunOrigin::Autonomous {
                settings,
                binding,
                continuation,
                rework: None,
                split_base,
            }),
        )
    }

    pub(crate) fn claim_review_rework(
        &self,
        attempt_id: &str,
        lifecycle: &Lifecycle,
        admission: &Admission,
        snapshot: &Snapshot,
        reviewer: &crate::sessions::Session,
        settings: &ProjectSettings,
        binding: &Pending,
    ) -> Result<Option<Attempt>, BoardError> {
        self.claim_in(
            &admission.project_id,
            &admission.card_id,
            attempt_id,
            Some(lifecycle),
            false,
            None,
            Some(CardRunOrigin::Autonomous {
                settings,
                binding,
                continuation: None,
                rework: Some((admission, snapshot, reviewer)),
                split_base: None,
            }),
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
            None,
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
        run: Option<CardRunOrigin<'_>>,
    ) -> Result<Option<Attempt>, BoardError> {
        let db_error = |e: rusqlite::Error| BoardError::Io(format!("claim attempt: {e}"));
        let mut conn = self.board.conn_for_events()?;
        // Lock the SQLite writer before rechecking eligibility and capacity.
        // A mutex on Dispatcher cannot protect independent board handles.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let rework = match run {
            Some(CardRunOrigin::Autonomous { rework, .. }) => rework,
            _ => None,
        };
        let assembly = matches!(run, Some(CardRunOrigin::Assembly));
        if !best_of
            && matches!(run, None | Some(CardRunOrigin::Manual { unattended: true }))
            && Board::awaits_autonomous_dispatch_in(&tx, project_id, card_id)?
        {
            return Ok(None);
        }
        let autonomous = if let Some(CardRunOrigin::Autonomous {
            settings,
            binding,
            continuation,
            split_base,
            ..
        }) = run
        {
            // A verified rejection on an auto-dispatch project has its own
            // admission, even when the original card was not auto-triaged.
            // consume_in below fences the exact candidate and reviewer.
            let authorized = if rework.is_some() && settings.auto_dispatch {
                Board::rework_dispatch_enabled_in(&tx, project_id, settings)?
            } else {
                Board::autonomous_admission_in(&tx, project_id, card_id, settings)?
            };
            if !authorized
                || Board::auto_review_policy_stamp_in(&tx, project_id)? != binding.work_policy_stamp
                || settings.auto_review_profile.as_deref() != Some(&binding.reviewer.profile_id)
                || settings.auto_review_binding.as_deref() != Some(&binding.reviewer.fingerprint)
                || binding.implementer.profile_id == binding.reviewer.profile_id
                || (binding.implementer.scope == binding.reviewer.scope
                    && binding.implementer.agent_name == binding.reviewer.agent_name)
                || model_phase.is_some() != continuation.is_some()
            {
                return Ok(None);
            }
            if rework.is_none() {
                let prerequisites = Board::split_prerequisites_in(&tx, card_id)?;
                if !split_base.map_or(prerequisites.is_empty(), |base| {
                    base.matches(&prerequisites)
                }) {
                    return Ok(None);
                }
            }
            if let Some((previous_attempt, session)) = continuation {
                let Some(bound) = Board::autonomous_run_binding_in(&tx, previous_attempt)? else {
                    return Ok(None);
                };
                if bound.project_id != project_id
                    || bound.card_id != card_id
                    || bound.session_id != session
                    || bound.pending != *binding
                    || !tx
                        .prepare(
                            "SELECT id FROM attempts WHERE card_id=?2 AND id=?1
                             AND status='released' AND json_extract(payload,'$.finished_at') IS NOT NULL
                             AND rowid=(SELECT MAX(rowid) FROM attempts WHERE card_id=?2)",
                        )
                        .and_then(|mut stmt| stmt.exists(params![previous_attempt, card_id]))
                        .map_err(db_error)?
                {
                    return Ok(None);
                }
            }
            // The first implementation can finish its plan or resume a parked
            // phase; a new run after Review needs its own rework admission.
            let already_reviewed = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE card_id = ?1 AND kind = 'card.review')",
                    [card_id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(db_error)?;
            if already_reviewed && rework.is_none() {
                return Ok(None);
            }
            true
        } else {
            false
        };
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
        if assembly
            && !tx
                .prepare("SELECT 1 FROM delegated_assignments WHERE parent_id = ?1")
                .and_then(|mut stmt| stmt.exists([card_id]))
                .map_err(db_error)?
        {
            return Ok(None);
        }
        let payload: Option<String> = tx
            .query_row(
                "SELECT payload FROM cards WHERE id = ?1 AND project_id = ?2
                 AND ((?6 AND status='ready') OR
                    (NOT ?6 AND ?5 IS NULL AND (status = 'ready' OR (?3 AND status = 'running')))
                   OR (status='blocked' AND EXISTS(
                     SELECT 1 FROM blocks WHERE card_id=?1 AND kind='waiting_on_model' AND reason=?5 AND active)))
                 AND NOT EXISTS (SELECT 1 FROM attempts WHERE id = ?4 OR (card_id = ?1
                                 AND NOT ?3 AND json_extract(payload, '$.finished_at') IS NULL))
                 AND NOT EXISTS (
                     SELECT 1 FROM deps LEFT JOIN cards AS parent ON parent.id = deps.dep_id
                     WHERE deps.card_id = ?1 AND (parent.id IS NULL OR parent.project_id != ?2
                            OR parent.status NOT IN ('done', 'archived'))
                 )",
                params![card_id, project_id, best_of, attempt_id, model_phase, rework.is_some()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        let Some(payload) = payload else {
            return Ok(None);
        };
        let mut card: Card =
            serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        if let Some(CardRunOrigin::Autonomous { binding, .. }) = run {
            if card.owner_profile != binding.implementer.profile_id {
                return Ok(None);
            }
            if let Some((admission, snapshot, reviewer)) = rework {
                if binding.implementer != admission.implementer
                    || binding.reviewer != admission.reviewer
                    || binding.work_policy_stamp != admission.work_policy_stamp
                    || !crate::board::review::rework::consume_in(
                        &tx, admission, snapshot, reviewer, attempt_id,
                    )?
                {
                    return Ok(None);
                }
            }
        }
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
        let tracked_run = run.is_some() && !assembly;
        if tracked_run {
            crate::card_run_lifecycle::start_in(&tx, attempt_id)?;
        }
        if let Some(CardRunOrigin::Autonomous {
            binding,
            continuation,
            rework,
            ..
        }) = run
        {
            Board::store_autonomous_run_binding_in(
                &tx,
                attempt_id,
                project_id,
                card_id,
                binding,
                continuation.map(|(previous, _)| previous),
            )?;
            if rework.is_none() {
                Board::record_split_integration_in(&tx, card_id, true)?;
            }
        }
        tx.execute(
            "UPDATE cards SET status = 'running', payload = ?1 WHERE id = ?2",
            params![card_payload, card_id],
        )
        .map_err(db_error)?;
        for (kind, detail) in [
            ("attempt.reserved", attempt_id),
            ("card.dispatched", "running"),
        ]
        .into_iter()
        .chain(autonomous.then_some((AUTONOMOUS_ATTEMPT_EVENT, attempt_id)))
        {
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
        let start_external = !tracked_run && lifecycle.is_some();
        if !tracked_run && lifecycle.is_none() {
            Lifecycle::initialize(&tx)
                .and_then(|()| Lifecycle::start_in(&tx, card_id, attempt_id, &worker))
                .map_err(|e| BoardError::Io(e.to_string()))?;
        }
        tx.commit().map_err(db_error)?;
        drop(conn);
        if start_external {
            if let Some(lifecycle) = lifecycle {
                if let Err(err) = lifecycle.start(card_id, attempt_id, &worker) {
                    // Compensate the committed reservation so the board never
                    // holds a Running card and open attempt without a worker row.
                    if let Err(comp_err) = self.board.retry_attempt(attempt_id) {
                        return Err(BoardError::Io(format!(
                            "{err}; compensation failed: {comp_err}"
                        )));
                    }
                    return Err(BoardError::Io(err.to_string()));
                }
            }
        }
        Ok(Some(attempt))
    }
}

/// The decision rules, evaluated over gathered gate values. Pure: it
/// touches no board state, so the read-only projection and the dispatch
/// preview cannot disagree about the rules.
fn decide(
    snapshot: &DispatchSnapshot,
    capacity: usize,
    target: Option<&str>,
    manual: bool,
) -> Vec<Decision> {
    let cards = &snapshot.cards;
    let active = snapshot.active_slots;
    let by_id: std::collections::HashMap<&str, &Card> =
        cards.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut reserved = 0usize;
    let mut decisions = Vec::new();

    for card in cards {
        if target.is_some_and(|id| id != card.id) {
            continue;
        }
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
                !by_id
                    .get(dep.as_str())
                    .is_some_and(|c| matches!(c.status, CardStatus::Done | CardStatus::Archived))
            })
            .cloned()
            .collect();
        if let Some(children) = snapshot.pending_children.get(&card.id) {
            unfinished.extend_from_slice(children);
        }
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
        if !manual && snapshot.awaiting_autonomous.contains(&card.id) {
            decisions.push(Decision::Waiting {
                card_id: card.id.clone(),
                reason: WaitReason::AutonomousDispatch,
            });
            continue;
        }
        if snapshot.best_of_active.contains(&card.id)
            || snapshot.running_attempts.contains(&card.id)
        {
            decisions.push(Decision::Waiting {
                card_id: card.id.clone(),
                reason: WaitReason::AlreadyRunning,
            });
            continue;
        }
        if active + reserved >= capacity {
            decisions.push(Decision::Waiting {
                card_id: card.id.clone(),
                reason: WaitReason::CapacityFull { active, capacity },
            });
            continue;
        }
        reserved += 1;
        decisions.push(Decision::candidate(card.id.clone()));
    }
    decisions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_in_compensates_board_when_external_lifecycle_start_fails() {
        let board = Arc::new(Board::open_in_memory().unwrap());
        let project = board.create_project("comp").unwrap();
        let card = board.create_card(&project.id, "work", "", 1, &[]).unwrap();
        board.ready(&card.id).unwrap();
        let lifecycle = Lifecycle::open_in_memory().unwrap();
        lifecycle
            .conn_for_test()
            .execute_batch(
                "CREATE TRIGGER fail_start BEFORE INSERT ON worker_runs
                 BEGIN SELECT RAISE(ABORT, 'lifecycle down'); END;",
            )
            .unwrap();
        let dispatcher = Dispatcher::new(board.clone(), 1);
        let plan = dispatcher.plan(&project.id).unwrap();
        let [Decision::Reserved { attempt_id, .. }] = plan.as_slice() else {
            panic!("expected one reservation: {plan:?}");
        };
        let err = dispatcher
            .claim(&project.id, &card.id, attempt_id, &lifecycle)
            .expect_err("claim must fail when external lifecycle.start fails");
        assert!(err.to_string().contains("lifecycle down"), "{err}");
        assert_eq!(board.card(&card.id).unwrap().status, CardStatus::Ready);
        let attempts = board.attempts(&card.id).unwrap();
        assert_eq!(attempts.len(), 1);
        assert!(attempts[0].finished_at.is_some());
        assert!(lifecycle.list().unwrap().is_empty());
    }
}
