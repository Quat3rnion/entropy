//! Admission, queue wake-up, and operator controls for card runs.

use super::{consecutive_failures, PhaseHandoff, QueuedPhase};
use crate::board::auto_triage::Provenance;
use crate::board::review::{automation::Admission, rework::Snapshot};
use crate::board::run_binding::Pending;
use crate::board::CardStatus;
use crate::budget::Budget;
use crate::card_run::{CardRunOutcome, CardRunPolicy};
use crate::controller::{Controller, TickReport};
use crate::dispatch::{Decision, WaitReason};
use crate::notifications::NotificationKind;
use crate::sandbox::ProjectSettings;
use serde_json::{json, Value};
use std::sync::Arc;
use std::{cell::Cell, collections::HashMap};

#[cfg(test)]
#[path = "dispatch_follow_up_tests.rs"]
mod dispatch_follow_up_tests;

#[cfg(test)]
thread_local! {
    /// Test seam: runs while settlement waits for processes to stop.
    pub(super) static AFTER_SERVERS_STOPPED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[derive(Default)]
pub(crate) struct AutoSweepProjectReport {
    pub(crate) claimed: bool,
    outcomes: Vec<CardRunOutcome>,
}

/// The message a panicking worker left, bounded to what the payload carries.
pub(super) fn panic_evidence(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "panic without a message".to_string()
    }
}

/// Settle a dispatch worker's end after `catch_unwind`. Before the
/// reservation is reported the caller still owns the receipt. After the
/// reservation every ending without a receipt is persisted for the operator:
/// the attempt stays open for reconciliation, nothing is replayed and the
/// card is not released automatically.
fn settle_worker_end(
    owner: &Controller,
    started: &Cell<bool>,
    send: &std::sync::mpsc::Sender<Result<(), AdmissionRefusal>>,
    card: &str,
    result: Result<Result<(), AdmissionRefusal>, Box<dyn std::any::Any + Send>>,
) {
    match result {
        Ok(Ok(())) if !started.get() => {
            let _ = send.send(Ok(()));
        }
        Ok(Err(reason)) => {
            if !started.get() {
                let _ = send.send(Err(reason));
            } else {
                owner.report_dispatch_failure(card, &reason.reason);
            }
        }
        Ok(Ok(())) => {}
        Err(payload) => {
            let evidence = panic_evidence(payload.as_ref());
            if !started.get() {
                let _ = send.send(Err(AdmissionRefusal::waiting(format!(
                    "the dispatch worker ended before reserving: {evidence}"
                ))));
            } else {
                owner.report_dispatch_failure(
                    card,
                    &format!("the dispatch worker ended after reserving: {evidence}"),
                );
            }
        }
    }
}

/// The attempt that one card run reserved, and whether the run's end settled
/// it. Every reservation of a single-agent run sets `attempt` as soon as its
/// claim commits.
#[derive(Default)]
pub(super) struct RunClaim {
    pub(super) attempt: std::cell::OnceCell<String>,
    pub(super) settled: Cell<bool>,
}

/// Why the return of a run cannot prove that its agent process ended. An ACP
/// agent is a separate process: an unwind does not end it, and only the
/// sandbox ends its descendants.
pub(super) fn unproven_stop(acp: bool, panicked: bool, confined: bool) -> Option<&'static str> {
    if !acp {
        None
    } else if panicked {
        Some("The external agent process was not ended")
    } else if !confined || !cfg!(any(target_os = "linux", target_os = "android")) {
        Some("The controller cannot prove that the external agent processes stopped")
    } else {
        None
    }
}

pub(crate) struct AdmissionRefusal {
    pub(crate) reason: String,
    pub(crate) temporary: bool,
}

impl AdmissionRefusal {
    pub(crate) fn permanent(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            temporary: false,
        }
    }

    pub(crate) fn waiting(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            temporary: true,
        }
    }
}

impl From<String> for AdmissionRefusal {
    fn from(reason: String) -> Self {
        Self::permanent(reason)
    }
}

impl From<crate::board::BoardError> for AdmissionRefusal {
    fn from(error: crate::board::BoardError) -> Self {
        Self::permanent(error.to_string())
    }
}

enum SweepStep {
    Skip,
    /// The project has no free slot.
    Full,
    Ran {
        outcome: Option<CardRunOutcome>,
        taken: bool,
    },
}

const STOPPED_CONTROLLER: &str = "The controller stopped while this attempt was running. Its result is unknown and nothing was run again. Inspect the kept edits, then unblock the card to start a new attempt.";
const STOPPED_RUN: &str = "The card run stopped while this attempt was running. Its result is unknown and nothing was run again. Inspect the kept edits, then unblock the card to start a new attempt.";
const STOPPED_WORKER: &str = "The automatic worker stopped while this attempt was running. Its result is unknown and nothing was run again. Inspect the kept edits, then unblock the card to start a new attempt.";

/// True when the operator holds the card back from automatic dispatch.
fn on_hold(events: &[crate::board::Event]) -> bool {
    events
        .iter()
        .rev()
        .find(|event| {
            matches!(
                event.kind.as_str(),
                "dispatch.hold" | "dispatch.hold_cleared"
            )
        })
        .is_some_and(|event| event.kind == "dispatch.hold")
}

/// Test seam: the sweep of this project fails with an error.
#[cfg(test)]
pub(crate) static FAIL_PROJECT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Test seam: the sweep of this project panics.
#[cfg(test)]
pub(crate) static PANIC_PROJECT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// True when the operator asked for changes after the latest review.
fn human_asked_for_changes(events: &[crate::board::Event]) -> bool {
    events
        .iter()
        .rposition(|event| event.kind == "card.review")
        .is_some_and(|review| {
            events[review..]
                .iter()
                .any(|event| event.kind == "review.changes_requested")
        })
}

impl Controller {
    /// Persist the evidence for a dispatched worker that ended after its
    /// reservation without a completion receipt. The attempt stays open for
    /// reconciliation and the operator: nothing is replayed and the card is
    /// not released automatically.
    fn report_dispatch_failure(&self, card: &str, detail: &str) {
        let text = format!("Could not finish dispatched card {card}: {detail}");
        eprintln!("{text}");
        let _ = self.notifications.append(
            crate::notifications::NotificationKind::Failed,
            "Dispatch ended without a receipt",
            &text,
            Some(card),
            None,
        );
    }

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
        self.auto_run_card_with(card_id, max_attempts, None)
    }

    /// Automatic run with an explicit external ACP target. The target is
    /// validated before anything is reserved: an unsupported combination
    /// leaves the card untouched and reports the reason.
    pub fn auto_run_card_with(
        &self,
        card_id: &str,
        max_attempts: u32,
        acp: Option<crate::acp_client::card::AcpCardTarget>,
    ) -> Result<crate::card_run::CardRunOutcome, String> {
        if let Some(target) = &acp {
            let card = self.board.card(card_id).map_err(|err| err.to_string())?;
            crate::acp_client::card::resolve(self, &card, target)?;
        }
        let outcome = crate::card_run::run_card(
            self,
            card_id,
            &crate::card_run::CardRunPolicy {
                acp,
                ..Default::default()
            },
        )?;
        self.apply_retry_limit(card_id, max_attempts, outcome)
    }

    fn apply_retry_limit(
        &self,
        card_id: &str,
        max_attempts: u32,
        outcome: CardRunOutcome,
    ) -> Result<CardRunOutcome, String> {
        if self
            .board
            .has_active_block(card_id, crate::board::BlockKind::ProviderQuota)
            .map_err(|error| error.to_string())?
        {
            return Ok(outcome);
        }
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
    /// A stopped card with an attempt that the controller left open is in the
    /// list too, with `stopped`: it cannot run again before its release.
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
        for (card, open) in self.board.open_attempts().map_err(|e| e.to_string())? {
            if card.project_id == project_id && self.left_open(&card, &open)? {
                out.push(json!({
                    "card_id": card.id,
                    "title": card.title,
                    "attempt_id": open.id,
                    "last_seen": open.reserved_at.to_rfc3339(),
                    "reason": "the controller cannot prove that the stopped run ended",
                    "stopped": true,
                }));
            }
        }
        Ok(out)
    }

    /// Whether this is the open attempt of a card that the operator stopped,
    /// and the controller reported that it cannot close the attempt.
    fn left_open(
        &self,
        card: &crate::board::Card,
        attempt: &crate::board::Attempt,
    ) -> Result<bool, String> {
        Ok(card.status != CardStatus::Running
            && attempt.finished_at.is_none()
            && self
                .board
                .unresolved_attempt_reported(&card.id, &attempt.id)
                .map_err(|e| e.to_string())?)
    }

    /// Operator release of a running card: finish its open attempt and return
    /// it to Ready so it frees its capacity slot. For a stopped card, close the
    /// attempt that the controller left open and keep the status of the card.
    pub fn release_card(&self, card_id: &str) -> Result<crate::board::Card, String> {
        if self
            .board
            .best_of_active(card_id)
            .map_err(|e| e.to_string())?
        {
            return Err("Best-of attempts cannot be released to the single-run queue.".into());
        }
        let card = self.board.card(card_id).map_err(|e| e.to_string())?;
        let attempts = self.board.attempts(card_id).map_err(|e| e.to_string())?;
        if card.status != CardStatus::Running {
            let mut released = false;
            for attempt in &attempts {
                if self.left_open(&card, attempt)? {
                    let session = self
                        .board
                        .run_session(&attempt.id)
                        .map_err(|e| e.to_string())?;
                    super::execute::dispatched_error(
                        self,
                        card_id,
                        &attempt.id,
                        session.as_deref(),
                        "released by the operator".into(),
                    )?;
                    released = true;
                }
            }
            if !released {
                return Err(format!(
                    "only a running card can be released; this card is {:?}",
                    card.status
                ));
            }
            self.resources.end_card(card_id)?;
            return self.board.card(card_id).map_err(|e| e.to_string());
        }
        for attempt in attempts.iter().filter(|a| a.finished_at.is_none()) {
            // Requeue and hold in one transaction: the sweep must not start
            // the card between the two writes.
            self.board
                .release_attempt_and_hold(&attempt.id)
                .map_err(|e| e.to_string())?;
        }
        if let Ok(Some(run)) = self.lifecycle.run_for_card(card_id) {
            let _ = self.lifecycle.fail(&run.id, "released by the operator");
        }
        self.resources.end_card(card_id)?;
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
                if crate::forge::merged_base::following(&self.dir, &project.id) {
                    break;
                }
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
                    || self
                        .board
                        .awaits_autonomous_dispatch(&project.id, &card.id)
                        .map_err(|e| e.to_string())?
                    || self
                        .board
                        .auto_dispatch_held(&card.id)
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
                // The operator can lower the limit after the failures.
                if consecutive_failures(&self.board, &card.id)? >= max_attempts {
                    continue;
                }
                let outcome =
                    super::execute::run_card_background(self, &card.id, &Default::default())?;
                outcomes.push(self.apply_retry_limit(&card.id, max_attempts, outcome)?);
            }
        }
        Ok(outcomes)
    }

    /// Start previously triaged work only under an approved reviewer binding.
    /// The exact settings must still match when admitting the card. The
    /// legacy execution override sweep is separate.
    #[cfg(test)]
    pub(crate) fn auto_sweep_project(
        &self,
        project_id: &str,
        settings: &ProjectSettings,
        policy: &CardRunPolicy,
    ) -> Result<Vec<CardRunOutcome>, String> {
        self.auto_sweep_project_report(project_id, settings, policy)
            .map(|report| report.outcomes)
    }

    /// One pass of the background sweep for a project.
    ///
    /// Triaged work (single or child provenance) runs on the autonomous path
    /// while the project has an approved reviewer: the reviewer flow decides
    /// its result. With `auto_dispatch` on, every other Ready card, manual or
    /// triaged, starts through the dispatcher like a manual Run and a finished
    /// card goes to Review for a human. Cards are visited by priority, then
    /// age, while capacity allows. The sweep never moves a Todo card to Ready.
    /// An error on one card is recorded on that card and the pass continues.
    pub(crate) fn auto_sweep_project_report(
        &self,
        project_id: &str,
        settings: &ProjectSettings,
        policy: &CardRunPolicy,
    ) -> Result<AutoSweepProjectReport, String> {
        #[cfg(test)]
        if FAIL_PROJECT.lock().unwrap().as_deref() == Some(project_id) {
            return Err("injected sweep failure".into());
        }
        #[cfg(test)]
        if PANIC_PROJECT.lock().unwrap().as_deref() == Some(project_id) {
            panic!("injected sweep panic");
        }
        if self
            .board
            .project_settings(project_id)
            .map_err(|e| e.to_string())?
            != *settings
        {
            return Ok(AutoSweepProjectReport::default());
        }
        let autonomous = settings.auto_triage
            && self.agents.with_definition_bindings(|| {
                Ok(self
                    .bound_auto_review_identity(project_id, settings)
                    .is_ok())
            })?;
        if !autonomous && !settings.auto_dispatch {
            return Ok(AutoSweepProjectReport::default());
        }
        // A reviewer checks a commit, and a folder without a Git base has none.
        let autonomous = autonomous && {
            let folder = self.folder_project(project_id);
            if folder {
                // Its own key: another skip message must not repeat with it.
                self.notify_once(
                    &format!("review-git:{project_id}"),
                    "Automatic review needs a Git commit",
                    &self.review_needs_git(project_id),
                    None,
                );
            }
            !folder
        };
        // A Todo card whose dependencies are done becomes Ready, as on the
        // board page, so this works with no browser open.
        if settings.auto_dispatch {
            self.board
                .promote_ready(project_id)
                .map_err(|e| e.to_string())?;
        }
        // Do not reserve a card that cannot start, and say why once.
        // An offline project builds no model adapter, even with a local
        // provider, so none of its cards can run. A local-only project needs
        // an enabled local provider.
        if settings.offline {
            self.notify_project_once(
                project_id,
                "Automatic dispatch skipped this project: it is offline, and an offline project does not run models, not even a local one. Turn offline off to run its cards.",
            );
            return Ok(AutoSweepProjectReport::default());
        }
        if settings.local_only
            && !self
                .providers
                .list()
                .map_err(|e| e.to_string())?
                .iter()
                .any(|provider| {
                    provider.enabled && provider.kind == crate::provider_config::ProviderKind::Local
                })
        {
            self.notify_project_once(
                project_id,
                "Automatic dispatch skipped this project: it is local-only, and no enabled local provider exists. Enable a local provider to run its cards.",
            );
            return Ok(AutoSweepProjectReport::default());
        }
        super::reconcile(self)?;
        let mut outcomes = Vec::new();
        let mut claimed = false;
        for card in self.board.cards(project_id).map_err(|e| e.to_string())? {
            match self.sweep_card(project_id, &card, settings, policy, autonomous) {
                Ok(SweepStep::Skip) => {}
                Ok(SweepStep::Full) => break,
                Ok(SweepStep::Ran { outcome, taken }) => {
                    outcomes.extend(outcome);
                    if taken {
                        claimed = true;
                        break;
                    }
                }
                Err(error) => self.record_sweep_error(&card.id, &error),
            }
        }
        Ok(AutoSweepProjectReport { claimed, outcomes })
    }

    /// Say once per failure that the sweep could not handle this card.
    fn record_sweep_error(&self, card: &str, error: &str) {
        eprintln!("Automatic dispatch could not handle card {card}: {error}");
        let reason = format!(
            "Automatic dispatch could not handle this card: {}",
            crate::traces::TraceStore::redact(error)
        );
        if self
            .board
            .record_auto_dispatch_failure(card, false, &reason)
            .unwrap_or(false)
        {
            let _ = self.notifications.append(
                NotificationKind::Warning,
                "Automatic dispatch needs attention",
                &reason,
                Some(card),
                None,
            );
        }
    }

    fn sweep_card(
        &self,
        project_id: &str,
        card: &crate::board::Card,
        settings: &ProjectSettings,
        policy: &CardRunPolicy,
        autonomous: bool,
    ) -> Result<SweepStep, String> {
        let err = |e: crate::board::BoardError| e.to_string();
        if !matches!(card.status, CardStatus::Todo | CardStatus::Ready)
            || card.recipe.is_some()
            || self.board.best_of_active(&card.id).map_err(err)?
        {
            return Ok(SweepStep::Skip);
        }
        let events = self.board.events(&card.id).map_err(err)?;
        // The operator took this card back and has not started it again.
        if on_hold(&events) {
            return Ok(SweepStep::Skip);
        }
        let reviewed = events.iter().any(|event| event.kind == "card.review");
        let triaged = matches!(
            self.board
                .auto_triage_provenance(project_id, &card.id)
                .map_err(err)?,
            Some(Provenance::Single | Provenance::Child { .. })
        );
        let on_reviewer_path = autonomous && triaged && !reviewed;
        // A human who asked for changes after a review chose another run.
        let after_review = !reviewed || human_asked_for_changes(&events);
        if !on_reviewer_path
            && !(settings.auto_dispatch && card.status == CardStatus::Ready && after_review)
        {
            return Ok(SweepStep::Skip);
        }
        let max_attempts = self
            .overrides
            .get(&card.id)
            .map_err(|e| e.to_string())?
            .map(|override_| override_.auto_max_attempts)
            .filter(|bound| *bound > 0)
            .unwrap_or(3);
        if consecutive_failures(&self.board, &card.id)? >= max_attempts
            || crate::forge::merged_base::following(&self.dir, project_id)
        {
            return Ok(SweepStep::Skip);
        }
        if self.board.active_dispatch_slots(project_id).map_err(err)? >= self.dispatcher.capacity {
            return Ok(SweepStep::Full);
        }
        if !on_reviewer_path {
            // A question that waits for the operator holds the card.
            if !self
                .interactions
                .list(crate::interactions::Filter {
                    project: Some(project_id),
                    card: Some(&card.id),
                    state: Some(crate::interactions::State::Pending),
                    ..Default::default()
                })?
                .is_empty()
            {
                return Ok(SweepStep::Skip);
            }
            // The operator can move the card while this pass runs. Start it
            // only if it is still Ready.
            if self.board.card(&card.id).map_err(err)?.status != CardStatus::Ready {
                return Ok(SweepStep::Skip);
            }
            // The operator can also release the card or approve its plan
            // only after the events were read. Check the hold again.
            if self.board.auto_dispatch_held(&card.id).map_err(err)? {
                return Ok(SweepStep::Skip);
            }
            match self.dispatch_target(project_id, &card.id, None, None, false) {
                Ok(()) => {}
                Err(refusal) if refusal.temporary => {}
                Err(refusal) => {
                    let reason = crate::traces::TraceStore::redact(&refusal.reason);
                    if self
                        .board
                        .record_auto_dispatch_failure(&card.id, false, &reason)
                        .map_err(err)?
                    {
                        let _ = self.notifications.append(
                            NotificationKind::Warning,
                            "Automatic dispatch needs attention",
                            &reason,
                            Some(&card.id),
                            None,
                        );
                    }
                }
            }
            return Ok(SweepStep::Ran {
                outcome: None,
                taken: false,
            });
        }
        let taken = RunClaim::default();
        // A panic must not unwind through the sweep and strand the attempt.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::execute::run_card_autonomous(self, &card.id, policy, settings, &taken)
        }))
        .unwrap_or_else(|payload| Err(panic_evidence(payload.as_ref())));
        let claimed = taken.attempt.get().is_some();
        let outcome = match result {
            Ok(outcome) => self.apply_retry_limit(&card.id, max_attempts, outcome)?,
            Err(error) => {
                // The run boundary already settled the reserved attempt.
                let settled = taken.settled.get();
                eprintln!(
                    "Automatic worker for card {} failed: {}",
                    card.id,
                    crate::traces::TraceStore::redact(&error)
                );
                let reason = if claimed {
                    "The automatic worker stopped after reservation. Inspect the attempt before retrying it."
                } else {
                    "The automatic worker could not start. Check the project checkout and worker profile."
                };
                if self
                    .board
                    .record_auto_dispatch_failure(&card.id, claimed, reason)
                    .map_err(err)?
                    && !settled
                {
                    let _ = self.notifications.append(
                        NotificationKind::Warning,
                        "Automatic dispatch needs attention",
                        reason,
                        Some(&card.id),
                        None,
                    );
                }
                let status = self.board.card(&card.id).map_err(err)?.status;
                CardRunOutcome {
                    card_id: card.id.clone(),
                    status: if claimed {
                        "worker_interrupted"
                    } else {
                        "preflight_failed"
                    }
                    .into(),
                    card_state: status,
                    steps: 0,
                    checks: json!({"regression":"not_run", "base":"not_run"}),
                    error: Some(reason.into()),
                    steps_summary: Vec::new(),
                    instructions: Vec::new(),
                }
            }
        };
        Ok(SweepStep::Ran {
            outcome: Some(outcome),
            taken: claimed,
        })
    }

    /// Stop a rework that cannot start, and tell the operator when that
    /// blocks its card.
    pub(super) fn stop_rework(
        &self,
        admission: &Admission,
        snapshot: &Snapshot,
        reason: &'static str,
    ) -> Result<(), String> {
        if !self
            .board
            .stop_review_rework(admission, snapshot, reason)
            .map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        let card = self
            .board
            .card(&admission.card_id)
            .map_err(|e| e.to_string())?;
        let _ = self.notifications.append(
            NotificationKind::Blocked,
            "Rework did not start",
            &format!(
                "\"{}\": {reason} Unblock this card to make the rework eligible again.",
                card.title
            ),
            Some(&card.id),
            None,
        );
        Ok(())
    }

    /// Settle exactly the attempt that the failed run reserved. True when the
    /// attempt is closed or the operator was told; false when the run already
    /// recorded its outcome. A card that left Running (pause, cancel, block)
    /// closes its attempt as an operator stop. `unproven` leaves the attempt
    /// open.
    pub(super) fn settle_failed_worker(
        &self,
        card_id: &str,
        attempt_id: &str,
        error: &str,
        automatic: bool,
        unproven: Option<&str>,
    ) -> Result<bool, String> {
        let error = crate::traces::TraceStore::redact(error);
        let Some(attempt) = self
            .board
            .attempts(card_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|a| a.id == attempt_id && a.finished_at.is_none())
        else {
            return Ok(false);
        };
        let running = || -> Result<bool, String> {
            let card = self.board.card(card_id).map_err(|e| e.to_string())?;
            Ok(card.status == CardStatus::Running)
        };
        if !self
            .board
            .has_open_tracked_attempt(&attempt.id)
            .map_err(|e| e.to_string())?
            || (running()? && self.stopped_by_operator(&attempt)?)
        {
            return Ok(false);
        }
        if let Some(why) = unproven {
            self.report_left_open(&attempt, why)?;
            return Ok(true);
        }
        // A cached language server outlives the worker and can write.
        let servers_stopped = crate::lsp::stop_idle_servers();
        #[cfg(test)]
        if let Some(hook) = AFTER_SERVERS_STOPPED.with_borrow_mut(Option::take) {
            hook();
        }
        if !servers_stopped || crate::sandbox::stragglers_alive() {
            self.report_left_open(&attempt, "Some processes of the failed worker did not stop")?;
            return Ok(true);
        }
        if let Some(why) = self.unproven_worker(&attempt.id) {
            self.report_left_open(&attempt, &why)?;
            return Ok(true);
        }
        if running()? {
            let reason = if automatic {
                STOPPED_WORKER
            } else {
                STOPPED_RUN
            };
            if self.settle_attempt(&attempt, reason, Some(&error))? {
                return Ok(true);
            }
            // The operator can move the card while the settlement waits.
            if running()? {
                return Ok(false);
            }
        }
        let session = self
            .board
            .run_session(&attempt.id)
            .map_err(|e| e.to_string())?;
        super::execute::dispatched_error(self, card_id, &attempt.id, session.as_deref(), error)?;
        Ok(true)
    }

    /// Why the ended worker of this attempt can still write, if it can. A
    /// command outside the sandbox can outlive its worker, so such an attempt
    /// needs the evidence of the service proof: no other process works in the
    /// directory that the attempt ran in.
    pub(super) fn unproven_worker(&self, attempt_id: &str) -> Option<String> {
        if matches!(self.board.run_confined(attempt_id), Ok(Some(true))) {
            return None;
        }
        if !cfg!(target_os = "linux") {
            return Some(
                "This platform cannot prove that commands outside the sandbox stopped".into(),
            );
        }
        let Ok(Some(directory)) = self.board.run_directory(attempt_id) else {
            return Some("The controller has no record of the directory of this run, so it cannot prove that its commands stopped".into());
        };
        super::service_proof::nothing_works_in_directory(
            &super::service_proof::Host::current(),
            &directory,
        )
        .err()
        .map(|reason| reason.to_string().trim_end_matches('.').to_owned())
    }

    /// Tell the operator once that this attempt stays open. The marker follows
    /// the notification, so a failure cannot hide the card for good.
    fn report_left_open(&self, attempt: &crate::board::Attempt, why: &str) -> Result<(), String> {
        let err = |e: crate::board::BoardError| e.to_string();
        if self
            .board
            .unresolved_attempt_reported(&attempt.card_id, &attempt.id)
            .map_err(err)?
        {
            return Ok(());
        }
        let card = self.board.card(&attempt.card_id).map_err(err)?;
        let (heading, message) = if card.status == CardStatus::Running {
            (
                "Running card needs a release",
                format!(
                    "\"{}\" is still Running. {why}, so the attempt stays open. Inspect it, then release the card.",
                    card.title
                ),
            )
        } else {
            (
                "Stopped card keeps an open attempt",
                format!(
                    "\"{}\" stopped. {why}, so the attempt stays open and the card cannot run again. Inspect it, then release the card.",
                    card.title
                ),
            )
        };
        self.notifications.append(
            NotificationKind::Warning,
            heading,
            &message,
            Some(&card.id),
            None,
        )?;
        self.board
            .record_unresolved_attempt(&card.id, &attempt.id)
            .map_err(err)
    }

    /// The sessions that the run of this attempt recorded, and their
    /// subagents. A reviewer or a child card's session is never one of them.
    fn attempt_sessions(
        &self,
        attempt: &crate::board::Attempt,
    ) -> Result<Vec<crate::sessions::Session>, String> {
        let err = |e: crate::board::BoardError| e.to_string();
        let mut ids = self
            .board
            .autonomous_run_sessions(&attempt.id)
            .map_err(err)?;
        ids.extend(self.board.run_session(&attempt.id).map_err(err)?);
        Ok(self
            .sessions
            .list(None)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|s| {
                s.card_id.as_deref() == Some(attempt.card_id.as_str())
                    && (ids.contains(&s.id)
                        || s.parent_id.as_ref().is_some_and(|p| ids.contains(p)))
            })
            .collect())
    }

    fn stopped_by_operator(&self, attempt: &crate::board::Attempt) -> Result<bool, String> {
        Ok(self
            .attempt_sessions(attempt)?
            .iter()
            .any(|s| s.status == crate::sessions::SessionStatus::Stopped))
    }

    /// The caller has proved that the worker of this attempt cannot write.
    pub(super) fn settle_attempt(
        &self,
        attempt: &crate::board::Attempt,
        reason: &str,
        error: Option<&str>,
    ) -> Result<bool, String> {
        use crate::sessions::SessionStatus;
        // Read the sessions as late as possible: the operator can stop one
        // while the caller waits. The board transaction checks the record.
        let sessions = self.attempt_sessions(attempt)?;
        if sessions.iter().any(|s| s.status == SessionStatus::Stopped) {
            return Ok(false);
        }
        let session = sessions.iter().find(|s| s.parent_id.is_none());
        let ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
        if !self
            .board
            .settle_unknown_attempt(attempt, session.map(|s| s.id.as_str()), reason, error, &ids)
            .map_err(|e| e.to_string())?
        {
            return Ok(false);
        }
        // The request is not sent again, so say that its text can be lost.
        if self
            .board
            .sent_forge_text(&attempt.id)
            .map_err(|e| e.to_string())?
        {
            self.notifications.append(
                crate::notifications::NotificationKind::Warning,
                "Forge feedback may be unread",
                "The run stopped at an unknown point after it sent forge feedback to a model. No run may have read it. Entropy does not send the request again. Check the card activity.",
                Some(&attempt.card_id),
                None,
            )?;
        }
        super::reconcile(self)?;
        if let Some(worker) = self
            .lifecycle
            .run_for_attempt(&attempt.id)
            .map_err(|e| e.to_string())?
        {
            if self
                .lifecycle
                .needs_terminal(&worker.id)
                .map_err(|e| e.to_string())?
            {
                self.lifecycle
                    .terminal(&worker.id, crate::lifecycle::TerminalKind::Blocked)
                    .map_err(|e| e.to_string())?;
            }
        }
        self.resources.end_card(&attempt.card_id)?;
        for session in sessions {
            if matches!(
                session.status,
                SessionStatus::Running | SessionStatus::Waiting
            ) {
                self.sessions
                    .set_status(&session.id, SessionStatus::Unknown)
                    .map_err(|e| e.to_string())?;
            }
        }
        let card = self
            .board
            .card(&attempt.card_id)
            .map_err(|e| e.to_string())?;
        let _ = self.notifications.append(
            NotificationKind::Blocked,
            "Attempt outcome unknown",
            &format!("\"{}\": {reason}", card.title),
            Some(&card.id),
            None,
        );
        Ok(true)
    }

    /// Settle the one-time claims and attempts that a stopped controller left.
    /// The caller holds the state directory alone: no thread or process of an
    /// earlier controller exists, and none of this one has started.
    pub(crate) fn recover_stopped_work(
        &self,
        proof: &Result<super::service_proof::Proof, super::service_proof::Reason>,
    ) -> Result<(), String> {
        for card in self
            .board
            .settle_orphaned_triage_claims()
            .map_err(|e| e.to_string())?
        {
            let _ = self.notifications.append(
                NotificationKind::Failed,
                "Automatic triage stopped",
                &format!(
                    "The controller stopped during automatic triage of \"{}\". Specify this card manually.",
                    card.title
                ),
                Some(&card.id),
                None,
            );
        }
        for (card_id, session, manual) in self
            .board
            .settle_orphaned_reviews()
            .map_err(|e| e.to_string())?
        {
            use crate::sessions::SessionStatus;
            if self
                .sessions
                .get(&session)
                .map_err(|e| e.to_string())?
                .is_some_and(|s| {
                    matches!(s.status, SessionStatus::Running | SessionStatus::Waiting)
                })
            {
                self.sessions
                    .set_status(&session, SessionStatus::Unknown)
                    .map_err(|e| e.to_string())?;
            }
            let card = self.board.card(&card_id).map_err(|e| e.to_string())?;
            let review = if manual { "manual" } else { "automatic" };
            let _ = self.notifications.append(
                NotificationKind::Failed,
                "Automatic review stopped",
                &format!(
                    "The controller stopped during the {review} review of \"{}\". Review this card manually.",
                    card.title
                ),
                Some(&card.id),
                None,
            );
        }
        for project in self.board.projects().map_err(|e| e.to_string())? {
            for card in self.board.cards(&project.id).map_err(|e| e.to_string())? {
                if card.status == CardStatus::Running {
                    if let Err(error) = self.recover_running_card(&card, proof) {
                        eprintln!("Could not recover running card {}: {error}", card.id);
                    }
                }
            }
        }
        self.report_stopped_cards()
    }

    /// A card that left Running can still have an open attempt, for example
    /// when the controller stopped before the worker ended. Report each one,
    /// so that the operator can release it. Nothing closes here.
    fn report_stopped_cards(&self) -> Result<(), String> {
        let err = |e: crate::board::BoardError| e.to_string();
        for (card, attempt) in self.board.open_attempts().map_err(err)? {
            // Recipes and best-of runs keep their own recovery rules.
            if card.status == CardStatus::Running
                || card.recipe.is_some()
                || self.board.best_of_active(&card.id).map_err(err)?
                || self
                    .board
                    .best_of_known(&card.id, &attempt.id)
                    .map_err(err)?
            {
                continue;
            }
            if let Err(error) = self.report_left_open(
                &attempt,
                "The controller cannot prove that its worker stopped after a restart",
            ) {
                eprintln!("Could not report the attempt of card {}: {error}", card.id);
            }
        }
        Ok(())
    }

    fn recover_running_card(
        &self,
        card: &crate::board::Card,
        proof: &Result<super::service_proof::Proof, super::service_proof::Reason>,
    ) -> Result<(), String> {
        let err = |e: crate::board::BoardError| e.to_string();
        // Recipes and best-of runs keep their own recovery rules.
        if card.recipe.is_some() || self.board.best_of_active(&card.id).map_err(err)? {
            return Ok(());
        }
        for attempt in self.board.attempts(&card.id).map_err(err)? {
            if attempt.finished_at.is_some()
                || self
                    .board
                    .best_of_known(&card.id, &attempt.id)
                    .map_err(err)?
                || self.stopped_by_operator(&attempt)?
            {
                continue;
            }
            // External workers and older attempts have no tracked state:
            // nothing proves that their worker ended. A confined command ends
            // with its controller. The service proof covers the others, also
            // an ACP agent, which is a child in the service control group.
            let tracked = self
                .board
                .has_open_tracked_attempt(&attempt.id)
                .map_err(err)?;
            let confined = self.board.run_confined(&attempt.id).map_err(err)?;
            if !tracked {
                self.report_left_open(
                    &attempt,
                    "The controller cannot prove that its worker stopped after a restart",
                )?;
                continue;
            }
            let ends_with_controller =
                confined == Some(true) && cfg!(any(target_os = "linux", target_os = "android"));
            let proven = || -> Result<bool, String> {
                let Ok(proof) = proof else { return Ok(false) };
                let used = super::service_proof::attempt_directories(self, &attempt)?;
                Ok(!used.is_empty() && used.iter().all(|directory| proof.covers(directory)))
            };
            if ends_with_controller || proven()? {
                self.settle_attempt(&attempt, STOPPED_CONTROLLER, None)?;
                continue;
            }
            let why = match confined {
                None => "The controller has no record of how this run was confined, so it cannot prove that its commands stopped",
                Some(false) => "This run could run commands outside the sandbox, so the controller cannot prove that they stopped",
                Some(true) => "This platform cannot prove that the worker commands stopped",
            };
            let why = match proof {
                Err(reason) => format!("{reason} {why}"),
                Ok(_)
                    if self
                        .board
                        .run_directory(&attempt.id)
                        .map_err(err)?
                        .is_none() =>
                {
                    format!("The controller has no record of the directory of this run. {why}")
                }
                Ok(_) => why.to_owned(),
            };
            self.report_left_open(&attempt, &why)?;
        }
        Ok(())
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
            let project = self
                .board
                .card(parent)
                .map_err(|e| e.to_string())?
                .project_id;
            let limit = self
                .overrides
                .get(parent)
                .map_err(|e| e.to_string())?
                .map(|override_| override_.auto_max_attempts)
                .filter(|bound| *bound > 0)
                .unwrap_or(3);
            if consecutive_failures(&self.board, parent)? >= limit
                || crate::forge::merged_base::following(&self.dir, &project)
            {
                return Ok(None);
            }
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
                true,
                |prepared| {
                    workers.spawn(move || crate::best_of::run(self, prepared));
                },
                |card, queued| crate::card_run::resume_phase(self, card, queued).map(Some),
            )
        })
    }

    pub(crate) fn spawn_queued_workers(self: &Arc<Self>) -> Result<Value, String> {
        self.drain_provider_queues_in(
            false,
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

    /// Drop head rows whose target is gone (a deleted schedule, a deleted or
    /// archived card). Such a row can never run, yet a head blocks every card
    /// admission and drain behind it on the same provider.
    pub(crate) fn prune_stale_queue_head(&self, provider_id: &str) -> Result<(), String> {
        while let Some(item) = self.queue.head(provider_id)? {
            let stale = match item.kind.as_str() {
                "schedule" => self.schedules.get(&item.target_id)?.is_none(),
                "card" => match self.board.card(&item.target_id) {
                    Ok(card) => card.status == CardStatus::Archived,
                    Err(crate::board::BoardError::NotFound(_)) => true,
                    Err(error) => return Err(error.to_string()),
                },
                _ => false,
            };
            if !stale || !self.queue.remove(&item.id)? {
                break;
            }
        }
        Ok(())
    }

    fn drain_provider_queues_in(
        &self,
        inline_phases: bool,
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
                self.prune_stale_queue_head(&provider_id)?;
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
                            inline: inline_phases,
                        },
                    )?;
                    let Some(outcome) = outcome else {
                        // The worker takes ownership of this head item.
                        report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                        break;
                    };
                    if matches!(
                        outcome.status.as_str(),
                        "waiting_on_model" | "waiting_on_integration" | "waiting_for_checkout"
                    ) {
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
                if let Some(item) = self
                    .queue
                    .head(&provider_id)?
                    .filter(|item| item.kind == "card")
                {
                    let card = match self.board.card(&item.target_id) {
                        Ok(card) => card,
                        Err(crate::board::BoardError::NotFound(_)) => {
                            self.queue.remove(&item.id)?;
                            continue;
                        }
                        Err(error) => return Err(error.to_string()),
                    };
                    if card.project_id != item.project_id
                        || card.recipe.is_some()
                        || !matches!(card.status, CardStatus::Draft | CardStatus::Ready)
                    {
                        self.queue.remove(&item.id)?;
                        continue;
                    }
                    let accepted = self.board.ready_scheduled_card(&card.id).and_then(|_| {
                        self.active_profile(&card.project_id, &card.owner_profile)?;
                        let project = self.board.project(&card.project_id)?;
                        if project.ssh_location.is_none()
                            && !self
                                .workspace_root(&project)?
                                .is_some_and(|path| path.is_dir())
                        {
                            return Err(AdmissionRefusal::permanent(
                                "the project has no enrolled directory",
                            ));
                        }
                        self.dispatch_card_in(&item.project_id, &card.id, None, Some(&item.id))
                    });
                    match accepted {
                        Ok(()) => {
                            self.queue.remove(&item.id)?;
                            report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                        }
                        Err(refusal) if refusal.temporary => {
                            report["deferred"] =
                                json!(report["deferred"].as_u64().unwrap_or(0) + 1);
                            break;
                        }
                        // The operator cancelled the row while it was being
                        // admitted: the card stays as it is.
                        Err(_) if !self.queue.contains(&item.id)? => continue,
                        Err(refusal) => {
                            self.board
                                .block_queued_refusal(
                                    &card.id,
                                    &crate::traces::TraceStore::redact(&refusal.reason),
                                )
                                .map_err(|error| error.to_string())?;
                            self.queue.remove(&item.id)?;
                            report["failed"] = json!(report["failed"].as_u64().unwrap_or(0) + 1);
                        }
                    }
                    continue;
                }
                match self.gate.try_acquire(&provider_id) {
                    Ok(probe) => drop(probe),
                    Err(_) => break,
                }
                let item = match self.queue.dequeue(&provider_id)? {
                    Some(item) => item,
                    None => break,
                };
                if item.kind == "card" {
                    // The queue head changed between inspection and dequeue.
                    self.queue.restore(&item)?;
                    break;
                }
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
                    "schedule" => self
                        .run_schedule_in(&item.target_id, Some(&provider_id))
                        .and_then(|run| {
                            if run.detail.starts_with("deferred") {
                                Err(format!("schedule {} deferred again", item.target_id))
                            } else if run.ok {
                                Ok(format!("schedule {} ran", item.target_id))
                            } else {
                                Ok(format!("schedule {} failed", item.target_id))
                            }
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

    /// Start controller runs for eligible cards. A served controller waits
    /// for admission, not for inference or the terminal handoff.
    pub fn tick(&self, project_id: &str) -> Result<TickReport, String> {
        self.tick_controller(project_id, None, None, None, true)
            .map(|(report, _)| report)
    }

    pub(crate) fn dispatch_card(
        &self,
        project_id: &str,
        card: &str,
        expected_profile: Option<&str>,
    ) -> Result<(), AdmissionRefusal> {
        self.dispatch_card_in(project_id, card, expected_profile, None)
    }

    fn dispatch_card_in(
        &self,
        project_id: &str,
        card: &str,
        expected_profile: Option<&str>,
        queue_head: Option<&str>,
    ) -> Result<(), AdmissionRefusal> {
        self.dispatch_target(project_id, card, expected_profile, queue_head, true)
    }

    /// Reserve and start one card with the dispatcher's own admission and
    /// the checkout fence, the path of a manual Run. `unattended` is false
    /// when the caller has already decided that this card may start.
    fn dispatch_target(
        &self,
        project_id: &str,
        card: &str,
        expected_profile: Option<&str>,
        queue_head: Option<&str>,
        unattended: bool,
    ) -> Result<(), AdmissionRefusal> {
        let (report, refusal) = self.tick_controller(
            project_id,
            Some(card),
            expected_profile,
            queue_head,
            unattended,
        )?;
        if report.reserved.iter().any(|id| id == card) {
            Ok(())
        } else {
            Err(refusal.unwrap_or_else(|| AdmissionRefusal::permanent("not eligible")))
        }
    }

    fn tick_controller(
        &self,
        project_id: &str,
        target: Option<&str>,
        expected_profile: Option<&str>,
        queue_head: Option<&str>,
        unattended: bool,
    ) -> Result<(TickReport, Option<AdmissionRefusal>), String> {
        self.tick_with(project_id, target, unattended, |card, attempt| {
            if let Some(owner) = self.dispatch_owner.get().and_then(std::sync::Weak::upgrade) {
                let (send, receive) = std::sync::mpsc::channel();
                let card = card.to_owned();
                let attempt = attempt.to_owned();
                let expected_profile = expected_profile.map(str::to_owned);
                let queue_head = queue_head.map(str::to_owned);
                std::thread::Builder::new()
                    .spawn(move || {
                        let started = Cell::new(false);
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            owner.run_dispatched_card(
                                &card,
                                &attempt,
                                expected_profile,
                                queue_head.as_deref(),
                                unattended,
                                &|| {
                                    started.set(true);
                                    let _ = send.send(Ok(()));
                                },
                            )
                        }));
                        settle_worker_end(&owner, &started, &send, &card, result);
                    })
                    .map_err(|error| {
                        AdmissionRefusal::waiting(format!(
                            "could not start a dispatch worker: {error}"
                        ))
                    })?;
                receive
                    .recv()
                    .map_err(|error| AdmissionRefusal::waiting(error.to_string()))?
            } else {
                self.run_dispatched_card(
                    card,
                    attempt,
                    expected_profile.map(str::to_owned),
                    queue_head,
                    unattended,
                    &|| {},
                )
            }
        })
    }

    /// Reserve work for a caller that implements the external-worker protocol.
    pub fn tick_external(&self, project_id: &str) -> Result<TickReport, String> {
        self.tick_with(project_id, None, true, |card, attempt| {
            self.reserve_card(project_id, card, attempt)?
                .then_some(())
                .ok_or_else(|| AdmissionRefusal::waiting("no longer eligible"))
        })
        .map(|(report, _)| report)
    }

    pub(super) fn tick_for(
        &self,
        project_id: &str,
        tracked: &str,
        unattended: bool,
        claim: &std::cell::OnceCell<String>,
    ) -> Result<(TickReport, Option<String>), String> {
        let mut claimed = None;
        let (report, _) =
            self.tick_with(project_id, Some(tracked), unattended, |card, attempt| {
                if !self.reserve_agent_card(
                    project_id,
                    card,
                    attempt,
                    None,
                    unattended,
                    Some(claim),
                )? {
                    return Err(AdmissionRefusal::waiting("no longer eligible"));
                }
                claimed = Some(attempt.to_owned());
                Ok(())
            })?;
        Ok((report, claimed))
    }

    fn tick_with(
        &self,
        project_id: &str,
        target: Option<&str>,
        unattended: bool,
        mut start: impl FnMut(&str, &str) -> Result<(), AdmissionRefusal>,
    ) -> Result<(TickReport, Option<AdmissionRefusal>), String> {
        let reconciled = self.reconcile_before_dispatch(|_| ("unchanged".to_string(), false))?;
        crate::spending::refresh_pauses(self, project_id)?;
        let decisions = self
            .dispatcher
            .plan_for(project_id, target, !unattended)
            .map_err(|e| e.to_string())?;
        let mut reserved = Vec::new();
        let mut waiting = HashMap::new();
        let mut target_refusal = None;
        let mut record = |card_id: String, refusal: AdmissionRefusal| {
            waiting.insert(card_id.clone(), refusal.reason.clone());
            if target == Some(card_id.as_str()) {
                target_refusal = Some(refusal);
            }
        };
        for decision in decisions {
            // The preview budgets slots for planned cards. If one cannot
            // start, try the next card in that same order. The writer still
            // checks current capacity when it claims each attempt.
            let decision = match decision {
                Decision::Waiting {
                    card_id,
                    reason: WaitReason::CapacityFull { active, capacity },
                } if reserved.len() < capacity.saturating_sub(active) => {
                    Decision::candidate(card_id)
                }
                decision => decision,
            };
            match decision {
                // Cards that a merge just made Ready wait for the new base.
                Decision::Reserved { card_id, .. }
                    if crate::forge::merged_base::following(&self.dir, project_id) =>
                {
                    record(
                        card_id,
                        AdmissionRefusal::waiting("the project is being updated after a merge"),
                    );
                }
                Decision::Reserved {
                    card_id,
                    attempt_id,
                } => match start(&card_id, &attempt_id) {
                    Ok(()) => reserved.push(card_id),
                    Err(reason) => {
                        record(card_id, reason);
                    }
                },
                Decision::Waiting { card_id, reason } => {
                    let refusal = match reason {
                        WaitReason::NotReady(CardStatus::Running) => {
                            AdmissionRefusal::waiting("already running")
                        }
                        WaitReason::NotReady(status) => {
                            AdmissionRefusal::permanent(format!("not ready: {status:?}"))
                        }
                        WaitReason::UnfinishedDependencies(ids) => {
                            AdmissionRefusal::waiting(format!("waiting on {}", ids.join(",")))
                        }
                        WaitReason::AlreadyRunning => AdmissionRefusal::waiting("already running"),
                        WaitReason::AutonomousDispatch => {
                            AdmissionRefusal::waiting("waiting for autonomous dispatch")
                        }
                        WaitReason::CapacityFull { active, capacity } => AdmissionRefusal::waiting(
                            format!("capacity full {}/{capacity}", active + reserved.len()),
                        ),
                    };
                    record(card_id, refusal);
                }
            }
        }
        Ok((
            TickReport {
                reserved,
                waiting,
                reconciled,
            },
            target_refusal,
        ))
    }

    fn run_dispatched_card(
        &self,
        card: &str,
        attempt: &str,
        expected_profile: Option<String>,
        queue_head: Option<&str>,
        unattended: bool,
        reserved: &dyn Fn(),
    ) -> Result<(), AdmissionRefusal> {
        let max_attempts = self
            .overrides
            .get(card)
            .map_err(|error| error.to_string())?
            .map(|override_| override_.auto_max_attempts)
            .filter(|bound| *bound > 0)
            .unwrap_or(3);
        if consecutive_failures(&self.board, card)? >= max_attempts {
            return Err(AdmissionRefusal::permanent(
                "circuit breaker: consecutive failed runs",
            ));
        }
        let started = Cell::new(false);
        let outcome = super::execute::run_dispatched_card(
            self,
            card,
            attempt,
            expected_profile,
            queue_head,
            unattended,
            &|| {
                started.set(true);
                reserved();
            },
        )?;
        if !started.get() {
            let temporary = matches!(
                outcome.status.as_str(),
                "waiting_for_checkout"
                    | "waiting_on_model"
                    | "waiting_on_children"
                    | "waiting_on_integration"
                    | "waiting_for_admission"
                    | "waiting_for_resource"
            );
            return Err(AdmissionRefusal {
                temporary,
                reason: outcome.error.unwrap_or(outcome.status),
            });
        }
        self.apply_retry_limit(card, max_attempts, outcome)?;
        Ok(())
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
        unattended: bool,
        claimed: Option<&std::cell::OnceCell<String>>,
    ) -> Result<bool, String> {
        let Some(attempt) = self
            .dispatcher
            .claim_card_run(
                project,
                card,
                attempt,
                &self.lifecycle,
                model_phase,
                unattended,
            )
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        if let Some(claimed) = claimed {
            let _ = claimed.set(attempt.id.clone());
        }
        self.record_resumed_session(&attempt.id, model_phase)?;
        super::reconcile(self)?;
        self.record_reservation(card, &attempt)?;
        Ok(true)
    }

    fn record_resumed_session(
        &self,
        attempt: &str,
        model_phase: Option<&str>,
    ) -> Result<(), String> {
        if let Some(handoff) =
            model_phase.and_then(|intent| serde_json::from_str::<PhaseHandoff>(intent).ok())
        {
            self.board
                .record_run_session(attempt, &handoff.session_id)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(super) fn reserve_assembly_card(
        &self,
        project: &str,
        card: &str,
        attempt: &str,
    ) -> Result<bool, String> {
        let Some(attempt) = self
            .dispatcher
            .claim_assembly(project, card, attempt, &self.lifecycle)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        self.record_reservation(card, &attempt)?;
        Ok(true)
    }

    pub(super) fn reserve_autonomous_card(
        &self,
        project: &str,
        card: &str,
        attempt: &str,
        model_phase: Option<&str>,
        settings: &ProjectSettings,
        binding: &Pending,
        continuation: Option<(&str, &str)>,
        claimed: Option<&std::cell::OnceCell<String>>,
        split_base: Option<&super::split_base::SplitBase>,
    ) -> Result<bool, String> {
        self.reconcile_before_dispatch(|_| ("unchanged".to_string(), false))?;
        let Some(attempt) = self
            .dispatcher
            .claim_autonomous_card_run(
                project,
                card,
                attempt,
                &self.lifecycle,
                model_phase,
                settings,
                binding,
                continuation,
                split_base,
            )
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        if let Some(claimed) = claimed {
            let _ = claimed.set(attempt.id.clone());
        }
        self.record_resumed_session(&attempt.id, model_phase)?;
        super::reconcile(self)?;
        self.record_reservation(card, &attempt)?;
        Ok(true)
    }

    pub(super) fn reserve_review_rework(
        &self,
        attempt: &str,
        admission: &Admission,
        snapshot: &Snapshot,
        reviewer: &crate::sessions::Session,
        settings: &ProjectSettings,
        binding: &Pending,
        claimed: Option<&std::cell::OnceCell<String>>,
    ) -> Result<bool, String> {
        let Some(attempt) = self
            .dispatcher
            .claim_review_rework(
                attempt,
                &self.lifecycle,
                admission,
                snapshot,
                reviewer,
                settings,
                binding,
            )
            .map_err(|error| error.to_string())?
        else {
            return Ok(false);
        };
        if let Some(claimed) = claimed {
            let _ = claimed.set(attempt.id.clone());
        }
        super::reconcile(self)?;
        self.record_reservation(&admission.card_id, &attempt)?;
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
        // Any start ends a hold: the sweep skips held cards, so this is the
        // operator's own Run, Dispatch or schedule.
        self.board
            .release_auto_dispatch_hold(card)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
    use crate::agents::{AgentDefinition, AgentScope};
    use crate::auto_triage::decision::Decision;
    use crate::fixture::DisposableRepo;
    use crate::profiles::ProfileConfig;

    #[test]
    fn generic_tick_leaves_bound_auto_triage_for_the_scoped_worker() {
        let repo = DisposableRepo::new("generic-auto-triage");
        let c = Controller::open_fixture(&Controller::scratch("generic-auto-triage"), 1).unwrap();
        let project = c.board.create_project("Opted in").unwrap().id;
        crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
        let settings = ProjectSettings {
            auto_triage: true,
            ..Default::default()
        };
        c.board.set_project_settings(&project, &settings).unwrap();
        let auto = c
            .board
            .create_triage_card(&project, "Automatic", "Plan and verify", 9)
            .unwrap();
        let claim = c.board.claim_auto_triage(&auto).unwrap().unwrap();
        let spec = Decision::parse(
            r#"{"kind":"single","specification":{"goal":"Change addition","approach":"Edit app.rs","acceptance_checks":["Verify addition"]}}"#,
        )
        .unwrap();
        c.board.apply_auto_triage(&claim, &spec).unwrap();
        let manual = c
            .board
            .create_card(&project, "Manual", "Explicit operator task", 0, &[])
            .unwrap();
        c.board.ready(&manual.id).unwrap();
        let report = c.tick(&project).unwrap();
        assert_eq!(report.reserved, [manual.id.clone()]);
        assert_eq!(report.waiting[&auto.id], "waiting for autonomous dispatch");
        assert!(c.board.attempts(&manual.id).unwrap()[0]
            .finished_at
            .is_some());
        assert!(c.board.attempts(&auto.id).unwrap().is_empty());
        assert!(!c
            .reserve_card(&project, &auto.id, "attempt-generic-stale-plan")
            .unwrap());
        assert!(c.board.attempts(&auto.id).unwrap().is_empty());
        let (_, explicit) = c
            .tick_for(&project, &auto.id, false, &Default::default())
            .unwrap();
        assert!(explicit.is_some());
    }

    #[test]
    fn automatic_review_rework_seals_full_changes_with_a_new_worker_and_does_not_replay() {
        use crate::board::review::automation::{Admission, Projection};
        use crate::sessions::SessionStatus;
        let repo = DisposableRepo::new("automatic-review-rework");
        let root = Controller::scratch("automatic-review-rework");
        let c = Controller::open_fixture(&root, 1).unwrap();
        let project = c.board.create_project("Rework").unwrap().id;
        crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
        let reviewer = AgentDefinition {
            name: "rework-reviewer".into(),
            scope: AgentScope::Project(project.clone()),
            ..c.agents.global().unwrap()
        };
        c.agents.upsert(&reviewer).unwrap();
        let profile = c
            .save_profile(
                &project,
                None,
                ProfileConfig {
                    name: "Reviewer".into(),
                    agent: Some(reviewer.name),
                    ..Default::default()
                },
            )
            .unwrap();
        let settings = ProjectSettings {
            auto_triage: true,
            auto_review_profile: Some(profile.id.clone()),
            auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
            verification_command: Some("test -f app.rs && test -f parser.rs".into()),
            ..Default::default()
        };
        c.board.set_project_settings(&project, &settings).unwrap();
        let card = c
            .board
            .create_triage_card(&project, "Update files", "Update the fixture.", 0)
            .unwrap();
        let triage = c.board.claim_auto_triage(&card).unwrap().unwrap();
        c.board.apply_auto_triage(&triage, &Decision::parse(
            r#"{"kind":"single","specification":{"goal":"Update files","approach":"Edit the fixture","acceptance_checks":["Files exist"]}}"#
        ).unwrap()).unwrap();
        let edit = |old: &str, new: &str, path: &str| {
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "edit".into(),
                name: "attributed_edit".into(),
                arguments: json!({"path":path,"old_string":old,"new_string":new}),
            }])
        };
        let policies = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            edit("a + b", "a + b + 1", "app.rs"),
            edit("s.len()", "s.trim().len()", "parser.rs"),
            edit("a + b + 1", "a + b + 2", "app.rs"),
        ])));
        let pending = policies.clone();
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(move || {
                let next = pending.lock().unwrap().pop_front().unwrap();
                let mut replies = Vec::new();
                if pending.lock().unwrap().len() == 1 {
                    // The rework worker proposes an edit before applying it.
                    replies.push(ModelResponse::Text("I would trim the parser input.".into()));
                }
                replies.extend([next, ModelResponse::Text("Updated the fixture.".into())]);
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(replies))])
            })),
            ..Default::default()
        };
        let original = c
            .auto_sweep_project(&project, &settings, &policy)
            .unwrap()
            .remove(0);
        assert_eq!(original.status, "review", "{original:?}");
        let request = |admission: &Admission| {
            let session = c
                .sessions
                .create_auto_review(
                    &admission.reviewer.agent_name,
                    &project,
                    "Review",
                    &admission.reviewer.profile_id,
                )
                .unwrap();
            let claim = c
                .board
                .claim_auto_review(admission, &session)
                .unwrap()
                .unwrap();
            c.sessions
                .set_status(&session.id, SessionStatus::Completed)
                .unwrap();
            let session = c.sessions.get(&session.id).unwrap().unwrap();
            c.board.apply_auto_review(claim, admission, &session,
                r#"{"decision":"request_changes","rationale":"More evidence is needed.","findings":["Inspect and update the base fixture."]}"#,
            ).unwrap()
        };
        let first = c
            .board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
        assert_eq!(request(&first), Projection::ReworkPending);
        let mut stale = first.clone();
        stale.reviewer.fingerprint = "changed reviewer".into();
        assert!(c
            .run_autonomous_review_rework_using(&stale, &policy)
            .unwrap()
            .is_none());
        let busy = c
            .board
            .create_card(&project, "Unrelated capacity", "", 0, &[])
            .unwrap();
        c.board.ready(&busy.id).unwrap();
        assert!(c.reserve_card(&project, &busy.id, "unrelated",).unwrap());
        assert!(c
            .run_autonomous_review_rework_using(&first, &policy)
            .unwrap()
            .is_none());
        assert_eq!(c.board.attempts(&card.id).unwrap().len(), 1);
        c.release_card(&busy.id).unwrap();

        let second_outcome = c
            .run_autonomous_review_rework_using(&first, &policy)
            .unwrap()
            .unwrap();
        assert_eq!(second_outcome.status, "review", "{second_outcome:?}");
        let second = c
            .board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
        assert_ne!(first.attempt_id, second.attempt_id);
        assert_ne!(first.implementer_session, second.implementer_session);
        assert_eq!(
            second_outcome.checks["base_revision"],
            original.checks["base_revision"]
        );
        let app = repo.git(&["show", &format!("{}:app.rs", second.candidate_revision)]);
        assert!(
            app.status.success(),
            "{}",
            String::from_utf8_lossy(&app.stderr)
        );
        assert!(
            String::from_utf8_lossy(&app.stdout).contains("a + b + 1"),
            "{app:?}"
        );
        assert!(String::from_utf8(
            repo.git(&["show", &format!("{}:parser.rs", second.candidate_revision)])
                .stdout
        )
        .unwrap()
        .contains("s.trim().len()"));
        assert!(repo.read("parser.rs").contains("s.len()"));
        assert!(c
            .run_autonomous_review_rework_using(&first, &policy)
            .unwrap()
            .is_none());

        assert_eq!(request(&second), Projection::ReworkPending);
        let third_outcome = c
            .run_autonomous_review_rework_using(&second, &policy)
            .unwrap()
            .unwrap();
        assert_eq!(third_outcome.status, "review", "{third_outcome:?}");
        let third = c
            .board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
        assert_eq!(request(&third), Projection::NeedsOperator);
        assert!(c
            .run_autonomous_review_rework_using(&third, &policy)
            .unwrap()
            .is_none());
        assert_eq!(c.board.attempts(&card.id).unwrap().len(), 3);
        assert!(policies.lock().unwrap().is_empty());
    }

    #[test]
    fn automatic_review_rework_cannot_cross_a_human_status_change_after_preview() {
        use crate::board::review::automation::Projection;
        use crate::sessions::SessionStatus;
        let repo = DisposableRepo::new("rework-human-race");
        let c = Controller::open_fixture(&Controller::scratch("rework-human-race"), 1).unwrap();
        let project = c.board.create_project("Rework").unwrap().id;
        crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
        let reviewer = AgentDefinition {
            name: "reviewer".into(),
            scope: AgentScope::Project(project.clone()),
            ..c.agents.global().unwrap()
        };
        c.agents.upsert(&reviewer).unwrap();
        let profile = c
            .save_profile(
                &project,
                None,
                ProfileConfig {
                    name: "Reviewer".into(),
                    agent: Some(reviewer.name),
                    ..Default::default()
                },
            )
            .unwrap();
        let settings = ProjectSettings {
            auto_triage: true,
            auto_review_profile: Some(profile.id.clone()),
            auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
            verification_command: Some("test -f app.rs".into()),
            ..Default::default()
        };
        c.board.set_project_settings(&project, &settings).unwrap();
        let card = c
            .board
            .create_triage_card(&project, "Update files", "Update the fixture.", 0)
            .unwrap();
        let claim = c.board.claim_auto_triage(&card).unwrap().unwrap();
        c.board.apply_auto_triage(&claim, &Decision::parse(r#"{"kind":"single","specification":{"goal":"Update files","approach":"Edit the fixture","acceptance_checks":["Files exist"]}}"#).unwrap()).unwrap();
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(|| {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "edit".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({"path":"app.rs","old_string":"a + b","new_string":"a + b + 1"}),
                    }]),
                    ModelResponse::Text("Updated.".into()),
                ]))])
            })),
            ..Default::default()
        };
        assert_eq!(
            c.auto_sweep_project(&project, &settings, &policy).unwrap()[0].status,
            "review"
        );
        let admission = c
            .board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
        let reviewer = c
            .sessions
            .create_auto_review(
                &admission.reviewer.agent_name,
                &project,
                "Review",
                &profile.id,
            )
            .unwrap();
        let claim = c
            .board
            .claim_auto_review(&admission, &reviewer)
            .unwrap()
            .unwrap();
        c.sessions
            .set_status(&reviewer.id, SessionStatus::Completed)
            .unwrap();
        let reviewer = c.sessions.get(&reviewer.id).unwrap().unwrap();
        assert_eq!(c.board.apply_auto_review(claim, &admission, &reviewer,
            r#"{"decision":"request_changes","rationale":"An edge case failed.","findings":["Check the addition."]}"#,
        ).unwrap(), Projection::ReworkPending);
        let preview = c.board.preview_review_rework(&admission).unwrap().unwrap();
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Ready);
        c.board.cancel(&card.id).unwrap();
        let pending = Pending {
            implementer: admission.implementer.clone(),
            reviewer: admission.reviewer.clone(),
            work_policy_stamp: admission.work_policy_stamp.clone(),
        };
        assert!(!c
            .reserve_review_rework(
                "stale-rework",
                &admission,
                &preview,
                &reviewer,
                &settings,
                &pending,
                None
            )
            .unwrap());
        assert!(c
            .board
            .autonomous_run_binding("stale-rework")
            .unwrap()
            .is_none());
        assert_eq!(c.board.attempts(&card.id).unwrap().len(), 1);
    }

    #[test]
    fn autonomous_sweep_runs_only_actionable_triage_in_an_enabled_project() {
        let repo = DisposableRepo::new("autonomous-dispatch");
        let c = Controller::open_fixture(&Controller::scratch("autonomous-dispatch"), 1).unwrap();
        let project = c.board.create_project("Enabled").unwrap().id;
        crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
        // This test covers the reviewer-bound path. Auto-dispatch has its own
        // tests, so it stays off here.
        let unbound = ProjectSettings {
            auto_triage: true,
            auto_dispatch: false,
            verification_command: Some("true".into()),
            ..Default::default()
        };
        c.board.set_project_settings(&project, &unbound).unwrap();
        let card = c
            .board
            .create_triage_card(&project, "Fix add", "Describe the addition", 2)
            .unwrap();
        let claim = c.board.claim_auto_triage(&card).unwrap().unwrap();
        let decision = Decision::parse(
            r#"{"kind":"single","specification":{"goal":"Change add","approach":"Edit app.rs","acceptance_checks":["A change is verified"]}}"#,
        )
        .unwrap();
        c.board.apply_auto_triage(&claim, &decision).unwrap();
        let manual_ready = c
            .board
            .create_card(&project, "Manual Ready", "", 3, &[])
            .unwrap();
        c.board.ready(&manual_ready.id).unwrap();
        let manual_todo = c
            .board
            .create_triage_card(&project, "Manual Todo", "", 3)
            .unwrap();
        c.board
            .specify_card(
                &manual_todo.id,
                "Manual work",
                "Review it",
                "Keep it queued",
            )
            .unwrap();
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(|| {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "fix".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({
                            "path": "app.rs",
                            "old_string": "a + b",
                            "new_string": "b + a"
                        }),
                    }]),
                    ModelResponse::Text("Updated addition.".into()),
                ]))])
            })),
            ..Default::default()
        };

        assert!(c
            .auto_sweep_project(&project, &unbound, &policy)
            .unwrap()
            .is_empty());
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);

        let reviewer = AgentDefinition {
            name: "reviewer".into(),
            soul_md: String::new(),
            system_prompt: "Review the candidate.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: Vec::new(),
            scope: AgentScope::Project(project.clone()),
        };
        c.agents.upsert(&reviewer).unwrap();
        let profile = c
            .save_profile(
                &project,
                None,
                ProfileConfig {
                    name: "Reviewer".into(),
                    agent: Some(reviewer.name.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut settings = ProjectSettings {
            auto_review_profile: Some(profile.id.clone()),
            auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
            ..unbound
        };
        c.board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    auto_triage: false,
                    ..settings.clone()
                },
            )
            .unwrap();
        assert!(c
            .auto_sweep_project(&project, &settings, &policy)
            .unwrap()
            .is_empty());
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
        c.board.set_project_settings(&project, &settings).unwrap();

        // Editing the approved reviewer invalidates its binding, even if
        // project settings are unchanged.
        c.agents.upsert(&reviewer).unwrap();
        assert!(c
            .auto_sweep_project(&project, &settings, &policy)
            .unwrap()
            .is_empty());
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
        settings.auto_review_binding =
            Some(c.auto_review_identity(&project, &profile.id).unwrap().2);
        c.board.set_project_settings(&project, &settings).unwrap();
        let same_agent = CardRunPolicy {
            agent: Some(reviewer),
            ..Default::default()
        };
        let refusal = c
            .auto_sweep_project(&project, &settings, &same_agent)
            .unwrap();
        assert_eq!(refusal[0].status, "blocked");
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
        assert!(c.board.attempts(&card.id).unwrap().is_empty());

        let outcomes = c.auto_sweep_project(&project, &settings, &policy).unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, "review", "{outcomes:?}");
        assert_eq!(outcomes[0].checks["regression"], "passed");
        assert!(outcomes[0].checks["candidate_revision"].is_string());
        let attempts = c.board.attempts(&card.id).unwrap();
        assert_eq!(attempts.len(), 1);
        assert!(attempts[0].finished_at.is_some());
        let admission = c
            .board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .expect("verified candidate must have its original worker binding");
        assert_eq!(admission.attempt_id, attempts[0].id);
        assert_eq!(
            admission.candidate_revision,
            outcomes[0].checks["candidate_revision"]
        );
        assert_eq!(admission.reviewer.profile_id, profile.id);
        assert_eq!(admission.implementer.profile_id, crate::profiles::GENERAL);
        assert_eq!(admission.implementer.agent_name, "worker");
        let sessions = c.sessions.card_sessions(&card.id).unwrap();
        assert_eq!(sessions, [admission.implementer_session.clone()]);
        assert_eq!(
            c.with_current_autonomous_review_worker_using(&admission, &policy, || Ok("current"))
                .unwrap(),
            Some("current"),
        );
        c.sessions
            .set_status(
                &admission.implementer_session,
                crate::sessions::SessionStatus::Waiting,
            )
            .unwrap();
        assert!(c
            .with_current_autonomous_review_worker_using(&admission, &policy, || Ok("current"))
            .unwrap()
            .is_none());
        c.sessions
            .set_status(
                &admission.implementer_session,
                crate::sessions::SessionStatus::Completed,
            )
            .unwrap();
        assert!(c.board.events(&card.id).unwrap().iter().any(|event| {
            event.kind == crate::dispatch::AUTONOMOUS_ATTEMPT_EVENT
                && event.detail == attempts[0].id
        }));
        assert_eq!(
            c.lifecycle
                .run_for_attempt(&attempts[0].id)
                .unwrap()
                .unwrap()
                .terminal,
            Some(crate::lifecycle::TerminalKind::Completed)
        );
        assert_eq!(
            c.board.card(&manual_ready.id).unwrap().status,
            CardStatus::Ready
        );
        assert!(c.board.attempts(&manual_ready.id).unwrap().is_empty());
        assert_eq!(
            c.board.card(&manual_todo.id).unwrap().status,
            CardStatus::Todo
        );
        assert!(c.board.attempts(&manual_todo.id).unwrap().is_empty());

        let named = AgentDefinition {
            name: "implementer".into(),
            ..c.agents.global().unwrap()
        };
        let named_policy = CardRunPolicy {
            agent: Some(named.clone()),
            ..policy
        };
        let named_card = c
            .board
            .create_triage_card(&project, "Named worker update", "", 2)
            .unwrap();
        let claim = c.board.claim_auto_triage(&named_card).unwrap().unwrap();
        c.board.apply_auto_triage(&claim, &decision).unwrap();
        let outcomes = c
            .auto_sweep_project(&project, &settings, &named_policy)
            .unwrap();
        assert_eq!(outcomes[0].status, "blocked");
        assert!(c.board.attempts(&named_card.id).unwrap().is_empty());
        c.agents.upsert_global(&named).unwrap();
        repo.write("app.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
        let outcomes = c
            .auto_sweep_project(&project, &settings, &named_policy)
            .unwrap();
        assert_eq!(outcomes[0].status, "review", "{outcomes:?}");
        let named_admission = c
            .board
            .autonomous_review_admission(&named_card.id)
            .unwrap()
            .unwrap();
        assert_eq!(named_admission.implementer.agent_name, "implementer");
        assert_eq!(named_admission.implementer.scope, AgentScope::Global);
        assert_ne!(
            named_admission.implementer.fingerprint,
            admission.implementer.fingerprint
        );
        assert_ne!(
            named_admission.implementer_session,
            admission.implementer_session
        );
        assert_eq!(
            c.with_current_autonomous_review_worker_using(&named_admission, &named_policy, || Ok(
                "current"
            ))
            .unwrap(),
            Some("current"),
        );
        c.agents.remove(&named.name, named.scope.clone()).unwrap();
        c.agents.upsert_global(&named).unwrap();
        assert!(c
            .with_current_autonomous_review_worker_using(&named_admission, &named_policy, || Ok(
                "stale"
            ))
            .unwrap()
            .is_none());

        c.board
            .request_changes(&card.id, "operator", "Wait for a manual retry.")
            .unwrap();
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Ready);
        assert!(c
            .auto_sweep_project(&project, &settings, &named_policy)
            .unwrap()
            .is_empty());
        assert_eq!(c.board.attempts(&card.id).unwrap().len(), 1);

        repo.write("app.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
        let manual = crate::card_run::run_card(&c, &manual_ready.id, &named_policy).unwrap();
        assert_eq!(manual.status, "review", "{manual:?}");
        let manual_attempt = &c.board.attempts(&manual_ready.id).unwrap()[0].id;
        assert!(c
            .board
            .autonomous_run_binding(manual_attempt)
            .unwrap()
            .is_none());
        assert!(c
            .board
            .autonomous_review_admission(&manual_ready.id)
            .unwrap()
            .is_none());
    }
}
