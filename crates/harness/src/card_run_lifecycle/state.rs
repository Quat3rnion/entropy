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
    Assemble,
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
            Self::Assemble => "assemble",
            Self::Verify => "verify",
            Self::Handoff => "handoff",
        }
    }

    fn allows(self, next: Self) -> bool {
        use Stage::*;
        matches!(
            (self, next),
            (Reserved, Setup)
                | (Setup, Planner | Editor | Assemble)
                | (Planner, Editor | Handoff)
                | (Editor | Assemble, Verify | Handoff)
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
    Closed(Exit, CardStatus),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct State {
    stage: Stage,
    progress: Progress,
    key: String,
    #[serde(default)]
    projection: Projection,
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
         );",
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
        progress: Progress::Started,
        key: stage_key(attempt, Stage::Reserved),
        projection: Projection::default(),
    };
    db.execute(
        "INSERT INTO card_run_states (attempt_id,state) VALUES (?1,?2)",
        params![attempt, serde_json::to_string(&state).map_err(io)?],
    )
    .map_err(io)?;
    Ok(())
}

fn stage_key(attempt: &str, stage: Stage) -> String {
    effect_key(&["card-run-v1", attempt, stage.key()])
}

fn save(db: &Connection, attempt: &str, state: &State) -> Result<(), BoardError> {
    db.execute(
        "UPDATE card_run_states SET state=?2,needs_projection=?3 WHERE attempt_id=?1",
        params![
            attempt,
            serde_json::to_string(state).map_err(io)?,
            matches!(state.progress, Progress::Closed(..))
                && (state.projection.session.is_some() || state.projection.worker.is_some()),
        ],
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
            state.progress = Progress::Closed(exit, card);
            save(db, attempt, &state)?;
        }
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
            if state.progress != Progress::Started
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
        let key = self.claim(stage)?;
        let result = effect(&key);
        self.observed.set(Some(stage));
        Ok(result)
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
                state.projection.worker = Some(worker);
            }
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
        if !tx
            .prepare(
                "SELECT 1 FROM attempts a JOIN cards c ON c.id=a.card_id
                 WHERE a.id=?1 AND a.status='reserved' AND c.status='running'",
            )
            .and_then(|mut stmt| stmt.exists([self.attempt]))
            .map_err(io)?
        {
            return Err(io("The card run no longer owns its reservation."));
        }
        change(&mut state)?;
        save(&tx, self.attempt, &state)?;
        tx.commit().map_err(io)?;
        Ok(state.key)
    }
}

pub(super) fn reconcile(
    board: &Board,
    sessions: &SessionRegistry,
    workers: &Lifecycle,
) -> Result<(), BoardError> {
    let pending = {
        let db = board.conn_for_events()?;
        let mut stmt = db
            .prepare("SELECT attempt_id,state FROM card_run_states WHERE needs_projection ORDER BY rowid")
            .map_err(io)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(io)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(io)?
    };
    for (attempt, raw) in pending {
        let state: State = serde_json::from_str(&raw).map_err(io)?;
        if let Some(kind) = state.projection.worker {
            if let Some(worker) = workers.run_for_attempt(&attempt).map_err(io)? {
                if workers.needs_terminal(&worker.id).map_err(io)? {
                    workers.terminal(&worker.id, kind).map_err(io)?;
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
        board
            .conn_for_events()?
            .execute(
                "UPDATE card_run_states SET needs_projection=0 WHERE attempt_id=?1 AND state=?2",
                params![attempt, raw],
            )
            .map_err(io)?;
    }
    Ok(())
}

fn io(error: impl std::fmt::Display) -> BoardError {
    BoardError::Io(error.to_string())
}

#[cfg(test)]
mod tests;
