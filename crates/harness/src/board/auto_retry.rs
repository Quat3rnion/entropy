//! Bounded automatic retry of blocked cards (project setting `auto_retry`).
//!
//! The run that fails records why in its outcome (`retry_class`), and only
//! where the code knows the cause. Reason text never decides. The retry is
//! the operator's Unblock: it sends no model request. A new attempt starts
//! through the normal dispatch.

use super::{best_of, board_io, Block, Board, BoardError, CardStatus};
use crate::agent::AgentError;
use crate::controller::Controller;
use crate::notifications::NotificationKind;
use crate::resource_guard::{HOLD_TIMEOUT, STOPPED};
use crate::run_budget::RunMeter;
use crate::sandbox::ProjectSettings;
use crate::verifier::{CheckOutcome, LOW_DISK};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[cfg(test)]
thread_local! {
    /// Test seam: runs after the candidate is read, before the unblock.
    static BEFORE_UNBLOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Why a run failed, when the code knows it. Every other failure has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RetryClass {
    /// Verification ran to the end and the candidate failed its check.
    ChecksFailed,
    /// The worker reached the project's model turn limit.
    TurnLimit,
    /// Verification did not finish for a reason outside the candidate. A
    /// model retry would not repeat the check alone, so this waits for the
    /// operator.
    VerificationUnfinished,
}

impl RetryClass {
    fn retried(self) -> bool {
        matches!(self, Self::ChecksFailed | Self::TurnLimit)
    }
}

/// Minutes to wait after the first, second and each later failure in a series.
const WAIT_MINUTES: [i64; 3] = [2, 10, 30];

fn wait_after(failures: u32) -> Duration {
    let index = (failures.max(1) as usize - 1).min(WAIT_MINUTES.len() - 1);
    Duration::minutes(WAIT_MINUTES[index])
}

pub(crate) fn turn_limit_class(error: &AgentError, meter: Option<&RunMeter>) -> Option<RetryClass> {
    let meter = meter.filter(|meter| !meter.budget.card_turn_limit)?;
    let reached = meter.check_turns().err()?;
    matches!(error, AgentError::Tool(message) if *message == reached)
        .then_some(RetryClass::TurnLimit)
}

/// Classify a check that did not pass.
///
/// Only the controller's own notices decide. Check output never does.
pub(crate) fn verification_class(
    candidate: CheckOutcome,
    notices: &[String],
) -> Option<RetryClass> {
    let interrupted = notices
        .iter()
        .any(|n| n == HOLD_TIMEOUT || n == STOPPED || n.starts_with(LOW_DISK));
    if interrupted {
        Some(RetryClass::VerificationUnfinished)
    } else {
        (candidate == CheckOutcome::Failed).then_some(RetryClass::ChecksFailed)
    }
}

pub(super) fn initialize(conn: &Connection) -> Result<(), BoardError> {
    // The row names the block event that a run outcome wrote.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS auto_retry_blocks (
             block_seq INTEGER PRIMARY KEY, card_id TEXT NOT NULL,
             attempt_id TEXT NOT NULL, class TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS auto_retry_blocks_card ON auto_retry_blocks(card_id);
         CREATE TABLE IF NOT EXISTS project_auto_retry (
             project_id TEXT PRIMARY KEY, mark INTEGER NOT NULL
         );",
    )
    .map_err(board_io)
}

/// An unreleased build kept the setting in `worker_settings`. Move it, one
/// time. Runs after the columns that the triggers on `projects` name exist.
pub(super) fn migrate(conn: &Connection) -> Result<(), BoardError> {
    const OLD: &str = "CASE WHEN json_valid(worker_settings)
        THEN json_type(worker_settings,'$.auto_retry') IS NOT NULL
            OR json_type(worker_settings,'$.auto_retry_mark') IS NOT NULL
        ELSE 0 END";
    let found: bool = conn
        .query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM projects WHERE {OLD})"),
            [],
            |row| row.get(0),
        )
        .map_err(board_io)?;
    if !found {
        return Ok(());
    }
    conn.execute_batch(&format!(
        "BEGIN IMMEDIATE;
         INSERT OR IGNORE INTO project_auto_retry
         SELECT id, COALESCE(json_extract(worker_settings,'$.auto_retry_mark'),
                             (SELECT COALESCE(MAX(seq), 0) FROM events))
         FROM projects WHERE CASE WHEN json_valid(worker_settings)
             THEN json_extract(worker_settings,'$.auto_retry') ELSE 0 END;
         UPDATE projects
         SET worker_settings=json_remove(worker_settings,'$.auto_retry','$.auto_retry_mark')
         WHERE {OLD};
         COMMIT;"
    ))
    .map_err(board_io)
}

/// Add the stored `auto_retry` switch and its mark to the settings.
pub(super) fn read_setting_in(
    conn: &Connection,
    project: &str,
    settings: &mut ProjectSettings,
) -> Result<(), BoardError> {
    let mark: Option<i64> = conn
        .query_row(
            "SELECT mark FROM project_auto_retry WHERE project_id=?1",
            [project],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)?;
    settings.auto_retry = mark.is_some();
    settings.auto_retry_mark = mark;
    Ok(())
}

/// `mark` is Some only while the setting is on.
pub(super) fn write_setting_in(
    conn: &Connection,
    project: &str,
    mark: Option<i64>,
) -> Result<(), BoardError> {
    match mark {
        Some(mark) => conn.execute(
            "INSERT INTO project_auto_retry VALUES (?1, ?2)
             ON CONFLICT(project_id) DO UPDATE SET mark=?2",
            params![project, mark],
        ),
        None => conn.execute(
            "DELETE FROM project_auto_retry WHERE project_id=?1",
            [project],
        ),
    }
    .map_err(board_io)?;
    Ok(())
}

/// The sequence of the newest board event.
pub(super) fn last_event_in(conn: &Connection) -> Result<i64, BoardError> {
    conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
        row.get(0)
    })
    .map_err(board_io)
}

/// The class of this failed outcome, when the project retries it.
pub(super) fn retryable_in(
    conn: &Connection,
    project: &str,
    attempt: &str,
    detail: &str,
) -> Result<Option<RetryClass>, BoardError> {
    let class = serde_json::from_str::<serde_json::Value>(detail)
        .ok()
        .and_then(|value| RetryClass::deserialize(&value["retry_class"]).ok())
        .filter(|class| class.retried());
    if class.is_none() {
        return Ok(None);
    }
    let settings = Board::read_project_configuration(conn, project)?.1;
    // A rework has its own limit and is not told why it failed.
    let rework: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM auto_review_rework_consumed WHERE successor=?1)",
            [attempt],
            |row| row.get(0),
        )
        .map_err(board_io)?;
    Ok(class.filter(|_| settings.auto_retry && settings.auto_dispatch && !rework))
}

/// Call in the transaction that just blocked the card.
pub(super) fn record_in(
    conn: &Connection,
    card: &str,
    attempt: &str,
    class: RetryClass,
) -> Result<(), BoardError> {
    let class = serde_json::to_value(class).map_err(|e| BoardError::Corrupt(e.to_string()))?;
    conn.execute(
        "INSERT OR IGNORE INTO auto_retry_blocks (block_seq, card_id, attempt_id, class)
         SELECT MAX(seq), ?1, ?2, ?3 FROM events WHERE card_id=?1 AND kind='card.blocked'",
        params![card, attempt, class.as_str()],
    )
    .map_err(board_io)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    card_id: String,
    attempt_id: String,
    class: RetryClass,
    block_seq: i64,
    blocked_at: DateTime<Utc>,
}

/// The card's retry, when its active block is the one that the outcome of
/// its latest attempt wrote, after the setting was turned on.
fn candidate_in(conn: &Connection, card: &str) -> Result<Option<Candidate>, BoardError> {
    let current = Board::card_in(conn, card)?;
    let settings = Board::read_project_configuration(conn, &current.project_id)?.1;
    let Some(mark) = settings.auto_retry_mark else {
        return Ok(None);
    };
    if !settings.auto_retry
        || !settings.auto_dispatch
        || current.status != CardStatus::Blocked
        || Board::auto_dispatch_held_in(conn, card)?
        || best_of::active(conn, card)?
    {
        return Ok(None);
    }
    let row: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT r.block_seq, r.attempt_id, r.class FROM auto_retry_blocks r
             WHERE r.card_id=?1 AND r.block_seq>?2
               AND r.block_seq=(SELECT MAX(seq) FROM events
                   WHERE card_id=?1 AND kind='card.blocked')
               AND r.attempt_id=(SELECT id FROM attempts WHERE card_id=?1
                   ORDER BY rowid DESC LIMIT 1)
               AND NOT EXISTS(SELECT 1 FROM attempts WHERE card_id=?1
                   AND json_extract(payload,'$.finished_at') IS NULL)",
            params![card, mark],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(board_io)?;
    let Some((block_seq, attempt_id, class)) = row else {
        return Ok(None);
    };
    let (at, detail): (String, String) = conn
        .query_row(
            "SELECT at, detail FROM events WHERE seq=?1",
            [block_seq],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(board_io)?;
    let recorded: Block =
        serde_json::from_str(&detail).map_err(|e| BoardError::Corrupt(e.to_string()))?;
    // A later block, such as the circuit breaker's, wins.
    let mut statement = conn
        .prepare("SELECT kind, created_at FROM blocks WHERE card_id=?1 AND active")
        .map_err(board_io)?;
    let active = statement
        .query_map([card], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(board_io)?;
    let same = matches!(active.as_slice(), [(kind, created)]
        if kind == recorded.kind.as_str()
            && created.parse::<DateTime<Utc>>().ok() == Some(recorded.created_at));
    if !same {
        return Ok(None);
    }
    Ok(Some(Candidate {
        card_id: card.into(),
        attempt_id,
        class: RetryClass::deserialize(&serde_json::Value::String(class))
            .map_err(|e| BoardError::Corrupt(e.to_string()))?,
        block_seq,
        blocked_at: at
            .parse()
            .map_err(|_| BoardError::Corrupt("event time".into()))?,
    }))
}

impl Board {
    fn auto_retry_candidate(&self, card: &str) -> Result<Option<Candidate>, BoardError> {
        candidate_in(&*self.lock()?, card)
    }

    /// Unblock as the operator does, once for this block. Returns None when
    /// the block is no longer eligible, else whether this is the first
    /// automatic retry since the card last passed.
    fn auto_retry_unblock(
        &self,
        expected: &Candidate,
        retry: u32,
        limit: u32,
    ) -> Result<Option<bool>, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let card = &expected.card_id;
        if candidate_in(&tx, card)?.as_ref() != Some(expected) {
            return Ok(None);
        }
        // An operator stop after the block wins over the retry. An Unblock
        // and a new block start again.
        let stopped: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE card_id=?1 AND kind=?2 AND seq>?3)",
                params![card, super::SESSION_STOPPED, expected.block_seq],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        if stopped {
            return Ok(None);
        }
        let last: Option<String> = tx
            .query_row(
                "SELECT kind FROM events WHERE card_id=?1 AND (kind='auto_retry.unblocked'
                   OR (kind='attempt.run_outcome' AND json_valid(detail)
                       AND json_extract(detail,'$.error') IS NULL))
                 ORDER BY seq DESC LIMIT 1",
                [card],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        Self::unblock_card_in(&tx, card)?;
        Self::event(
            &tx,
            card,
            "auto_retry.unblocked",
            &json!({
                "attempt_id": expected.attempt_id,
                "retry_class": expected.class,
                "retry": retry,
                "limit": limit,
                "block_seq": expected.block_seq,
            })
            .to_string(),
        )?;
        tx.commit().map_err(board_io)?;
        Ok(Some(last.as_deref() != Some("auto_retry.unblocked")))
    }
}

impl Controller {
    /// One retry step for a project. `now` is the clock of the wait schedule.
    #[doc(hidden)]
    pub fn sweep_auto_retry(&self, project: &str, now: DateTime<Utc>) -> Result<(), String> {
        let settings = self
            .board
            .project_settings(project)
            .map_err(|e| e.to_string())?;
        if !settings.auto_retry || !settings.auto_dispatch {
            return Ok(());
        }
        for card in self.board.cards(project).map_err(|e| e.to_string())? {
            if card.status != CardStatus::Blocked || card.recipe.is_some() {
                continue;
            }
            if let Err(error) = self.retry_card(&card, now) {
                eprintln!("Automatic retry of card {} failed: {error}", card.id);
            }
        }
        Ok(())
    }

    fn retry_card(&self, card: &super::Card, now: DateTime<Utc>) -> Result<(), String> {
        let err = |e: BoardError| e.to_string();
        let Some(candidate) = self.board.auto_retry_candidate(&card.id).map_err(err)? else {
            return Ok(());
        };
        let limit = self
            .overrides
            .get(&card.id)
            .map_err(|e| e.to_string())?
            .map(|row| row.auto_max_attempts)
            .filter(|bound| *bound > 0)
            .unwrap_or(3);
        let failures = crate::card_run_lifecycle::consecutive_failures(&self.board, &card.id)?;
        if failures == 0
            || failures >= limit
            || now < candidate.blocked_at + wait_after(failures)
            || self
                .board
                .pending_auto_review_rework(&card.id)
                .map_err(err)?
                .is_some()
            || self.attempt_was_stopped(&card.id, &candidate.attempt_id)?
        {
            return Ok(());
        }
        #[cfg(test)]
        if let Some(hook) = BEFORE_UNBLOCK.with_borrow_mut(Option::take) {
            hook();
        }
        if self
            .board
            .auto_retry_unblock(&candidate, failures, limit)
            .map_err(err)?
            == Some(true)
        {
            let _ = self.notifications.append(
                NotificationKind::Warning,
                "Automatic retry",
                &format!(
                    "\"{}\": a failed attempt is retried automatically. If the retries do not succeed, you get a Circuit breaker notification.",
                    card.title
                ),
                Some(&card.id),
                None,
            );
        }
        Ok(())
    }

    /// True when the operator stopped a session of this attempt.
    fn attempt_was_stopped(&self, card: &str, attempt: &str) -> Result<bool, String> {
        let err = |e: BoardError| e.to_string();
        let mut ids = self.board.autonomous_run_sessions(attempt).map_err(err)?;
        ids.extend(self.board.run_session(attempt).map_err(err)?);
        Ok(self
            .sessions
            .list(None)
            .map_err(|e| e.to_string())?
            .iter()
            .any(|session| {
                session.card_id.as_deref() == Some(card)
                    && session.status == crate::sessions::SessionStatus::Stopped
                    && (ids.contains(&session.id)
                        || session.parent_id.as_ref().is_some_and(|p| ids.contains(p)))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{Attempt, BlockKind};
    use std::sync::Arc;

    struct Fixture {
        controller: Arc<Controller>,
        project: String,
    }

    impl Fixture {
        fn new() -> Self {
            let controller =
                Arc::new(Controller::open_fixture(&Controller::scratch("retry-unit"), 1).unwrap());
            let project = controller.board.create_project("retry").unwrap().id;
            let fixture = Self {
                controller,
                project,
            };
            fixture.setting(true);
            fixture
        }

        fn setting(&self, on: bool) {
            let board = &self.controller.board;
            let mut settings = board.project_settings(&self.project).unwrap();
            settings.auto_retry = on;
            board
                .set_project_settings(&self.project, &settings)
                .unwrap();
        }

        /// A card with a running attempt.
        fn running(&self) -> Attempt {
            let board = &self.controller.board;
            let card = board
                .create_card(&self.project, "card", "", 0, &[])
                .unwrap()
                .id;
            board.ready(&card).unwrap();
            board.mark_running(&card).unwrap();
            let attempt = Attempt {
                id: uuid::Uuid::new_v4().to_string(),
                card_id: card,
                reserved_at: Utc::now(),
                finished_at: None,
            };
            board.insert_attempt(&attempt).unwrap();
            attempt
        }

        fn fail(&self, attempt: &Attempt, class: Option<&str>) {
            let mut detail = json!({"attempt_id": attempt.id, "instructions": [],
                "error": "verification did not pass", "files_changed": "", "failed_checks": []});
            if let Some(class) = class {
                detail["retry_class"] = json!(class);
            }
            self.controller
                .board
                .finish_card_run(&attempt.id, &detail.to_string(), Some("failed"), None)
                .unwrap();
        }

        fn retried(&self, attempt: &Attempt) -> bool {
            self.controller
                .sweep_auto_retry(&self.project, Utc::now() + Duration::days(1))
                .unwrap();
            self.controller.board.card(&attempt.card_id).unwrap().status == CardStatus::Ready
        }
    }

    #[test]
    fn only_a_classed_outcome_is_retried() {
        let f = Fixture::new();
        for (class, expected) in [
            (Some("checks_failed"), true),
            (Some("turn_limit"), true),
            (Some("verification_unfinished"), false),
            (Some("something_else"), false),
            (None, false),
        ] {
            let attempt = f.running();
            f.fail(&attempt, class);
            assert_eq!(f.retried(&attempt), expected, "{class:?}");
        }
    }

    #[test]
    fn an_unknown_outcome_is_never_retried() {
        let f = Fixture::new();
        let attempt = f.running();
        assert!(f
            .controller
            .board
            .settle_unknown_attempt(&attempt, None, "Inspect the kept edits.", None, &[])
            .unwrap());
        assert!(!f.retried(&attempt));
    }

    #[test]
    fn a_hold_an_operator_block_and_a_rework_win_over_the_retry() {
        let f = Fixture::new();
        let held = f.running();
        f.fail(&held, Some("checks_failed"));
        f.controller
            .board
            .hold_auto_dispatch(&held.card_id)
            .unwrap();
        assert!(!f.retried(&held));

        // The circuit breaker adds its block without a block event.
        let broken = f.running();
        f.fail(&broken, Some("checks_failed"));
        f.controller
            .board
            .force_block(&broken.card_id, BlockKind::Capability, "circuit breaker")
            .unwrap();
        assert!(!f.retried(&broken));

        let rework = f.running();
        f.controller
            .board
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO auto_review_rework_consumed VALUES ('predecessor', ?1)",
                [&rework.id],
            )
            .unwrap();
        f.fail(&rework, Some("checks_failed"));
        assert!(!f.retried(&rework));
    }

    #[test]
    fn auto_dispatch_off_stops_the_retry() {
        let f = Fixture::new();
        let attempt = f.running();
        f.fail(&attempt, Some("checks_failed"));
        let board = &f.controller.board;
        let mut settings = board.project_settings(&f.project).unwrap();
        settings.auto_dispatch = false;
        board.set_project_settings(&f.project, &settings).unwrap();
        assert!(!f.retried(&attempt));
    }

    #[test]
    fn the_mark_moves_only_when_the_setting_is_turned_on() {
        let f = Fixture::new();
        let attempt = f.running();
        f.fail(&attempt, Some("checks_failed"));
        // Saving an enabled setting again does not move the mark.
        f.setting(true);
        assert!(f.retried(&attempt));
        let attempt = f.running();
        f.fail(&attempt, Some("checks_failed"));
        f.setting(false);
        f.setting(true);
        assert!(!f.retried(&attempt));
    }

    #[test]
    fn a_class_needs_the_cause_that_the_code_knows() {
        use crate::run_budget::{RunBudget, RunMeter};
        let settings = crate::sandbox::ProjectSettings {
            max_turns: 1,
            ..Default::default()
        };
        let meter = RunMeter::new(RunBudget::from_settings(&settings));
        let limit = AgentError::Tool(meter.budget.turn_reason());
        // The same text before the limit is reached is another error.
        assert_eq!(turn_limit_class(&limit, Some(&meter)), None);
        meter.count_turn();
        assert_eq!(
            turn_limit_class(&limit, Some(&meter)),
            Some(RetryClass::TurnLimit)
        );
        for error in [
            AgentError::Tool("model request failed: stream ended".into()),
            AgentError::DeniedWriteLoop(meter.budget.turn_reason()),
            AgentError::Panicked(meter.budget.turn_reason()),
            AgentError::NoEdits,
        ] {
            assert_eq!(turn_limit_class(&error, Some(&meter)), None, "{error}");
        }
        let card = RunMeter::new(RunBudget::from_settings(&settings).with_card_turns(Some(1)));
        card.count_turn();
        let limit = AgentError::Tool(card.budget.turn_reason());
        assert_eq!(turn_limit_class(&limit, Some(&card)), None);

        let none: &[String] = &[];
        assert_eq!(
            verification_class(CheckOutcome::Failed, none),
            Some(RetryClass::ChecksFailed)
        );
        assert_eq!(verification_class(CheckOutcome::NotRun, none), None);
        let low = format!("{LOW_DISK}: 1 MiB free");
        for notice in [HOLD_TIMEOUT, STOPPED, &low] {
            assert_eq!(
                verification_class(CheckOutcome::Failed, &[notice.into()]),
                Some(RetryClass::VerificationUnfinished)
            );
        }
    }

    fn session(f: &Fixture, attempt: &Attempt) -> String {
        let card = f.controller.board.card(&attempt.card_id).unwrap();
        let session = f
            .controller
            .sessions
            .create_card_profile("worker", &card)
            .unwrap();
        crate::card_run_lifecycle::start_in(&f.controller.board.lock().unwrap(), &attempt.id)
            .unwrap();
        f.controller
            .board
            .record_run_session(&attempt.id, &session.id)
            .unwrap();
        session.id
    }

    #[test]
    fn a_stop_between_the_read_and_the_unblock_wins() {
        let f = Fixture::new();
        let attempt = f.running();
        let session = session(&f, &attempt);
        f.fail(&attempt, Some("checks_failed"));
        let c = f.controller.clone();
        BEFORE_UNBLOCK.set(Some(Box::new(move || {
            c.sessions.stop(&session, None).unwrap();
        })));
        assert!(!f.retried(&attempt));
        assert!(!f.retried(&attempt));
        let events = f.controller.board.events(&attempt.card_id).unwrap();
        assert!(events.iter().all(|e| e.kind != "auto_retry.unblocked"));
    }

    #[test]
    fn a_stop_of_an_earlier_attempt_does_not_block_later_retries() {
        let f = Fixture::new();
        let first = f.running();
        let stopped = session(&f, &first);
        f.controller.sessions.stop(&stopped, None).unwrap();
        f.fail(&first, Some("checks_failed"));
        assert!(!f.retried(&first));
        let board = &f.controller.board;
        board.unblock_card(&first.card_id).unwrap();
        board.mark_running(&first.card_id).unwrap();
        let second = Attempt {
            id: uuid::Uuid::new_v4().to_string(),
            ..first.clone()
        };
        board.insert_attempt(&second).unwrap();
        f.fail(&second, Some("checks_failed"));
        assert!(f.retried(&second));
    }

    #[test]
    fn the_stored_settings_keep_the_field_set_of_the_previous_release() {
        let f = Fixture::new();
        // Save another setting, so that the column has a value.
        let mut settings = f.controller.board.project_settings(&f.project).unwrap();
        settings.plan_mode = true;
        f.controller
            .board
            .set_project_settings(&f.project, &settings)
            .unwrap();
        let stored: String = f
            .controller
            .board
            .lock()
            .unwrap()
            .query_row(
                "SELECT worker_settings FROM projects WHERE id=?1",
                [&f.project],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!stored.contains("auto_retry"), "{stored}");
        assert!(
            f.controller
                .board
                .project_settings(&f.project)
                .unwrap()
                .auto_retry
        );
    }

    #[test]
    fn a_value_in_the_old_place_moves_once() {
        let f = Fixture::new();
        f.setting(false);
        let path = f.controller.dir.join("board.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE projects SET worker_settings=json_set(COALESCE(worker_settings,'{}'),
                     '$.auto_retry', json('true'), '$.auto_retry_mark', 7) WHERE id=?1",
                [&f.project],
            )
            .unwrap();
        let board = Board::open(&path).unwrap();
        let settings = board.project_settings(&f.project).unwrap();
        assert!(settings.auto_retry);
        assert_eq!(settings.auto_retry_mark, Some(7));
        let stored: String = board
            .lock()
            .unwrap()
            .query_row(
                "SELECT worker_settings FROM projects WHERE id=?1",
                [&f.project],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!stored.contains("auto_retry"), "{stored}");
    }

    #[test]
    fn a_toggle_leaves_a_triage_claim_and_a_confinement_record_valid() {
        let f = Fixture::new();
        f.setting(false);
        let board = &f.controller.board;
        let card = board
            .create_triage_card(&f.project, "Update", "", 0)
            .unwrap();
        let expected = board.project_settings(&f.project).unwrap();
        let claim = board.claim_auto_triage(&card).unwrap().unwrap();
        for on in [true, false, true] {
            f.setting(on);
            let db = board.lock().unwrap();
            let invalidated: i64 = db
                .query_row(
                    "SELECT COALESCE(SUM(invalidated), 0) FROM auto_triage_claims",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let epochs: i64 = db
                .query_row(
                    "SELECT COALESCE(SUM(epoch), 0) FROM auto_review_project_epoch",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            drop(db);
            assert_eq!((invalidated, epochs), (0, 0), "on: {on}");
            assert!(board
                .auto_triage_claim_is_current(&claim, &expected)
                .unwrap());
        }
    }

    #[test]
    fn the_wait_grows_and_then_stays() {
        let minutes: Vec<_> = (1..=4).map(|n| wait_after(n).num_minutes()).collect();
        assert_eq!(minutes, [2, 10, 30, 30]);
    }
}
