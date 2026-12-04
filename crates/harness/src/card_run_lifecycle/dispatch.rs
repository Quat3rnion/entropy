//! Admission, queue wake-up, and operator controls for card runs.

use super::{consecutive_failures, PhaseHandoff, QueuedPhase};
use crate::board::CardStatus;
use crate::budget::Budget;
use crate::controller::{Controller, TickReport};
use crate::dispatch::{Decision, WaitReason};
use crate::notifications::NotificationKind;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

impl Controller {
    pub(crate) fn resume_interaction(
        &self,
        item: &crate::interactions::Interaction,
    ) -> Result<(), String> {
        if let Some(card) = &item.card_id {
            let unblocked = self
                .board
                .unblock_interaction(card, &item.block_reason())
                .map_err(|error| error.to_string())?;
            if unblocked {
                if let Some(session) = &item.session_id {
                    if !self.sessions.is_stopped(session) {
                        let _ = self
                            .sessions
                            .set_status(session, crate::sessions::SessionStatus::Completed);
                    }
                }
            }
        }
        Ok(())
    }

    /// Automatic run with the circuit breaker: bounded retries per card.
    /// A run that fails `max_attempts` consecutive times blocks the card with
    /// the recorded reason and notifies the operator. The attempt count lives
    /// in the card's metadata via the board's event log; a successful run
    /// resets it.
    pub fn auto_run_card(
        &self,
        card_id: &str,
        max_attempts: u32,
    ) -> Result<crate::card_run::CardRunOutcome, String> {
        let outcome =
            crate::card_run::run_card(self, card_id, &crate::card_run::CardRunPolicy::default())?;
        // Review decisions and block recurrence are not failed runs. Count
        // recorded run outcomes since the last verified candidate instead.
        let failures = consecutive_failures(&self.board, card_id)?;
        if (outcome.status == "failed" || outcome.status == "blocked") && failures >= max_attempts {
            let reason = format!("circuit breaker: {failures} consecutive failed runs");
            // Record the breaker's block so the card ends Blocked with the
            // reason (a recurrence-triaged card would otherwise sit in
            // Triage with no active block).
            let _ = self
                .board
                .force_block(card_id, crate::board::BlockKind::Capability, &reason);
            let _ = self.notifications.append(
                crate::notifications::NotificationKind::Blocked,
                "Circuit breaker",
                &format!("card {card_id} {reason}"),
                Some(card_id),
                None,
            );
            return Ok(crate::card_run::CardRunOutcome {
                card_id: outcome.card_id,
                status: "circuit_broken".to_string(),
                card_state: outcome.card_state,
                steps: outcome.steps,
                checks: outcome.checks,
                error: Some(reason),
                steps_summary: outcome.steps_summary,
                instructions: outcome.instructions,
            });
        }
        Ok(outcome)
    }

    /// Running cards with no live worker: the open attempt has no worker run,
    /// or the run's last heartbeat is older than `timeout`. This is a report
    /// only; the operator decides with `release_card`. Nothing is replayed.
    pub fn stalled_cards(
        &self,
        project_id: &str,
        timeout: chrono::Duration,
    ) -> Result<Vec<Value>, String> {
        let cutoff = chrono::Utc::now() - timeout;
        let mut out = Vec::new();
        for card in self.board.cards(project_id).map_err(|e| e.to_string())? {
            if card.status != CardStatus::Running {
                continue;
            }
            let attempts = self.board.attempts(&card.id).map_err(|e| e.to_string())?;
            for open in attempts.iter().filter(|a| a.finished_at.is_none()) {
                let run = self
                    .lifecycle
                    .run_for_attempt(&open.id)
                    .map_err(|e| e.to_string())?;
                let (last_seen, reason) = match &run {
                    Some(run) => (
                        run.last_heartbeat,
                        format!("worker {} stopped sending heartbeats", run.worker),
                    ),
                    None => (
                        open.reserved_at,
                        "no worker picked up the reserved attempt".to_string(),
                    ),
                };
                if last_seen <= cutoff {
                    out.push(json!({
                        "card_id": card.id,
                        "title": card.title,
                        "attempt_id": open.id,
                        "last_seen": last_seen.to_rfc3339(),
                        "reason": reason,
                    }));
                }
            }
        }
        Ok(out)
    }

    /// Operator release of a running card: finish its open attempt and return
    /// it to Ready so it frees its capacity slot. Refused unless running.
    pub fn release_card(&self, card_id: &str) -> Result<crate::board::Card, String> {
        if self
            .board
            .best_of_active(card_id)
            .map_err(|e| e.to_string())?
        {
            return Err("Best-of attempts cannot be released to the single-run queue.".into());
        }
        let card = self.board.card(card_id).map_err(|e| e.to_string())?;
        if card.status != CardStatus::Running {
            return Err(format!(
                "only a running card can be released; this card is {:?}",
                card.status
            ));
        }
        let attempts = self.board.attempts(card_id).map_err(|e| e.to_string())?;
        for attempt in attempts.iter().filter(|a| a.finished_at.is_none()) {
            self.board
                .retry_attempt(&attempt.id)
                .map_err(|e| e.to_string())?;
        }
        if let Ok(Some(run)) = self.lifecycle.run_for_card(card_id) {
            let _ = self.lifecycle.fail(&run.id, "released by the operator");
        }
        self.board.card(card_id).map_err(|e| e.to_string())
    }

    /// Automatic sweep: run every Ready card whose execution override opts
    /// into auto_run, bounded by dispatch capacity. Called from the server
    /// sweep; each card goes through the same run_card verification and
    /// landing path a worker would.
    pub fn auto_sweep(&self) -> Result<Vec<crate::card_run::CardRunOutcome>, String> {
        super::reconcile(self)?;
        let mut outcomes = Vec::new();
        for parent in self.board.ready_for_assembly().map_err(|e| e.to_string())? {
            if let Some(outcome) = self.resume_delegated_parent(&parent)? {
                outcomes.push(outcome);
            }
        }
        for project in self.board.projects().map_err(|e| e.to_string())? {
            let cards = self.board.cards(&project.id).map_err(|e| e.to_string())?;
            for card in cards.iter().filter(|card| card.status == CardStatus::Ready) {
                if card.recipe.is_some() {
                    if self
                        .board
                        .recipe_retry(&card.id)
                        .map_err(|e| e.to_string())?
                    {
                        outcomes.push(crate::card_run::run_card(
                            self,
                            &card.id,
                            &Default::default(),
                        )?);
                    }
                    continue;
                }
                if self
                    .board
                    .best_of_active(&card.id)
                    .map_err(|e| e.to_string())?
                {
                    continue;
                }
                let wants = self
                    .overrides
                    .get(&card.id)
                    .ok()
                    .flatten()
                    .map(|override_| override_.auto_run)
                    .unwrap_or(false);
                if !wants {
                    continue;
                }
                let max_attempts = self
                    .overrides
                    .get(&card.id)
                    .ok()
                    .flatten()
                    .map(|override_| override_.auto_max_attempts)
                    .filter(|bound| *bound > 0)
                    .unwrap_or(3);
                let outcome = self.auto_run_card(&card.id, max_attempts)?;
                outcomes.push(outcome);
            }
        }
        Ok(outcomes)
    }

    pub(crate) fn resume_delegated_parent(
        &self,
        parent: &str,
    ) -> Result<Option<crate::card_run::CardRunOutcome>, String> {
        if self
            .board
            .ready_for_assembly()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|id| id == parent)
        {
            return crate::card_run::run_card(self, parent, &Default::default()).map(Some);
        }
        Ok(None)
    }

    /// Drain provider queues FIFO: for each provider with queued work, pop
    /// items while a permit is available and run them. A schedule item re-runs
    /// through run_schedule (which re-checks the gate); a card item readies and
    /// dispatches. Items whose provider is still busy stay queued.
    pub fn drain_provider_queues(&self) -> Result<Value, String> {
        std::thread::scope(|workers| {
            self.drain_provider_queues_in(
                |prepared| {
                    workers.spawn(move || crate::best_of::run(self, prepared));
                },
                |card, queued| crate::card_run::resume_phase(self, card, queued).map(Some),
            )
        })
    }

    pub(crate) fn spawn_queued_workers(self: &Arc<Self>) -> Result<Value, String> {
        self.drain_provider_queues_in(
            |prepared| {
                let c = Arc::clone(self);
                std::thread::spawn(move || crate::best_of::run(&c, prepared));
            },
            |card, queued| {
                let c = Arc::clone(self);
                let card = card.to_owned();
                std::thread::spawn(move || {
                    if let Err(error) = crate::card_run::resume_phase(&c, &card, queued) {
                        eprintln!("Could not resume queued model phase for card {card}: {error}");
                    }
                });
                Ok(None)
            },
        )
    }

    fn drain_provider_queues_in(
        &self,
        mut launch: impl FnMut(crate::best_of::Prepared),
        mut launch_phase: impl FnMut(
            &str,
            QueuedPhase,
        ) -> Result<Option<crate::card_run::CardRunOutcome>, String>,
    ) -> Result<Value, String> {
        let _drain = self.queue_drain.lock().map_err(|e| e.to_string())?;
        super::reconcile(self)?;
        crate::best_of::enqueue(self)?;
        let mut report = json!({ "ran": 0, "failed": 0, "deferred": 0 });
        for (provider_id, depth) in self.queue.depths()? {
            // Visit at most the items queued when the drain began: an item
            // that defers again is re-queued at the back and must not be
            // picked up again in the same drain.
            for _ in 0..depth {
                if let Some(item) = self
                    .queue
                    .head(&provider_id)?
                    .filter(|item| item.kind == "card_phase")
                {
                    if self.card_streams.active(&item.target_id).is_some() {
                        // A live waiter removes its own row or parks the card.
                        break;
                    }
                    let Some((intent, handoff)) = self.queued_model_phase(&item)? else {
                        self.queue.remove(&item.id)?;
                        continue;
                    };
                    let session = self
                        .sessions
                        .get(&handoff.session_id)
                        .map_err(|e| e.to_string())?;
                    if session.is_none_or(|s| s.status != crate::sessions::SessionStatus::Waiting) {
                        self.board
                            .cancel_model_phase(
                                &item.target_id,
                                &intent,
                                "The queued model phase was stopped.",
                            )
                            .map_err(|e| e.to_string())?;
                        self.queue.remove(&item.id)?;
                        continue;
                    }
                    let Ok(permit) = self.gate.try_acquire_owned(&provider_id) else {
                        break;
                    };
                    let outcome = launch_phase(
                        &item.target_id,
                        QueuedPhase {
                            intent,
                            handoff,
                            permit,
                        },
                    )?;
                    let Some(outcome) = outcome else {
                        // The worker takes ownership of this head item.
                        report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                        break;
                    };
                    if outcome.status == "waiting_on_model" {
                        report["deferred"] = json!(report["deferred"].as_u64().unwrap_or(0) + 1);
                        break;
                    }
                    let key = if outcome.status == "failed" {
                        "failed"
                    } else {
                        "ran"
                    };
                    report[key] = json!(report[key].as_u64().unwrap_or(0) + 1);
                    continue;
                }
                if let Some(item) = self
                    .queue
                    .head(&provider_id)?
                    .filter(|item| item.kind == "recipe")
                {
                    let running = item
                        .target_id
                        .split('/')
                        .next()
                        .and_then(|card| self.card_streams.active(card))
                        .is_some();
                    if running {
                        break;
                    }
                    self.queue.remove(&item.id)?;
                    continue;
                }
                // Probe for capacity, then release it: the run takes its own
                // permit. Holding this one made every run at a cap of 1 defer
                // and re-queue forever.
                match self.gate.try_acquire(&provider_id) {
                    Ok(probe) => drop(probe),
                    Err(_) => break,
                }
                let item = match self.queue.dequeue(&provider_id)? {
                    Some(item) => item,
                    None => break,
                };
                if item.kind == "best_of" {
                    use crate::best_of::Wake;
                    match crate::best_of::prepare(self, &item) {
                        Ok(Wake::Run(prepared)) => {
                            launch(prepared);
                            report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                        }
                        Ok(Wake::Deferred) => {
                            self.queue.restore(&item)?;
                            report["deferred"] =
                                json!(report["deferred"].as_u64().unwrap_or(0) + 1);
                            break;
                        }
                        Ok(Wake::Stale) => {}
                        Err(e) => {
                            self.queue.restore(&item)?;
                            return Err(e);
                        }
                    }
                    continue;
                }
                let outcome = match item.kind.as_str() {
                    // A run that deferred again has re-queued itself; count it
                    // as deferred, not ran.
                    "schedule" => self.run_schedule(&item.target_id).and_then(|run| {
                        if run.detail.starts_with("deferred") {
                            Err(format!("schedule {} deferred again", item.target_id))
                        } else if run.ok {
                            Ok(format!("schedule {} ran", item.target_id))
                        } else {
                            Ok(format!("schedule {} failed", item.target_id))
                        }
                    }),
                    "card" => self
                        .board
                        .ready(&item.target_id)
                        .map_err(|e| e.to_string())
                        .and_then(|_| {
                            self.tick(&item.project_id).map(|tick| {
                                format!(
                                    "card {} {}",
                                    item.target_id,
                                    if tick.reserved.contains(&item.target_id) {
                                        "reserved"
                                    } else {
                                        "not dispatched"
                                    }
                                )
                            })
                        }),
                    other => Err(format!("unknown queue kind '{other}'")),
                };
                match outcome {
                    Ok(_) => {
                        report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                    }
                    Err(err) if err.ends_with("deferred again") => {
                        // run_schedule already re-queued it.
                        report["deferred"] = json!(report["deferred"].as_u64().unwrap_or(0) + 1);
                    }
                    Err(_) => {
                        // Re-queue at the back so a failing item cannot spin.
                        self.queue.enqueue(
                            &provider_id,
                            &item.kind,
                            &item.target_id,
                            &item.project_id,
                        )?;
                        report["failed"] = json!(report["failed"].as_u64().unwrap_or(0) + 1);
                    }
                }
            }
        }
        Ok(report)
    }

    /// Dispatch eligible cards and record one intent per new attempt.
    pub fn tick(&self, project_id: &str) -> Result<TickReport, String> {
        self.tick_for(project_id, None).map(|(report, _)| report)
    }

    pub(super) fn tick_for(
        &self,
        project_id: &str,
        tracked: Option<&str>,
    ) -> Result<(TickReport, Option<String>), String> {
        let reconciled = self.reconcile_before_dispatch(|_| ("unchanged".to_string(), false))?;
        crate::spending::refresh_pauses(self, project_id)?;
        let decisions = self
            .dispatcher
            .plan(project_id)
            .map_err(|e| e.to_string())?;
        let mut reserved = Vec::new();
        let mut claimed_attempt = None;
        let mut waiting = HashMap::new();
        for decision in decisions {
            match decision {
                Decision::Reserved {
                    card_id,
                    attempt_id,
                } => {
                    let claimed = if tracked == Some(card_id.as_str()) {
                        self.reserve_agent_card(project_id, &card_id, &attempt_id, None)?
                    } else {
                        self.reserve_card(project_id, &card_id, &attempt_id)?
                    };
                    if claimed {
                        if tracked == Some(card_id.as_str()) {
                            claimed_attempt = Some(attempt_id);
                        }
                        reserved.push(card_id);
                    }
                }
                Decision::Waiting { card_id, reason } => {
                    let text = match reason {
                        WaitReason::NotReady(status) => format!("not ready: {status:?}"),
                        WaitReason::UnfinishedDependencies(ids) => {
                            format!("waiting on {}", ids.join(","))
                        }
                        WaitReason::AlreadyRunning => "already running".to_string(),
                        WaitReason::CapacityFull { active, capacity } => {
                            format!("capacity full {active}/{capacity}")
                        }
                    };
                    waiting.insert(card_id, text);
                }
            }
        }
        Ok((
            TickReport {
                reserved,
                waiting,
                reconciled,
            },
            claimed_attempt,
        ))
    }

    pub(crate) fn reserve_card(
        &self,
        project: &str,
        card: &str,
        attempt_id: &str,
    ) -> Result<bool, String> {
        let Some(attempt) = self
            .dispatcher
            .claim(project, card, attempt_id, &self.lifecycle)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        self.record_reservation(card, &attempt)?;
        Ok(true)
    }

    pub(super) fn reserve_agent_card(
        &self,
        project: &str,
        card: &str,
        attempt: &str,
        model_phase: Option<&str>,
    ) -> Result<bool, String> {
        let Some(attempt) = self
            .dispatcher
            .claim_card_run(project, card, attempt, &self.lifecycle, model_phase)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        super::reconcile(self)?;
        self.record_reservation(card, &attempt)?;
        Ok(true)
    }

    fn record_reservation(
        &self,
        card: &str,
        attempt: &crate::board::Attempt,
    ) -> Result<(), String> {
        self.journal
            .begin_intent(card, &attempt.id, "run", "", "unchanged")
            .map_err(|e| e.to_string())?;
        let _ = self.notifications.append(
            NotificationKind::Dispatched,
            "Run dispatched",
            &format!("Reserved attempt {} for {card}", attempt.id),
            Some(card),
            None,
        );
        let assignment = self
            .board
            .child_assignment(card)
            .map_err(|e| e.to_string())?;
        self.budgets
            .initialize_budget(
                card,
                &assignment.map_or_else(Budget::boundless, |child| child.budget),
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn queued_model_phase(
        &self,
        item: &crate::provider_queue::QueuedItem,
    ) -> Result<Option<(String, PhaseHandoff)>, String> {
        let Some(intent) = self
            .board
            .model_phase_wait(&item.target_id)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let handoff = serde_json::from_str::<PhaseHandoff>(&intent).map_err(|e| e.to_string())?;
        Ok(
            (handoff.queue_id == item.id && handoff.model.provider_id == item.provider_id)
                .then_some((intent, handoff)),
        )
    }

    pub(crate) fn cancel_queue_item(&self, id: &str) -> Result<bool, String> {
        for (provider, _) in self.queue.depths()? {
            if let Some(item) = self
                .queue
                .items(&provider)?
                .into_iter()
                .find(|item| item.id == id && item.kind == "card_phase")
            {
                if let Some((intent, handoff)) = self.queued_model_phase(&item)? {
                    self.board
                        .cancel_model_phase(
                            &item.target_id,
                            &intent,
                            "The queued model phase was cancelled.",
                        )
                        .map_err(|e| e.to_string())?;
                    let _ = self
                        .sessions
                        .set_status(&handoff.session_id, crate::sessions::SessionStatus::Failed);
                }
                break;
            }
        }
        self.queue.remove(id)
    }
}
