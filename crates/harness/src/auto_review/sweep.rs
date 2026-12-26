//! Review one verified autonomous attempt per pass.

use super::inference::{PreparedReview, ReviewError, NOT_CONNECTED};
use super::protocol::ReviewInput;
use crate::board::review::automation::{Admission, Preflight, StopReason};
use crate::board::{BoardError, CardStatus};
use crate::controller::Controller;
use crate::sessions::SessionStatus;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const SESSION_GOAL: &str = "Independent candidate review";
/// The wait after a review request that did not reach the reviewer. It doubles
/// with each further try of the attempt, up to the limit.
const UNSENT_DELAY: Duration = Duration::from_secs(300);
const UNSENT_DELAY_LIMIT: Duration = Duration::from_secs(3600);

struct Unsent {
    state: PathBuf,
    card: String,
    tries: u32,
}

/// The unsent review requests of each open attempt.
fn tries() -> MutexGuard<'static, HashMap<String, Unsent>> {
    static TRIES: OnceLock<Mutex<HashMap<String, Unsent>>> = OnceLock::new();
    TRIES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Count one unsent request and give the wait before the next one.
fn unsent_delay(state: &Path, card: &str, attempt: &str) -> Duration {
    let mut tries = tries();
    let unsent = tries.entry(attempt.to_owned()).or_insert_with(|| Unsent {
        state: state.to_owned(),
        card: card.to_owned(),
        tries: 0,
    });
    let delay = UNSENT_DELAY.saturating_mul(1 << unsent.tries.min(4));
    unsent.tries = unsent.tries.saturating_add(1);
    delay.min(UNSENT_DELAY_LIMIT)
}

/// Drop the retry state of an attempt that gets no further automatic review.
fn forget(attempt: &str) {
    tries().remove(attempt);
    delayed().remove(attempt);
}

/// Attempts whose review request was not sent, with the next time to try.
fn delayed() -> MutexGuard<'static, HashMap<String, Instant>> {
    static DELAYED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    DELAYED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One recovering review per project, independent of the provider permit.
struct BackgroundReviewGuard {
    controller: Arc<Controller>,
    project: String,
}

impl Drop for BackgroundReviewGuard {
    fn drop(&mut self) {
        self.controller
            .recovering_reviews
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.project);
    }
}

impl Controller {
    /// Start the project's eligible Ready cards. The server calls this on a
    /// timer; tests call it to run one pass.
    #[doc(hidden)]
    pub fn sweep_auto_work(&self) -> Result<(), String> {
        if self.on_phone() && !self.phone_runs.accepts() {
            return Ok(());
        }
        let policy = crate::card_run::CardRunPolicy::default();
        for project in self.board.projects().map_err(display)? {
            // One project's error does not stop the others, and a panic must
            // not end the timer thread.
            let swept = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.sweep_project_work(&project.id, &policy)
            }))
            .unwrap_or_else(|_| Err("The sweep of this project panicked.".into()));
            match swept {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => self.report_project_sweep_error(&project.id, &error),
            }
        }
        Ok(())
    }

    /// Log the error and tell the operator once per distinct error.
    fn report_project_sweep_error(&self, project: &str, error: &str) {
        eprintln!("Automatic work in project {project} failed: {error}");
        self.notify_project_once(
            project,
            &format!("Automatic work in this project failed: {error}"),
        );
    }

    /// Tell the operator once per distinct message and project.
    pub(crate) fn notify_project_once(&self, project: &str, message: &str) {
        self.notify_once(project, "Automatic dispatch needs attention", message, None);
    }

    pub(crate) fn notify_once(&self, key: &str, title: &str, message: &str, card: Option<&str>) {
        static SEEN: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<String, String>>,
        > = std::sync::OnceLock::new();
        let mut seen = SEEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen.get(key).map(String::as_str) == Some(message) {
            return;
        }
        seen.insert(key.to_owned(), message.to_owned());
        let _ = self.notifications.append(
            crate::notifications::NotificationKind::Warning,
            title,
            message,
            card,
            None,
        );
    }

    /// Returns true when a worker claimed a slot, so the pass should end.
    fn sweep_project_work(
        &self,
        project_id: &str,
        policy: &crate::card_run::CardRunPolicy,
    ) -> Result<bool, String> {
        let settings = self.board.project_settings(project_id).map_err(display)?;
        // Triaged work needs an approved reviewer. Auto-dispatch starts
        // every Ready card, with or without one.
        let reviewed = settings.auto_triage && settings.auto_review_profile.is_some();
        if !reviewed && !settings.auto_dispatch {
            return Ok(false);
        }
        // Before dispatch, so that this pass can start a retried card.
        if settings.auto_retry && settings.auto_dispatch {
            self.sweep_auto_retry(project_id, chrono::Utc::now())?;
        }
        // A pending rejection reserves its verified predecessor. Do not let
        // newly planned work take this project's only slot first.
        if settings.auto_review_profile.is_some() {
            for card in self.board.cards(project_id).map_err(display)? {
                if !matches!(card.status, CardStatus::Ready | CardStatus::Review) {
                    continue;
                }
                let Some(admission) = self
                    .board
                    .pending_auto_review_rework(&card.id)
                    .map_err(display)?
                else {
                    continue;
                };
                if card.status == CardStatus::Review {
                    self.board
                        .queue_pending_rework(&admission)
                        .map_err(display)?;
                }
                if self.run_autonomous_review_rework(&admission)?.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(self
            .auto_sweep_project_report(project_id, &settings, policy)?
            .claimed)
    }

    pub(crate) fn sweep_auto_review(self: &Arc<Self>) -> Result<(), String> {
        if self.on_phone() && !self.phone_runs.accepts() {
            return Ok(());
        }
        self.drop_closed_review_retries();
        for project in self.board.projects().map_err(display)? {
            let settings = self.board.project_settings(&project.id).map_err(display)?;
            if !settings.auto_triage || settings.auto_review_profile.is_none() {
                continue;
            }
            for card in self.board.cards(&project.id).map_err(display)? {
                if card.status != CardStatus::Review {
                    continue;
                }
                let Some(admission) = self
                    .board
                    .autonomous_review_admission(&card.id)
                    .map_err(display)?
                else {
                    continue;
                };
                // Read before the preflight: a background review that ends
                // between the two releases its claim, and its count must stay.
                let running = self
                    .recovering_reviews
                    .lock()
                    .map_err(display)?
                    .contains(&project.id);
                match self
                    .board
                    .preflight_auto_review(&admission)
                    .map_err(display)?
                {
                    Preflight::Ready(input) => {
                        if self.review_verified_attempt(&admission, &input)? {
                            return Ok(());
                        }
                    }
                    Preflight::NeedsOperator(reason) => {
                        self.board
                            .stop_auto_review(&admission, reason)
                            .map_err(display)?;
                        forget(&admission.attempt_id);
                    }
                    Preflight::AlreadyRecorded => {
                        // A running automatic review can still release its
                        // claim. Its count must stay.
                        if !running {
                            forget(&admission.attempt_id);
                        }
                    }
                    Preflight::Ineligible => {}
                }
            }
        }
        Ok(())
    }

    /// An attempt whose card left Review, or is gone, is not tried again.
    fn drop_closed_review_retries(&self) {
        let open: Vec<(String, String)> = tries()
            .iter()
            .filter(|(_, unsent)| unsent.state == self.dir)
            .map(|(attempt, unsent)| (attempt.clone(), unsent.card.clone()))
            .collect();
        for (attempt, card) in open {
            match self.board.card(&card) {
                Ok(card) if card.status == CardStatus::Review => {}
                Ok(_) | Err(BoardError::NotFound(_)) => forget(&attempt),
                // Not known: keep the count.
                Err(_) => {}
            }
        }
    }

    fn review_verified_attempt(
        self: &Arc<Self>,
        admission: &Admission,
        input: &ReviewInput,
    ) -> Result<bool, String> {
        if delayed()
            .get(&admission.attempt_id)
            .is_some_and(|until| Instant::now() < *until)
        {
            return Ok(false);
        }
        let bindings = self.with_current_autonomous_review_worker(admission, || {
            let settings = self
                .board
                .project_settings(&admission.project_id)
                .map_err(display)?;
            Ok(self
                .bound_auto_review_identity(&admission.project_id, &settings)
                .ok())
        })?;
        let Some(bindings) = bindings else {
            // The guard also gives nothing when the definitions changed. Stay
            // silent only when the admission itself moved on.
            let current = self
                .board
                .autonomous_review_admission(&admission.card_id)
                .map_err(display)?;
            if current.as_ref() == Some(admission) {
                self.review_waits(
                    admission,
                    "The reviewer or implementer settings changed after the run, or are not available.",
                );
            }
            return Ok(false);
        };
        let Some((profile, agent, fingerprint)) = bindings else {
            self.review_waits(admission, "The configured reviewer could not be loaded.");
            return Ok(false);
        };
        if fingerprint != admission.reviewer.fingerprint {
            self.stop_unavailable_review(admission, StopReason::ReviewerUnavailable)?;
            return Ok(false);
        }
        let prepared = match PreparedReview::prepare(self, admission, &profile, &agent, input) {
            Ok(prepared) => prepared,
            Err(ReviewError::Busy | ReviewError::Stale) => return Ok(false),
            Err(ReviewError::SensitiveEvidence) => {
                self.stop_unavailable_review(admission, StopReason::SensitiveEvidence)?;
                return Ok(false);
            }
            // Nothing was sent. A later pass or Run review can do the review.
            Err(error) => {
                self.review_waits(admission, &error.to_string());
                return Ok(false);
            }
        };
        if prepared.reconnect_enabled() {
            // Spawn before claiming: thread creation failure leaves the
            // candidate eligible and cannot strand a one-shot reservation.
            if !self
                .recovering_reviews
                .lock()
                .map_err(display)?
                .insert(admission.project_id.clone())
            {
                return Ok(false);
            }
            let guard = BackgroundReviewGuard {
                controller: Arc::clone(self),
                project: admission.project_id.clone(),
            };
            let admission = admission.clone();
            std::thread::Builder::new()
                .name("automatic-review".into())
                .spawn(move || {
                    if guard
                        .controller
                        .claim_and_run_review(&admission, prepared)
                        .is_err()
                    {
                        eprintln!("Automatic review in project {} failed.", guard.project);
                    }
                })
                .map_err(display)?;
            return Ok(true);
        }
        self.claim_and_run_review(admission, prepared)
    }

    fn claim_and_run_review(
        &self,
        admission: &Admission,
        prepared: PreparedReview,
    ) -> Result<bool, String> {
        // The definition lock may fence admission records, never model I/O.
        let reservation = self.with_current_autonomous_review_worker(admission, || {
            let session = self
                .sessions
                .create_auto_review(
                    &admission.reviewer.agent_name,
                    &admission.project_id,
                    SESSION_GOAL,
                    &admission.reviewer.profile_id,
                )
                .map_err(display)?;
            match self.board.claim_auto_review(admission, &session) {
                Ok(Some(claim)) => Ok(Some((session, claim))),
                Ok(None) => {
                    self.sessions
                        .set_status(&session.id, SessionStatus::Stopped)
                        .map_err(display)?;
                    Ok(None)
                }
                Err(error) => {
                    let _ = self.sessions.set_status(&session.id, SessionStatus::Failed);
                    Err(error.to_string())
                }
            }
        })?;
        let Some((session, claim)) = reservation.flatten() else {
            return Ok(false);
        };
        let current = self.with_current_autonomous_review_worker(admission, || {
            self.board
                .auto_review_claim_is_current(&claim)
                .map_err(display)
        });
        let mut unsent = false;
        let result = match current {
            Ok(Some(true)) => match prepared.admit(self, &claim, &session) {
                Ok(request) => request.run().inspect_err(|error| {
                    unsent = *error == ReviewError::Unavailable(NOT_CONNECTED);
                }),
                Err(error) => {
                    unsent = true;
                    Err(error)
                }
            },
            _ => Err(ReviewError::Stale),
        };
        let status = match &result {
            Ok(_) => SessionStatus::Completed,
            Err(error) if error.is_uncertain() => SessionStatus::Unknown,
            Err(ReviewError::Stale) => SessionStatus::Stopped,
            Err(_) => SessionStatus::Failed,
        };
        if let Err(error) = self.sessions.set_status(&session.id, status) {
            self.board.abandon_auto_review(claim).map_err(display)?;
            forget(&admission.attempt_id);
            return Err(error.to_string());
        }
        if let (true, Err(error)) = (unsent, &result) {
            if self
                .board
                .release_unsent_review(&admission.card_id, &admission.attempt_id, &session.id)
                .map_err(display)?
            {
                let delay = unsent_delay(&self.dir, &admission.card_id, &admission.attempt_id);
                delayed().insert(admission.attempt_id.clone(), Instant::now() + delay);
                self.review_waits(admission, &error.to_string());
                return Ok(true);
            }
        }
        // This attempt gets no further automatic request.
        forget(&admission.attempt_id);
        let Ok(verdict) = result else {
            self.board
                .finish_failed_review(claim, &result.unwrap_err().to_string())
                .map_err(display)?;
            return Ok(true);
        };

        // No approval can precede the durable terminal session. Revalidate
        // current definitions and the exact candidate inside Board CAS.
        let mut pending = Some(claim);
        let applied = self.with_current_autonomous_review_worker(admission, || {
            let terminal = self
                .sessions
                .get(&session.id)
                .map_err(display)?
                .filter(|session| session.status == SessionStatus::Completed)
                .ok_or("The reviewer session is not completed.")?;
            let claim = pending.take().expect("the callback is called only once");
            self.board
                .apply_auto_review(claim, admission, &terminal, &verdict)
                .map_err(display)
        });
        if let Some(claim) = pending {
            self.board.abandon_auto_review(claim).map_err(display)?;
        }
        applied.map(|_| true)
    }

    fn review_waits(&self, admission: &Admission, cause: &str) {
        let title = self
            .board
            .card(&admission.card_id)
            .map(|card| card.title)
            .unwrap_or_default();
        self.notify_once(
            &format!("review:{}", admission.card_id),
            "Automatic review waits",
            &format!(
                "Automatic review of \"{title}\" waits: {cause} You can also select Run review."
            ),
            Some(&admission.card_id),
        );
    }

    fn stop_unavailable_review(
        &self,
        admission: &Admission,
        reason: StopReason,
    ) -> Result<(), String> {
        self.board
            .stop_auto_review(admission, reason)
            .map_err(display)?;
        forget(&admission.attempt_id);
        Ok(())
    }
}

fn display(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests;
