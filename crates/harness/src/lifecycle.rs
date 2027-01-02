//! Worker lifecycle contract: heartbeat, mandatory terminal handoff and
//! bounded failure recovery.
//!
//! A run must end with a terminal handoff: complete, request review, or
//! block. Missing heartbeats mark a run stale so the dispatcher can reclaim
//! it. Repeated failures park the card instead of respawning into a loop.
//!
//! A standalone dispatch stores its claim and run in one board transaction.
//! The controller uses a separate lifecycle database. Tracked card attempts
//! commit the reservation first, then project it here; generic dispatch
//! still starts its worker while the board reservation is locked.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Spawn,
    Transient,
    ProtocolViolation,
    TerminalProvider,
}

impl FailureKind {
    fn label(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Transient => "transient",
            Self::ProtocolViolation => "protocol_violation",
            Self::TerminalProvider => "terminal_provider",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    Requeue,
    Block,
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
    #[serde(default)]
    pub lease_expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub failure_reason: Option<String>,
}

impl WorkerRun {
    fn needs_terminal(&self) -> bool {
        self.terminal.is_none() && matches!(self.state, RunState::Active | RunState::Stale)
    }

    fn require_open(&self) -> Result<(), LifecycleError> {
        if self.needs_terminal() {
            Ok(())
        } else {
            Err(LifecycleError::ClosedRun(self.id.clone()))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    NotFound(String),
    InvalidHandoff { from: RunState, to: TerminalKind },
    ClosedRun(String),
    Io(String),
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no worker run {id}"),
            Self::InvalidHandoff { from, to } => {
                write!(f, "invalid terminal handoff {from:?} -> {to:?}")
            }
            Self::ClosedRun(id) => write!(f, "worker run {id} is closed"),
            Self::Io(msg) => write!(f, "lifecycle error: {msg}"),
        }
    }
}
impl std::error::Error for LifecycleError {}

#[derive(Debug)]
pub struct Lifecycle {
    conn: Mutex<Connection>,
    resources: Option<Arc<crate::resource_guard::Store>>,
    spawn_limit: u32,
    protocol_limit: u32,
}

const RUN_COLUMNS: &str = "id, card_id, attempt_id, worker, state, terminal, failures,
                           started_at, last_heartbeat, lease_expires_at, failure_reason";

impl Lifecycle {
    pub fn open_in_memory() -> Result<Self, LifecycleError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, LifecycleError> {
        let mut conn = Connection::open(path).map_err(|e| LifecycleError::Io(e.to_string()))?;
        conn.execute_batch("PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL;")
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        Self::initialize(&tx)?;
        tx.commit().map_err(|e| LifecycleError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
            resources: None,
            spawn_limit: 2,
            protocol_limit: 3,
        })
    }

    pub(crate) fn with_resources(mut self, store: Arc<crate::resource_guard::Store>) -> Self {
        self.resources = Some(store);
        self
    }

    pub(crate) fn initialize(conn: &Connection) -> Result<(), LifecycleError> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS worker_runs (
                 id TEXT PRIMARY KEY, card_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
                 worker TEXT NOT NULL, state TEXT NOT NULL, terminal TEXT,
                 failures INTEGER NOT NULL DEFAULT 0, started_at TEXT NOT NULL,
                 last_heartbeat TEXT NOT NULL, lease_expires_at TEXT,
                 failure_reason TEXT, failure_kind TEXT
             );
             CREATE TABLE IF NOT EXISTS heartbeats (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL,
                 at TEXT NOT NULL, note TEXT NOT NULL, revision TEXT
             );",
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        for column in ["lease_expires_at", "failure_reason", "failure_kind"] {
            let exists = conn
                .prepare("SELECT 1 FROM pragma_table_info('worker_runs') WHERE name = ?1")
                .and_then(|mut stmt| stmt.exists([column]))
                .map_err(|e| LifecycleError::Io(e.to_string()))?;
            if !exists {
                conn.execute(
                    &format!("ALTER TABLE worker_runs ADD COLUMN {column} TEXT"),
                    [],
                )
                .map_err(|e| LifecycleError::Io(e.to_string()))?;
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS worker_runs_attempt ON worker_runs (attempt_id);
             CREATE INDEX IF NOT EXISTS worker_runs_card ON worker_runs (card_id);
             CREATE INDEX IF NOT EXISTS worker_runs_started ON worker_runs (started_at);
             CREATE INDEX IF NOT EXISTS worker_runs_open ON worker_runs (started_at)
                 WHERE terminal IS NULL AND state IN ('active','stale');",
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        Ok(())
    }

    /// Set the failure limits for this lifecycle handle. A limit of zero blocks
    /// on the first failure, like a limit of one.
    pub fn with_failure_limits(mut self, spawn_limit: u32, protocol_limit: u32) -> Self {
        self.spawn_limit = spawn_limit.max(1);
        self.protocol_limit = protocol_limit.max(1);
        self
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, LifecycleError> {
        // A transaction rolls back when a panic drops it, so a poisoned
        // connection stays usable.
        Ok(self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn row(row: &rusqlite::Row<'_>) -> Result<WorkerRun, rusqlite::Error> {
        let state: String = row.get(4)?;
        let terminal: Option<String> = row.get(5)?;
        let started: String = row.get(7)?;
        let heartbeat: String = row.get(8)?;
        let lease: Option<String> = row.get(9)?;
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
            lease_expires_at: lease
                .map(|at| at.parse().map_err(|_| rusqlite::Error::InvalidQuery))
                .transpose()?,
            failure_reason: row.get(10)?,
        })
    }

    pub fn start(
        &self,
        card_id: &str,
        attempt_id: &str,
        worker: &str,
    ) -> Result<WorkerRun, LifecycleError> {
        let conn = self.lock()?;
        Self::start_in(&conn, card_id, attempt_id, worker)
    }

    pub(crate) fn start_in(
        conn: &Connection,
        card_id: &str,
        attempt_id: &str,
        worker: &str,
    ) -> Result<WorkerRun, LifecycleError> {
        Self::start_at(conn, card_id, attempt_id, worker, Utc::now())
    }

    fn start_at(
        conn: &Connection,
        card_id: &str,
        attempt_id: &str,
        worker: &str,
        now: DateTime<Utc>,
    ) -> Result<WorkerRun, LifecycleError> {
        let lease_expires_at = now + Duration::hours(4);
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
            lease_expires_at: Some(lease_expires_at),
            failure_reason: None,
        };
        conn.execute(
            "INSERT INTO worker_runs (id, card_id, attempt_id, worker, state, started_at, last_heartbeat, lease_expires_at)
             VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?5, ?6)",
            params![run.id, run.card_id, run.attempt_id, run.worker, now.to_rfc3339(), lease_expires_at.to_rfc3339()],
        )
        .map_err(|e| LifecycleError::Io(format!("start: {e}")))?;
        Ok(run)
    }

    pub(crate) fn ensure_reserved(
        &self,
        attempt: &crate::board::Attempt,
    ) -> Result<(), LifecycleError> {
        let mut conn = self.lock()?;
        let io = |error: rusqlite::Error| LifecycleError::Io(error.to_string());
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(io)?;
        let exists = tx
            .prepare("SELECT 1 FROM worker_runs WHERE attempt_id=?1")
            .and_then(|mut stmt| stmt.exists([&attempt.id]))
            .map_err(io)?;
        if !exists {
            Self::start_at(
                &tx,
                &attempt.card_id,
                &attempt.id,
                &format!("worker-{}", attempt.card_id),
                attempt.reserved_at,
            )?;
        }
        tx.commit().map_err(io)
    }

    fn get_in(conn: &Connection, id: &str) -> Result<Option<WorkerRun>, LifecycleError> {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM worker_runs WHERE id = ?1"
            ))
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        stmt.query_row(params![id], Self::row)
            .optional()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    pub fn get(&self, id: &str) -> Result<Option<WorkerRun>, LifecycleError> {
        let conn = self.lock()?;
        Self::get_in(&conn, id)
    }

    fn require_run(conn: &Connection, id: &str) -> Result<WorkerRun, LifecycleError> {
        Self::get_in(conn, id)?.ok_or_else(|| LifecycleError::NotFound(id.to_string()))
    }

    pub fn list(&self) -> Result<Vec<WorkerRun>, LifecycleError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM worker_runs ORDER BY started_at DESC"
            ))
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], Self::row)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    /// Every open run and the newest `finished` closed runs, newest first.
    pub(crate) fn list_recent(&self, finished: u32) -> Result<Vec<WorkerRun>, LifecycleError> {
        let conn = self.lock()?;
        let io = |e: rusqlite::Error| LifecycleError::Io(e.to_string());
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM worker_runs
                  WHERE terminal IS NULL AND state IN ('active','stale')
                 UNION ALL
                 SELECT * FROM (SELECT {RUN_COLUMNS} FROM worker_runs
                  WHERE terminal IS NOT NULL OR state NOT IN ('active','stale')
                  ORDER BY started_at DESC LIMIT ?1)
                 ORDER BY started_at DESC"
            ))
            .map_err(io)?;
        let rows = stmt.query_map([finished], Self::row).map_err(io)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(io)
    }

    pub fn run_for_card(&self, card_id: &str) -> Result<Option<WorkerRun>, LifecycleError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM worker_runs WHERE card_id = ?1 ORDER BY rowid DESC LIMIT 1"
            ))
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        stmt.query_row(params![card_id], Self::row)
            .optional()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    pub(crate) fn run_for_attempt(
        &self,
        attempt: &str,
    ) -> Result<Option<WorkerRun>, LifecycleError> {
        self.lock()?.query_row(
            &format!("SELECT {RUN_COLUMNS} FROM worker_runs WHERE attempt_id=?1 ORDER BY rowid DESC LIMIT 1"),
            [attempt], Self::row,
        ).optional().map_err(|e| LifecycleError::Io(e.to_string()))
    }

    pub fn heartbeat(
        &self,
        id: &str,
        note: &str,
        revision: Option<&str>,
    ) -> Result<(), LifecycleError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        Self::require_run(&tx, id)?.require_open()?;
        let now = Utc::now();
        let lease_expires_at = (now + Duration::hours(4)).to_rfc3339();
        let now = now.to_rfc3339();
        tx.execute(
            "UPDATE worker_runs SET state = 'active', last_heartbeat = ?1, lease_expires_at = ?2 WHERE id = ?3",
            params![now, lease_expires_at, id],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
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
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let current = Self::require_run(&tx, id)?;
        if !current.needs_terminal() {
            return Err(LifecycleError::InvalidHandoff {
                from: current.state,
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
        tx.execute(
            "UPDATE worker_runs SET state = ?1, terminal = ?2 WHERE id = ?3",
            params![state, label, id],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let run = Self::require_run(&tx, id)?;
        tx.commit().map_err(|e| LifecycleError::Io(e.to_string()))?;
        drop(conn);
        if let Some(store) = &self.resources {
            if let Err(err) = store.end_run(id) {
                eprintln!("{err}");
            }
        }
        Ok(run)
    }

    /// Record a failure. After `limit` consecutive failures the caller should
    /// park the card instead of respawning.
    pub fn fail(&self, id: &str, reason: &str) -> Result<WorkerRun, LifecycleError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        Self::require_run(&tx, id)?.require_open()?;
        tx.execute(
            "UPDATE worker_runs SET failures = failures + 1, state = 'stale', failure_reason = ?2
             WHERE id = ?1",
            params![id, reason],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let run = Self::require_run(&tx, id)?;
        tx.commit().map_err(|e| LifecycleError::Io(e.to_string()))?;
        Ok(run)
    }

    /// Close a failed attempt and return the board action for its caller.
    /// A transient failure does not affect the consecutive failure budget.
    pub fn classify_failure(
        &self,
        run_id: &str,
        kind: FailureKind,
        reason: &str,
    ) -> Result<RecoveryAction, LifecycleError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let run = Self::require_run(&tx, run_id)?;
        run.require_open()?;
        let limit = match kind {
            FailureKind::Spawn => self.spawn_limit,
            FailureKind::ProtocolViolation => self.protocol_limit,
            FailureKind::TerminalProvider => 1,
            FailureKind::Transient => 0,
        };
        let failures = if limit == 0 {
            0
        } else {
            let previous = tx
                .query_row(
                    "SELECT failure_kind, failures, state FROM worker_runs WHERE card_id = ?1
                 AND rowid < (SELECT rowid FROM worker_runs WHERE id = ?2)
                 AND failure_kind IS NOT 'transient' ORDER BY rowid DESC LIMIT 1",
                    params![run.card_id, run.id],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, u32>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| LifecycleError::Io(e.to_string()))?;
            match previous {
                Some((Some(label), failures, state))
                    if label == kind.label() && state != "blocked" =>
                {
                    failures.saturating_add(1)
                }
                _ => 1,
            }
        };
        let (state, terminal, action) = if limit > 0 && failures >= limit {
            ("blocked", Some("blocked"), RecoveryAction::Block)
        } else {
            ("terminated", None, RecoveryAction::Requeue)
        };
        tx.execute(
            "UPDATE worker_runs SET state = ?1, terminal = ?2, failures = ?3, failure_kind = ?4,
             failure_reason = ?5 WHERE id = ?6",
            params![state, terminal, failures, kind.label(), reason, run_id],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        tx.commit().map_err(|e| LifecycleError::Io(e.to_string()))?;
        drop(conn);
        if let Some(store) = &self.resources {
            if let Err(err) = store.end_run(run_id) {
                eprintln!("{err}");
            }
        }
        Ok(action)
    }

    pub(crate) fn mark_stale_blocked(&self, run_id: &str) -> Result<(), LifecycleError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE worker_runs SET failure_kind = 'stale_blocked' WHERE id = ?1",
            params![run_id],
        )
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
        Ok(())
    }

    pub(crate) fn card_failure_count(&self, card_id: &str) -> Result<u32, LifecycleError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT COALESCE(SUM(failures), 0) FROM worker_runs
             WHERE card_id = ?1
               AND failure_kind IS NULL
               AND rowid > COALESCE((
                   SELECT MAX(rowid) FROM worker_runs
                   WHERE card_id = ?1
                     AND (terminal IN ('completed','review')
                          OR failure_kind = 'stale_blocked'
                          OR (failure_kind IS NOT NULL AND state = 'blocked'))
               ), 0)",
            params![card_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|n| n.max(0) as u32)
        .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    /// A live heartbeat prevents reclaim even after the runtime limit.
    pub fn is_expired(
        &self,
        run_id: &str,
        max_runtime: Duration,
        heartbeat_window: Duration,
    ) -> Result<bool, LifecycleError> {
        let conn = self.lock()?;
        let run = Self::require_run(&conn, run_id)?;
        let now = Utc::now();
        Ok(run.needs_terminal()
            && now - run.started_at >= max_runtime
            && now - run.last_heartbeat >= heartbeat_window)
    }

    pub fn needs_terminal(&self, run_id: &str) -> Result<bool, LifecycleError> {
        let conn = self.lock()?;
        Ok(Self::require_run(&conn, run_id)?.needs_terminal())
    }

    /// Runs whose heartbeat is older than `timeout` and which have no terminal
    /// handoff are stale and may be reclaimed by the dispatcher.
    pub fn stale_runs(&self, timeout: Duration) -> Result<Vec<WorkerRun>, LifecycleError> {
        let cutoff = (Utc::now() - timeout).to_rfc3339();
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM worker_runs
                 WHERE state = 'active' AND terminal IS NULL AND last_heartbeat < ?1"
            ))
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![cutoff], Self::row)
            .map_err(|e| LifecycleError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| LifecycleError::Io(e.to_string()))
    }

    /// Test helper for rewriting heartbeat timestamps without waiting.
    pub fn conn_for_test(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn should_block(&self, id: &str, limit: u32) -> Result<bool, LifecycleError> {
        Ok(self.get(id)?.is_some_and(|run| run.failures >= limit))
    }
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let lifecycle = Lifecycle::open_in_memory().unwrap();

        lifecycle
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = lifecycle.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        let run = lifecycle.start("card", "attempt", "worker").unwrap();
        assert!(lifecycle.get(&run.id).unwrap().is_some());
        assert!(lifecycle.conn_for_test().is_autocommit());
        let rows: i64 = lifecycle
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn card_failure_count_ignores_classify_failure_and_resets_after_block() {
        let lifecycle = Lifecycle::open_in_memory()
            .unwrap()
            .with_failure_limits(3, 3);
        let s1 = lifecycle.start("card-fc", "att-1", "w").unwrap();
        assert_eq!(
            lifecycle.classify_failure(&s1.id, FailureKind::Spawn, "spawn 1"),
            Ok(RecoveryAction::Requeue)
        );
        let s2 = lifecycle.start("card-fc", "att-2", "w").unwrap();
        assert_eq!(
            lifecycle.classify_failure(&s2.id, FailureKind::Spawn, "spawn 2"),
            Ok(RecoveryAction::Requeue)
        );
        // Cumulative Spawn failures (1, 2) must not be summed into card_failure_count.
        assert_eq!(lifecycle.card_failure_count("card-fc").unwrap(), 0);

        let r3 = lifecycle.start("card-fc", "att-3", "w").unwrap();
        lifecycle.fail(&r3.id, "heartbeat expired").unwrap();
        assert_eq!(lifecycle.card_failure_count("card-fc").unwrap(), 1);
        lifecycle.terminal(&r3.id, TerminalKind::Blocked).unwrap();

        let r4 = lifecycle.start("card-fc", "att-4", "w").unwrap();
        lifecycle.fail(&r4.id, "heartbeat expired").unwrap();
        assert_eq!(lifecycle.card_failure_count("card-fc").unwrap(), 2);
        lifecycle.terminal(&r4.id, TerminalKind::Blocked).unwrap();
        lifecycle.mark_stale_blocked(&r4.id).unwrap();

        // After the card is blocked and later unblocked, the next stale run starts at 1.
        let r5 = lifecycle.start("card-fc", "att-5", "w").unwrap();
        lifecycle.fail(&r5.id, "heartbeat expired").unwrap();
        assert_eq!(lifecycle.card_failure_count("card-fc").unwrap(), 1);

        // A classify_failure block also resets stale failure count.
        let s6 = lifecycle.start("card-fc", "att-6", "w").unwrap();
        assert_eq!(
            lifecycle.classify_failure(&s6.id, FailureKind::TerminalProvider, "bad key"),
            Ok(RecoveryAction::Block)
        );
        assert_eq!(lifecycle.card_failure_count("card-fc").unwrap(), 0);
    }
}
