//! Project run budget for card runs: model turns, minutes and recorded cost.
//!
//! Each limit works alone or with the others. A limit of 0 for minutes or
//! cost means "not used". Chat and goals have their own limits and do not use
//! this budget. The time limit covers the whole run and ends it through the
//! run's cancellation token, so it also stops a long tool call or model wait.
//! The turn limit counts the model turns of one run across its planner and
//! editor phases. The cost limit uses the recorded spend of the attempt.

use crate::sandbox::ProjectSettings;
use crate::subagents::Deadline;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunBudget {
    pub(crate) max_turns: usize,
    pub(crate) max_minutes: Option<u32>,
    pub(crate) max_cost_usd: Option<f64>,
    /// The turn limit came from a per-card override, not the project setting.
    /// Only the stop-reason wording depends on it.
    pub(crate) card_turn_limit: bool,
}

impl RunBudget {
    /// Unlimited card runs have no meter or project deadline. Other run
    /// types that reuse the finite settings do not inherit this card mode.
    pub(crate) fn for_card(
        settings: &ProjectSettings,
        row: Option<&crate::overrides::ExecutionOverride>,
    ) -> Option<Self> {
        let unlimited = row
            .and_then(|r| r.unlimited_run_budget)
            .unwrap_or(settings.unlimited_run_budget);
        (!unlimited)
            .then(|| Self::from_settings(settings).with_card_turns(row.and_then(|r| r.max_turns)))
    }

    pub(crate) fn from_settings(settings: &ProjectSettings) -> Self {
        Self {
            max_turns: settings.max_turns.max(1) as usize,
            max_minutes: settings.max_minutes.filter(|minutes| *minutes > 0),
            max_cost_usd: settings
                .max_cost_usd
                .filter(|cost| cost.is_finite() && *cost > 0.0),
            card_turn_limit: false,
        }
    }

    /// Replace the turn limit with a per-card override. None leaves the
    /// project limit in place.
    pub(crate) fn with_card_turns(mut self, turns: Option<u32>) -> Self {
        if let Some(turns) = turns {
            self.max_turns = (turns.max(1)) as usize;
            self.card_turn_limit = true;
        }
        self
    }

    pub(crate) fn turn_reason(&self) -> String {
        let source = if self.card_turn_limit {
            "card limit"
        } else {
            "project limit"
        };
        format!("stopped after {} model turns ({source})", self.max_turns)
    }

    /// The wall-clock limit of a run that started at `started`.
    pub(crate) fn deadline(&self, started: Instant) -> Option<Deadline> {
        let minutes = self.max_minutes?;
        let at = started.checked_add(Duration::from_secs(u64::from(minutes) * 60))?;
        Some(Deadline {
            at,
            reason: time_reason(minutes),
        })
    }

    pub(crate) fn cost_reason(limit: f64) -> String {
        format!("stopped at ${limit:.2} (project cost limit)")
    }
}

/// The deadline reason must be a `&'static str`. The set of distinct values
/// is small (one per saved limit), so each text is made once and kept.
fn time_reason(minutes: u32) -> &'static str {
    static REASONS: OnceLock<Mutex<BTreeMap<u32, &'static str>>> = OnceLock::new();
    let mut reasons = REASONS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reasons.entry(minutes).or_insert_with(|| {
        let unit = if minutes == 1 { "minute" } else { "minutes" };
        Box::leak(format!("stopped after {minutes} {unit} (project time limit)").into_boxed_str())
    })
}

/// The turn count of one card run. The planner and editor phases share it.
#[derive(Clone)]
pub struct RunMeter {
    pub(crate) budget: RunBudget,
    turns: Arc<AtomicUsize>,
}

/// An atomic turn reservation held for one in-flight model call. Uncommitted
/// guards release their slot on drop or explicit `.release()`.
pub(crate) struct TurnGuard {
    turns: Arc<AtomicUsize>,
    committed: bool,
}

impl TurnGuard {
    pub(crate) fn commit(mut self) {
        self.committed = true;
    }

    pub(crate) fn release(mut self) {
        if !self.committed {
            self.committed = true;
            let _ = self
                .turns
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
                    current.checked_sub(1)
                });
        }
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self
                .turns
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
                    current.checked_sub(1)
                });
        }
    }
}

impl RunMeter {
    pub(crate) fn new(budget: RunBudget) -> Self {
        Self {
            budget,
            turns: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn check_turns(&self) -> Result<(), String> {
        if self.turns.load(Ordering::SeqCst) >= self.budget.max_turns {
            return Err(self.budget.turn_reason());
        }
        Ok(())
    }

    /// Atomically reserve one turn against `max_turns`. Call `.commit()` when
    /// the turn completes (or `.release()` / drop on pre-send rejection).
    pub(crate) fn try_reserve_turn(&self) -> Result<TurnGuard, String> {
        self.turns
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
                (current < self.budget.max_turns).then_some(current + 1)
            })
            .map(|_| TurnGuard {
                turns: Arc::clone(&self.turns),
                committed: false,
            })
            .map_err(|_| self.budget.turn_reason())
    }

    #[cfg(test)]
    pub(crate) fn count_turn(&self) {
        self.turns.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_map_to_a_budget_and_zero_means_not_used() {
        let mut settings = ProjectSettings::default();
        let budget = RunBudget::from_settings(&settings);
        assert_eq!(budget.max_turns, 200);
        assert_eq!(budget.max_minutes, None);
        assert_eq!(budget.max_cost_usd, None);
        settings.max_minutes = Some(0);
        settings.max_cost_usd = Some(0.0);
        let budget = RunBudget::from_settings(&settings);
        assert_eq!((budget.max_minutes, budget.max_cost_usd), (None, None));
        assert!(budget.deadline(Instant::now()).is_none());
    }

    #[test]
    fn the_time_limit_is_a_deadline_with_its_own_reason() {
        let budget = RunBudget {
            max_turns: 10,
            max_minutes: Some(45),
            max_cost_usd: None,
            card_turn_limit: false,
        };
        let started = Instant::now();
        let deadline = budget.deadline(started).unwrap();
        assert_eq!(deadline.at, started + Duration::from_secs(45 * 60));
        assert_eq!(
            deadline.reason,
            "stopped after 45 minutes (project time limit)"
        );
        assert!(!deadline.reached());
        let one = RunBudget {
            max_minutes: Some(1),
            ..budget
        };
        assert_eq!(
            one.deadline(started).unwrap().reason,
            "stopped after 1 minute (project time limit)"
        );
    }

    #[test]
    fn the_turn_meter_stops_at_the_limit_and_names_it() {
        let meter = RunMeter::new(RunBudget {
            max_turns: 2,
            max_minutes: None,
            max_cost_usd: None,
            card_turn_limit: false,
        });
        assert!(meter.check_turns().is_ok());
        meter.count_turn();
        meter.clone().count_turn();
        assert_eq!(
            meter.check_turns().unwrap_err(),
            "stopped after 2 model turns (project limit)"
        );
    }

    #[test]
    fn a_per_card_turn_override_replaces_the_limit_and_names_the_card() {
        let settings = ProjectSettings::default();
        // No override leaves the project limit and its wording.
        let project = RunBudget::from_settings(&settings).with_card_turns(None);
        assert_eq!(project.max_turns, 200);
        assert!(!project.card_turn_limit);
        // An override replaces the limit and the stop reason says "card".
        let carded = RunBudget::from_settings(&settings).with_card_turns(Some(2));
        assert_eq!(carded.max_turns, 2);
        let meter = RunMeter::new(carded);
        meter.count_turn();
        meter.clone().count_turn();
        assert_eq!(
            meter.check_turns().unwrap_err(),
            "stopped after 2 model turns (card limit)"
        );
    }

    #[test]
    fn the_cost_reason_shows_the_limit() {
        assert_eq!(
            RunBudget::cost_reason(5.0),
            "stopped at $5.00 (project cost limit)"
        );
    }

    /// A deadline that has passed ends the run through its cancellation
    /// token, which the tool and model waits already poll.
    #[test]
    fn a_passed_time_limit_cancels_through_the_token() {
        let dir = crate::controller::Controller::scratch("run-budget-token");
        let controller = crate::controller::Controller::open_fixture(&dir, 1).unwrap();
        let budget = RunBudget {
            max_turns: 10,
            max_minutes: Some(30),
            max_cost_usd: None,
            card_turn_limit: false,
        };
        let started = Instant::now();
        let deadline = budget.deadline(started).unwrap();
        let project = controller.board.create_project("budget token").unwrap().id;
        let session = controller
            .sessions
            .create("agent", &project, "Run the budget test")
            .unwrap();
        let token = crate::subagents::Cancellation::new(&controller.sessions, &session.id);
        assert_eq!(token.clone().with_deadline(Some(deadline)).reason(), None);
        let passed = Deadline {
            at: Instant::now() - Duration::from_secs(1),
            ..deadline
        };
        assert_eq!(
            token.with_deadline(Some(passed)).reason(),
            Some("stopped after 30 minutes (project time limit)")
        );
    }

    #[test]
    fn parallel_subagents_cannot_overshoot_max_turns_via_toctou() {
        let meter = RunMeter::new(RunBudget {
            max_turns: 2,
            max_minutes: None,
            max_cost_usd: None,
            card_turn_limit: false,
        });
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let meter = meter.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    match meter.try_reserve_turn() {
                        Ok(guard) => {
                            guard.commit();
                            true
                        }
                        Err(_) => false,
                    }
                })
            })
            .collect();
        let successes = handles
            .into_iter()
            .filter_map(|handle| handle.join().unwrap().then_some(()))
            .count();
        assert_eq!(successes, 2, "exactly max_turns reservations must succeed");
    }
}
