//! Worker lifecycle contract: heartbeat, mandatory terminal handoff and
//! bounded failure recovery.
//!
//! A run must end with a terminal handoff: complete, request review, or
//! block. Missing heartbeats mark a run stale so the dispatcher can reclaim
//! it. Repeated failures park the card instead of respawning into a loop.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Active,
    Stale,
    Terminated,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalKind {
    Completed,
    Review,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    pub at: DateTime<Utc>,
    pub note: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRun {
    pub id: String,
    pub card_id: String,
    pub attempt_id: String,
    pub worker: String,
    pub state: RunState,
    pub terminal: Option<TerminalKind>,
    pub failures: u32,
    pub started_at: DateTime<Utc>,
    pub last_heartbeat: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    NotFound(String),
    InvalidHandoff { from: RunState, to: TerminalKind },
    Io(String),
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no worker run {id}"),
            Self::InvalidHandoff { from, to } => {
                write!(f, "invalid terminal handoff {from:?} -> {to:?}")
            }
            Self::Io(msg) => write!(f, "lifecycle error: {msg}"),
        }
    }
}
impl std::error::Error for LifecycleError {}

#[derive(Debug)]
pub struct Lifecycle {
    conn: Mutex<Connection>,
}

impl Lifecycle {
    pub fn open_in_memory() -> Result<Self, LifecycleError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, LifecycleError> {
        let conn = Connection::open(path).map_err(|e| LifecycleError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS worker_runs (
                 id TEXT PRIMARY KEY, card_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
                 worker TEXT NOT NULL, state TEXT NOT NULL, terminal TEXT,
                 failures INTEGER NOT NULL DEFAULT 0, started_at TEXT NOT NULL,
                 last_heartbeat TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS heartbeats (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL,
                 at TEXT NOT NULL, note TEXT NOT NULL, revision TEXT
             );",
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, LifecycleError> {
        self.conn
            .lock()
            .map_err(|e| LifecycleError::Io(format!("lock: {e}")))
    }

    fn row(row: &rusqlite::Row<'_>) -> Result<WorkerRun, rusqlite::Error> {
        let state: String = row.get(4)?;
        let terminal: Option<String> = row.get(5)?;
        let started: String = row.get(7)?;
        let heartbeat: String = row.get(8)?;
        Ok(WorkerRun {
            id: row.get(0)?,
            card_id: row.get(1)?,
            attempt_id: row.get(2)?,
            worker: row.get(3)?,
            state: match state.as_str() {
                "active" => RunState::Active,
                "stale" => RunState::Stale,
                "blocked" => RunState::Blocked,
                _ => RunState::Terminated,
            },
            terminal: terminal.map(|t| match t.as_str() {
                "completed" => TerminalKind::Completed,
                "review" => TerminalKind::Review,
                _ => TerminalKind::Blocked,
            }),
            failures: row.get::<_, i64>(6)? as u32,
            started_at: started.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
            last_heartbeat: heartbeat
                .parse()
                .map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub fn start(
        &self,
        card_id: &str,
        attempt_id: &str,
        worker: &str,
    ) -> Result<WorkerRun, LifecycleError> {
        let conn = self.lock()?;
        let now = Utc::now();
        let run = WorkerRun {
            id: format!("run-{}", Uuid::new_v4()),
            card_id: card_id.to_string(),
            attempt_id: attempt_id.to_string(),
            worker: worker.to_string(),
            state: RunState::Active,
            terminal: None,
            failures: 0,
            started_at: now,
            last_heartbeat: now,
        };
        conn.execute(
            "INSERT INTO worker_runs (id, card_id, attempt_id, worker, state, terminal, failures, started_at, last_heartbeat)
             VALUES (?1, ?2, ?3, ?4, 'active', NULL, 0, ?5, ?6)",
            params![run.id, run.card_id, run.attempt_id, run.worker, now.to_rfc3339(), now.to_rfc3339()],
        )
        .map_err(|e| LifecycleError::Io(format!("start: {e}")))?;
        Ok(run)
    }

    fn get_in(conn: &Connection, id: &str) -> Result<Option<WorkerRun>, LifecycleError> {
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, attempt_id, worker, state, terminal, failures, started_at, last_heartbeat
                 FROM worker_runs WHERE id = ?1",
            )
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        stmt.query_row(params![id], Self::row)
            .optional()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    pub fn get(&self, id: &str) -> Result<Option<WorkerRun>, LifecycleError> {
        let conn = self.lock()?;
        Self::get_in(&conn, id)
    }

    pub fn list(&self) -> Result<Vec<WorkerRun>, LifecycleError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, attempt_id, worker, state, terminal, failures, started_at, last_heartbeat
                 FROM worker_runs ORDER BY started_at DESC",
            )
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], Self::row)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    pub fn run_for_card(&self, card_id: &str) -> Result<Option<WorkerRun>, LifecycleError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, attempt_id, worker, state, terminal, failures, started_at, last_heartbeat
                 FROM worker_runs WHERE card_id = ?1 ORDER BY started_at DESC LIMIT 1",
            )
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        stmt.query_row(params![card_id], Self::row)
            .optional()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    pub fn heartbeat(
        &self,
        id: &str,
        note: &str,
        revision: Option<&str>,
    ) -> Result<(), LifecycleError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let now = Utc::now().to_rfc3339();
        let changed = tx
            .execute(
                "UPDATE worker_runs SET state = 'active', last_heartbeat = ?1 WHERE id = ?2",
                params![now, id],
            )
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(LifecycleError::NotFound(id.to_string()));
        }
        tx.execute(
            "INSERT INTO heartbeats (run_id, at, note, revision) VALUES (?1, ?2, ?3, ?4)",
            params![id, now, note, revision],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        tx.commit().map_err(|e| LifecycleError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn heartbeats(&self, id: &str) -> Result<Vec<Heartbeat>, LifecycleError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT at, note, revision FROM heartbeats WHERE run_id = ?1 ORDER BY id")
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![id], |row| {
                let at: String = row.get(0)?;
                Ok(Heartbeat {
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    note: row.get(1)?,
                    revision: row.get(2)?,
                })
            })
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    /// Record the required terminal handoff. Terminated runs are final.
    pub fn terminal(&self, id: &str, kind: TerminalKind) -> Result<WorkerRun, LifecycleError> {
        let conn = self.lock()?;
        let current = conn
            .query_row(
                "SELECT state FROM worker_runs WHERE id = ?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| LifecycleError::Io(e.to_string()))?
            .ok_or_else(|| LifecycleError::NotFound(id.to_string()))?;
        if current == "terminated" || current == "blocked" {
            return Err(LifecycleError::InvalidHandoff {
                from: if current == "terminated" {
                    RunState::Terminated
                } else {
                    RunState::Blocked
                },
                to: kind,
            });
        }
        let state = if kind == TerminalKind::Blocked {
            "blocked"
        } else {
            "terminated"
        };
        let label = match kind {
            TerminalKind::Completed => "completed",
            TerminalKind::Review => "review",
            TerminalKind::Blocked => "blocked",
        };
        conn.execute(
            "UPDATE worker_runs SET state = ?1, terminal = ?2 WHERE id = ?3",
            params![state, label, id],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        Ok(Self::get_in(&conn, id)?.expect("run just updated"))
    }

    /// Record a failure. After `limit` consecutive failures the caller should
    /// park the card instead of respawning.
    pub fn fail(&self, id: &str, reason: &str) -> Result<WorkerRun, LifecycleError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE worker_runs SET failures = failures + 1, state = 'stale' WHERE id = ?1",
            params![id],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let _ = reason;
        Ok(Self::get_in(&conn, id)?.ok_or_else(|| LifecycleError::NotFound(id.to_string()))?)
    }

    /// Runs whose heartbeat is older than `timeout` and which have no terminal
    /// handoff are stale and may be reclaimed by the dispatcher.
    pub fn stale_runs(&self, timeout: Duration) -> Result<Vec<WorkerRun>, LifecycleError> {
        let cutoff = (Utc::now() - timeout).to_rfc3339();
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, attempt_id, worker, state, terminal, failures, started_at, last_heartbeat
                 FROM worker_runs WHERE state = 'active' AND last_heartbeat < ?1",
            )
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![cutoff], Self::row)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    /// Test helper for rewriting heartbeat timestamps without waiting.
    pub fn conn_for_test(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("lifecycle lock")
    }

    pub fn should_block(&self, id: &str, limit: u32) -> Result<bool, LifecycleError> {
        Ok(self.get(id)?.is_some_and(|run| run.failures >= limit))
    }
}

use rusqlite::OptionalExtension;
