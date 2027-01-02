use crate::board::{Board, BoardError, CardStatus};
use crate::effect::effect_key;
use crate::lifecycle::{Lifecycle, TerminalKind};
use crate::sessions::{SessionRegistry, SessionStatus};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    Reserved,
    Setup,
    Planner,
    Editor,
    Verify,
    Handoff,
}

impl Stage {
    fn key(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Setup => "setup",
            Self::Planner => "planner",
            Self::Editor => "editor",
            Self::Verify => "verify",
            Self::Handoff => "handoff",
        }
    }

    fn allows(self, next: Self) -> bool {
        use Stage::*;
        matches!(
            (self, next),
            (Reserved, Setup)
                | (Setup, Planner | Editor | Handoff)
                | (Planner, Editor | Handoff)
                | (Editor, Verify | Handoff)
                | (Verify, Handoff)
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Exit {
    PlanReady,
    Review,
    Model,
    Spend,
    Forge,
    Operator,
    Children,
    Failed,
    Unknown,
    Released,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Progress {
    Prepared,
    Started,
    Observed,
    Closed(Exit, CardStatus),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct State {
    stage: Stage,
    progress: Progress,
    key: String,
    #[serde(default)]
    projection: Projection,
    #[serde(default)]
    publication_key: Option<String>,
}

/// Terminal records outside board.db. Save these before publishing the
/// corresponding status; reconciliation only applies records, not effects.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct Projection {
    pub session: Option<(String, SessionStatus)>,
    pub worker: Option<TerminalKind>,
}

pub(crate) fn initialize(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS card_run_states (
             attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
             state TEXT NOT NULL,
             needs_projection INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS card_run_pending_projection
             ON card_run_states(attempt_id) WHERE needs_projection;",
    )
    .map_err(io)
}

fn load(db: &Connection, attempt: &str) -> Result<Option<State>, BoardError> {
    db.query_row(
        "SELECT state FROM card_run_states WHERE attempt_id=?1",
        [attempt],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(io)?
    .map(|state| serde_json::from_str(&state).map_err(io))
    .transpose()
}

pub(crate) fn start_in(db: &Connection, attempt: &str) -> Result<(), BoardError> {
    let state = State {
        stage: Stage::Reserved,
        progress: Progress::Observed,
        key: stage_key(attempt, Stage::Reserved),
        projection: Projection::default(),
        publication_key: None,
    };
    db.execute(
        "INSERT INTO card_run_states (attempt_id,state,needs_projection) VALUES (?1,?2,1)",
        params![attempt, serde_json::to_string(&state).map_err(io)?],
    )
    .map_err(io)?;
    db.execute(
        "UPDATE card_run_states SET confined=COALESCE((
             SELECT CASE WHEN p.worker_settings IS NULL THEN 1
                         WHEN json_valid(p.worker_settings) THEN COALESCE(
                             json_extract(p.worker_settings,'$.sandbox.mode'),'required')='required'
                         ELSE 0 END
             FROM attempts a JOIN cards c ON c.id=a.card_id
             JOIN projects p ON p.id=c.project_id WHERE a.id=?1), 0)
         WHERE attempt_id=?1",
        [attempt],
    )
    .map_err(io)?;
    Ok(())
}

fn stage_key(attempt: &str, stage: Stage) -> String {
    effect_key(&["card-run-v1", attempt, stage.key()])
}

fn save(db: &Connection, attempt: &str, state: &State) -> Result<(), BoardError> {
    db.execute(
        "UPDATE card_run_states SET state=?2 WHERE attempt_id=?1",
        params![attempt, serde_json::to_string(state).map_err(io)?],
    )
    .map_err(io)?;
    Ok(())
}

/// Close a lifecycle in the board transaction that closes its attempt.
/// Older attempts have no row: do not adopt them during release or review.
pub(crate) fn close_in(
    db: &Connection,
    attempt: &str,
    exit: Exit,
    card: CardStatus,
) -> Result<(), BoardError> {
    if let Some(mut state) = load(db, attempt)? {
        if !matches!(state.progress, Progress::Closed(..)) {
            if exit == Exit::Released {
                state.projection = Projection::default();
            }
            let exit = if exit == Exit::Failed
                && matches!(state.projection.session, Some((_, SessionStatus::Unknown)))
            {
                Exit::Unknown
            } else {
                exit
            };
            state.progress = Progress::Closed(exit, card);
            save(db, attempt, &state)?;
            db.execute(
                "UPDATE card_run_states SET needs_projection=?2 WHERE attempt_id=?1",
                params![
                    attempt,
                    state.projection.session.is_some() || state.projection.worker.is_some()
                ],
            )
            .map_err(io)?;
        }
    }
    Ok(())
}

/// Board approval and publication enqueue commit in the caller's transaction.
pub(super) fn start_publication_in(
    db: &Connection,
    attempt: &str,
    card: &str,
) -> Result<(), BoardError> {
    if let Some(mut state) = load(db, attempt)? {
        if !matches!(state.progress, Progress::Closed(Exit::Review, _)) {
            return Err(BoardError::ReviewConflict(
                "The attempt did not hand off to review.".into(),
            ));
        }
        state.publication_key = Some(effect_key(&["card-run-publish-v1", card, attempt]));
        save(db, attempt, &state)?;
    }
    Ok(())
}

pub(super) struct Run<'a> {
    board: &'a Board,
    attempt: &'a str,
    observed: Cell<Option<Stage>>,
}

impl<'a> Run<'a> {
    pub(super) fn new(board: &'a Board, attempt: &'a str) -> Self {
        Self {
            board,
            attempt,
            observed: Cell::new(Some(Stage::Reserved)),
        }
    }

    pub(super) fn prepare(&self, stage: Stage) -> Result<String, BoardError> {
        self.update(|state| {
            if state.stage == stage && state.progress == Progress::Prepared {
                return Ok(());
            }
            if state.progress != Progress::Observed
                || self.observed.get() != Some(state.stage)
                || !state.stage.allows(stage)
            {
                return Err(io(format!(
                    "Cannot prepare card run {stage:?} from {:?} ({:?}).",
                    state.stage, state.progress
                )));
            }
            state.stage = stage;
            state.progress = Progress::Prepared;
            state.key = stage_key(self.attempt, stage);
            Ok(())
        })
    }

    /// Claim the prepared intent before calling the effect. A later reader
    /// cannot distinguish a crash before dispatch from a lost effect receipt
    /// once this claim commits; it must not invoke that effect again.
    pub(super) fn invoke<T>(
        &self,
        stage: Stage,
        effect: impl FnOnce(&str) -> T,
    ) -> Result<T, BoardError> {
        let claimed = self.begin(stage)?;
        let result = effect(&claimed.key);
        claimed.observed()?;
        Ok(result)
    }

    pub(super) fn begin(&self, stage: Stage) -> Result<Claimed<'_>, BoardError> {
        Ok(Claimed {
            key: self.claim(stage)?,
            stage,
            run: self,
        })
    }

    fn claim(&self, stage: Stage) -> Result<String, BoardError> {
        self.update(|state| {
            if state.stage != stage || state.progress != Progress::Prepared {
                return Err(io(format!(
                    "Card run {stage:?} is not prepared; its effect will not be replayed."
                )));
            }
            state.progress = Progress::Started;
            Ok(())
        })
    }

    pub(super) fn project(&self, projection: Projection) -> Result<(), BoardError> {
        self.update(|state| {
            if let Some(session) = projection.session {
                state.projection.session = Some(session);
            }
            if let Some(worker) = projection.worker {
                state.projection.worker.get_or_insert(worker);
            }
            Ok(())
        })
        .map(|_| ())
    }

    pub(super) fn project_failed_session(&self, id: &str) -> Result<(), BoardError> {
        self.update(|state| {
            state
                .projection
                .session
                .get_or_insert_with(|| (id.into(), SessionStatus::Failed));
            Ok(())
        })
        .map(|_| ())
    }

    fn update(
        &self,
        change: impl FnOnce(&mut State) -> Result<(), BoardError>,
    ) -> Result<String, BoardError> {
        let mut db = self.board.conn_for_events()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(io)?;
        let mut state = load(&tx, self.attempt)?.ok_or_else(|| {
            io("This attempt has no card run lifecycle state; its effects cannot be resumed.")
        })?;
        if !board_owns(&tx, self.attempt)? {
            return Err(io("The card run no longer owns its reservation."));
        }
        change(&mut state)?;
        save(&tx, self.attempt, &state)?;
        tx.commit().map_err(io)?;
        Ok(state.key)
    }
}

pub(super) fn project_worker(
    board: &Board,
    attempt: &str,
    kind: TerminalKind,
) -> Result<bool, BoardError> {
    let mut db = board.conn_for_events()?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(io)?;
    let Some(mut state) = load(&tx, attempt)? else {
        return Ok(false);
    };
    if !matches!(state.progress, Progress::Closed(..)) {
        state.projection.worker.get_or_insert(kind);
        save(&tx, attempt, &state)?;
        tx.commit().map_err(io)?;
    }
    Ok(true)
}

/// A live runner observed an error before its handoff committed. Replace
/// provisional phase success; a finished or released attempt is immutable.
pub(crate) fn project_dispatch_failure_in(
    db: &Connection,
    attempt: &str,
    session: Option<&str>,
) -> Result<(), BoardError> {
    if let Some(mut state) = load(db, attempt)? {
        if !matches!(state.progress, Progress::Closed(..)) {
            state.projection.worker = Some(TerminalKind::Blocked);
            state.projection.session = session.map(|id| (id.into(), SessionStatus::Failed));
            save(db, attempt, &state)?;
        }
    }
    Ok(())
}

/// What recovery needs to know about an attempt. `confined` is 1 only while
/// every command of the attempt could run only inside the sandbox; NULL on
/// rows written before this record. Runs after the project columns exist.
pub(crate) fn initialize_run_record(db: &Connection) -> Result<(), BoardError> {
    for column in ["confined INTEGER", "session_id TEXT", "run_directory TEXT"] {
        if let Err(error) = db.execute(
            &format!("ALTER TABLE card_run_states ADD COLUMN {column}"),
            [],
        ) {
            if !error.to_string().contains("duplicate column") {
                return Err(io(error));
            }
        }
    }
    // Commands read the project's sandbox mode each time they run, so a
    // change while an attempt is open weakens its record for good.
    db.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS card_run_confinement_weakened
         AFTER UPDATE OF worker_settings ON projects
         WHEN CASE WHEN NEW.worker_settings IS NULL THEN 0
                   WHEN json_valid(NEW.worker_settings) THEN COALESCE(
                       json_extract(NEW.worker_settings,'$.sandbox.mode'),'required')!='required'
                   ELSE 1 END
         BEGIN
            UPDATE card_run_states SET confined=0 WHERE attempt_id IN (
                SELECT a.id FROM attempts a JOIN cards c ON c.id=a.card_id
                WHERE c.project_id=NEW.id AND a.status='reserved');
         END;",
    )
    .map_err(io)
}

pub(crate) fn confined_in(db: &Connection, attempt: &str) -> Result<Option<bool>, BoardError> {
    db.query_row(
        "SELECT confined FROM card_run_states WHERE attempt_id=?1",
        [attempt],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
    .map_err(io)
}

pub(crate) fn weaken_in(db: &Connection, attempt: &str) -> Result<(), BoardError> {
    db.execute(
        "UPDATE card_run_states SET confined=0 WHERE attempt_id=?1",
        [attempt],
    )
    .map_err(io)?;
    Ok(())
}

pub(crate) fn record_session_in(
    db: &Connection,
    attempt: &str,
    session: &str,
) -> Result<(), BoardError> {
    db.execute(
        "UPDATE card_run_states SET session_id=?2 WHERE attempt_id=?1",
        [attempt, session],
    )
    .map_err(io)?;
    Ok(())
}

pub(crate) fn session_in(db: &Connection, attempt: &str) -> Result<Option<String>, BoardError> {
    db.query_row(
        "SELECT session_id FROM card_run_states WHERE attempt_id=?1",
        [attempt],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
    .map_err(io)
}

/// The directory that the worker of this attempt ran in.
pub(crate) fn record_directory_in(
    db: &Connection,
    attempt: &str,
    directory: &str,
) -> Result<(), BoardError> {
    db.execute(
        "UPDATE card_run_states SET run_directory=?2 WHERE attempt_id=?1",
        [attempt, directory],
    )
    .map_err(io)?;
    Ok(())
}

pub(crate) fn directory_in(db: &Connection, attempt: &str) -> Result<Option<String>, BoardError> {
    db.query_row(
        "SELECT run_directory FROM card_run_states WHERE attempt_id=?1",
        [attempt],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
    .map_err(io)
}

/// True while a tracked single-agent attempt has not handed off.
pub(crate) fn open_in(db: &Connection, attempt: &str) -> Result<bool, BoardError> {
    Ok(load(db, attempt)?.is_some_and(|state| !matches!(state.progress, Progress::Closed(..))))
}

/// The worker ended without a result. Replace any provisional phase success.
pub(crate) fn project_unknown_in(
    db: &Connection,
    attempt: &str,
    session: Option<&str>,
) -> Result<(), BoardError> {
    if let Some(mut state) = load(db, attempt)? {
        if !matches!(state.progress, Progress::Closed(..)) {
            state.projection.worker = Some(TerminalKind::Blocked);
            state.projection.session = session.map(|id| (id.into(), SessionStatus::Unknown));
            save(db, attempt, &state)?;
        }
    }
    Ok(())
}

pub(super) struct Claimed<'a> {
    key: String,
    stage: Stage,
    run: &'a Run<'a>,
}

impl Claimed<'_> {
    pub(super) fn observed(self) -> Result<(), BoardError> {
        let mut db = self.run.board.conn_for_events()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(io)?;
        let mut state = load(&tx, self.run.attempt)?
            .ok_or_else(|| io("The card run claim no longer exists."))?;
        if state.key != self.key {
            return Err(io("The card run no longer owns the effect."));
        }
        if state.progress == Progress::Started {
            state.progress = Progress::Observed;
            save(&tx, self.run.attempt, &state)?;
        }
        tx.commit().map_err(io)?;
        self.run.observed.set(Some(self.stage));
        Ok(())
    }
}

static RECONCILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_ENSURE_RESERVED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn reconcile(
    board: &Board,
    sessions: &SessionRegistry,
    workers: &Lifecycle,
) -> Result<(), BoardError> {
    // Serialize in-process reconcilers without holding any SQLite lock.
    let _guard = RECONCILE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let pending = {
        let db = board.conn_for_events()?;
        let mut stmt = db
            .prepare(
                "SELECT s.attempt_id, s.state, a.payload,
                        (a.status='reserved' AND c.status='running')
                 FROM card_run_states s
                 JOIN attempts a ON a.id = s.attempt_id
                 JOIN cards c ON c.id = a.card_id
                 WHERE s.needs_projection
                 ORDER BY s.rowid",
            )
            .map_err(io)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            })
            .map_err(io)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(io)?
    };
    if pending.is_empty() {
        return Ok(());
    }
    // Apply idempotent cross-store projections without holding board.db's
    // write lock, then CAS-clear needs_projection only if state is unchanged.
    for (attempt, raw, payload, owns) in pending {
        let state: State = serde_json::from_str(&raw).map_err(io)?;
        if state.stage == Stage::Reserved && state.progress == Progress::Observed && owns {
            let still_current = {
                let db = board.conn_for_events()?;
                let current_state: Option<String> = db
                    .query_row(
                        "SELECT state FROM card_run_states WHERE attempt_id=?1 AND needs_projection",
                        [&attempt],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(io)?;
                current_state.as_deref() == Some(raw.as_str()) && board_owns(&db, &attempt)?
            };
            if still_current {
                #[cfg(test)]
                if let Some(hook) = BEFORE_ENSURE_RESERVED.with_borrow_mut(Option::take) {
                    hook();
                }
                let attempt_record = serde_json::from_str(&payload).map_err(io)?;
                workers.ensure_reserved(&attempt_record).map_err(io)?;
                // Guard against cross-process close racing past the pre-check:
                // if the attempt is no longer owned or has closed, close the
                // worker run immediately so no orphaned active run survives.
                let after = {
                    let db = board.conn_for_events()?;
                    let current_state: Option<String> = db
                        .query_row(
                            "SELECT state FROM card_run_states WHERE attempt_id=?1",
                            [&attempt],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(io)?;
                    (current_state, board_owns(&db, &attempt)?)
                };
                let closed_state = match after {
                    (Some(after_raw), after_owns) => {
                        let parsed: State = serde_json::from_str(&after_raw).map_err(io)?;
                        (!after_owns || matches!(parsed.progress, Progress::Closed(..)))
                            .then_some(parsed.projection.worker.unwrap_or(TerminalKind::Blocked))
                    }
                    (None, _) => Some(TerminalKind::Blocked),
                };
                if let Some(kind) = closed_state {
                    if let Some(worker) = workers.run_for_attempt(&attempt).map_err(io)? {
                        if workers.needs_terminal(&worker.id).map_err(io)? {
                            match workers.terminal(&worker.id, kind) {
                                Ok(_)
                                | Err(crate::lifecycle::LifecycleError::InvalidHandoff {
                                    ..
                                }) => {}
                                Err(error) => return Err(io(error)),
                            }
                        }
                    }
                }
            }
        }
        if let Some(kind) = state.projection.worker {
            if let Some(worker) = workers.run_for_attempt(&attempt).map_err(io)? {
                if workers.needs_terminal(&worker.id).map_err(io)? {
                    match workers.terminal(&worker.id, kind) {
                        Ok(_) | Err(crate::lifecycle::LifecycleError::InvalidHandoff { .. }) => {}
                        Err(error) => return Err(io(error)),
                    }
                }
            }
        }
        if let Some((id, status)) = state.projection.session {
            if sessions.get(&id).map_err(io)?.is_some_and(|s| {
                s.status != status
                    && matches!(s.status, SessionStatus::Running | SessionStatus::Waiting)
            }) {
                sessions.set_status(&id, status).map_err(io)?;
            }
        }
        let db = board.conn_for_events()?;
        db.execute(
            "UPDATE card_run_states SET needs_projection=0 WHERE attempt_id=?1 AND state=?2",
            params![attempt, raw],
        )
        .map_err(io)?;
    }
    Ok(())
}

fn board_owns(db: &Connection, attempt: &str) -> Result<bool, BoardError> {
    db.prepare(
        "SELECT 1 FROM attempts a JOIN cards c ON c.id=a.card_id
         WHERE a.id=?1 AND a.status='reserved' AND c.status='running'",
    )
    .and_then(|mut stmt| stmt.exists([attempt]))
    .map_err(io)
}

fn io(error: impl std::fmt::Display) -> BoardError {
    BoardError::Io(error.to_string())
}

#[cfg(test)]
mod tests;
