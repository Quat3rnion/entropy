//! Persistent board: projects, cards, dependency edges, attempts and an
//! ordered event history. Creating or inspecting a card never dispatches it.

use crate::types::scratch_root;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, Weak};
use uuid::Uuid;

pub(crate) mod agent_writes;
pub(crate) mod auto_retry;
pub(crate) mod auto_triage;
pub(crate) mod best_of;
mod build_logs;
mod delegation;
mod operator_moves;
pub mod plan;
pub mod plans;
mod publication;
mod recipe_runs;
pub(crate) mod review;
pub(crate) mod run_binding;
mod specialists;
mod spending;

mod attempts;
mod cards;
mod events_graph;
mod projects;
#[cfg(test)]
mod tests;
mod types;

use self::types::BLOCK_RECURRENCE_LIMIT;
pub(crate) use self::types::{
    project_instructions, project_ssh_location, CardMoves, SESSION_STOPPED,
};
pub use self::types::{
    ActivityPage, Attempt, Block, BlockKind, BoardError, Card, CardStatus, Event,
    LocationExpectation, LocationTarget, Project, SshLocation,
};
/// A board backed by one SQLite database. Every lifecycle change writes its
/// card row and an event in the same transaction, so event order is durable.
#[derive(Debug)]
pub struct Board {
    conn: Mutex<Connection>,
    project_locations: Mutex<()>,
    child_sessions: OnceLock<Weak<crate::sessions::SessionRegistry>>,
    pub(crate) formatter_notices: crate::formatters::MissingNotices,
}

thread_local! {
    // MutexGuard cannot move between threads. The borrow keeps each board
    // at a stable address until its guard is dropped.
    static HELD_BOARDS: std::cell::RefCell<Vec<*const Board>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Exclusive board access. Drop this guard before calling another board method.
#[derive(Debug)]
pub struct BoardConnection<'a> {
    board: &'a Board,
    guard: std::sync::MutexGuard<'a, Connection>,
}

impl std::ops::Deref for BoardConnection<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.guard
    }
}

impl std::ops::DerefMut for BoardConnection<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.guard
    }
}

impl Drop for BoardConnection<'_> {
    fn drop(&mut self) {
        let _ = HELD_BOARDS.try_with(|held| {
            held.borrow_mut()
                .retain(|&ptr| !std::ptr::eq(ptr, self.board));
        });
    }
}

/// Every dispatch decision input for one project, captured in one
/// transaction (audit 1.12 follow-up, t_250a2649). A read-only board
/// projection is evaluated from this snapshot alone, so no decision can
/// mix two board states and the read writes nothing.
pub(crate) struct DispatchSnapshot {
    pub(crate) cards: Vec<Card>,
    pub(crate) active_slots: usize,
    pub(crate) awaiting_autonomous: HashSet<String>,
    pub(crate) best_of_active: HashSet<String>,
    pub(crate) running_attempts: HashSet<String>,
    pub(crate) pending_children: HashMap<String, Vec<String>>,
}

type ProjectConfiguration = (
    Vec<String>,
    crate::sandbox::ProjectSettings,
    crate::formatters::Settings,
);

impl Board {
    pub fn open_in_memory() -> Result<Self, BoardError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, BoardError> {
        let conn = Connection::open(path).map_err(|e| BoardError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS projects (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL,
                 directory TEXT, git_url TEXT, default_branch TEXT, instructions TEXT
             );
             CREATE TABLE IF NOT EXISTS cards (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL,
                 status TEXT NOT NULL,
                 priority INTEGER NOT NULL,
                 created_at TEXT NOT NULL,
                 payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS deps (
                 card_id TEXT NOT NULL, dep_id TEXT NOT NULL,
                 PRIMARY KEY (card_id, dep_id)
             );
             CREATE TABLE IF NOT EXISTS attempts (
                 id TEXT PRIMARY KEY, card_id TEXT NOT NULL,
                 status TEXT NOT NULL, payload TEXT NOT NULL
             );
              CREATE TABLE IF NOT EXISTS events (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 at TEXT NOT NULL, card_id TEXT NOT NULL,
                 kind TEXT NOT NULL, detail TEXT NOT NULL
              );
              -- Per-card event reads must not scan the whole log.
              CREATE INDEX IF NOT EXISTS events_card ON events(card_id, seq);
              CREATE TABLE IF NOT EXISTS card_specs (
                  card_id TEXT PRIMARY KEY, goal TEXT NOT NULL,
                  approach TEXT NOT NULL, acceptance TEXT NOT NULL
              );
              CREATE TABLE IF NOT EXISTS verification_logs (
                  attempt_id TEXT NOT NULL, phase TEXT NOT NULL, status TEXT NOT NULL,
                  preview TEXT NOT NULL, bytes INTEGER NOT NULL, output TEXT NOT NULL,
                  PRIMARY KEY(attempt_id, phase)
              );
              CREATE TABLE IF NOT EXISTS card_handoffs (
                  card_id TEXT PRIMARY KEY, summary TEXT NOT NULL,
                  metadata_json TEXT NOT NULL, created_at TEXT NOT NULL
              );
              CREATE TABLE IF NOT EXISTS completion_contracts (
                  card_id TEXT PRIMARY KEY, required_checks TEXT NOT NULL
              );
              CREATE TABLE IF NOT EXISTS delegated_card_links (
                  card_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL, assignee TEXT NOT NULL
              );
              CREATE INDEX IF NOT EXISTS delegated_card_links_parent
                  ON delegated_card_links(parent_id);
              CREATE TABLE IF NOT EXISTS blocks (
                  card_id TEXT NOT NULL, kind TEXT NOT NULL, reason TEXT NOT NULL,
                  count INTEGER NOT NULL, source_phase TEXT NOT NULL,
                  created_at TEXT NOT NULL, active INTEGER NOT NULL,
                  PRIMARY KEY (card_id, kind, reason)
              );",
        )
        .map_err(|e| BoardError::Io(e.to_string()))?;
        agent_writes::initialize(&conn)?;
        best_of::initialize(&conn)?;
        publication::initialize(&conn)?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS forge_rework_events (id TEXT PRIMARY KEY);")
            .map_err(board_io)?;
        delegation::initialize(&conn)?;
        spending::initialize(&conn)?;
        recipe_runs::initialize(&conn)?;
        plans::initialize(&conn)?;
        crate::card_run_lifecycle::initialize(&conn)?;
        crate::publish::initialize_policy(&conn).map_err(board_io)?;
        for column in [
            "directory",
            "git_url",
            "default_branch",
            "instructions",
            "worker_settings",
            "formatter_settings",
            "ssh_location",
        ] {
            let exists = conn
                .prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name = ?1")
                .and_then(|mut stmt| stmt.exists(params![column]))
                .unwrap_or(true);
            if !exists {
                conn.execute(
                    &format!("ALTER TABLE projects ADD COLUMN {column} TEXT"),
                    [],
                )
                .map_err(|e| BoardError::Io(e.to_string()))?;
            }
        }
        review::initialize(&conn)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS attempts_card ON attempts(card_id);
             CREATE INDEX IF NOT EXISTS attempts_open ON attempts(card_id)
                 WHERE status='reserved';",
        )
        .map_err(board_io)?;
        auto_retry::initialize(&conn)?;
        auto_triage::initialize(&conn)?;
        run_binding::initialize(&conn)?;
        crate::card_run_lifecycle::initialize_run_record(&conn)?;
        auto_retry::migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            project_locations: Mutex::new(()),
            child_sessions: OnceLock::new(),
            formatter_notices: Default::default(),
        })
    }

    pub(crate) fn bind_child_sessions(
        &self,
        sessions: &std::sync::Arc<crate::sessions::SessionRegistry>,
    ) {
        let _ = self.child_sessions.set(std::sync::Arc::downgrade(sessions));
    }

    pub(crate) fn register_delegated_child(
        &self,
        parent: &str,
        child: &str,
        assignee: &str,
    ) -> Result<(), BoardError> {
        self.lock()?
            .execute(
                "INSERT OR IGNORE INTO delegated_card_links (card_id, parent_id, assignee)
             VALUES (?1, ?2, ?3)",
                params![child, parent, assignee],
            )
            .map_err(board_io)?;
        if let Some(sessions) = self.child_sessions.get().and_then(Weak::upgrade) {
            // The board link is authoritative. Transcript reads can retry a failed projection.
            let _ = sessions.sync_child_cards(parent);
        }
        Ok(())
    }

    pub(crate) fn delegated_cards(
        &self,
        parent: &str,
    ) -> Result<Vec<(Card, String, Option<String>)>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.payload, l.assignee, COALESCE(NULLIF(h.summary,''), json_extract(a.result,'$.summary'))
             FROM delegated_card_links l JOIN cards c ON c.id = l.card_id
             JOIN cards p ON p.id = l.parent_id AND p.project_id = c.project_id
             LEFT JOIN card_handoffs h ON h.card_id = c.id
             LEFT JOIN delegated_assignments a ON a.card_id = c.id
             WHERE l.parent_id = ?1 ORDER BY c.created_at, c.rowid",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([parent], |row| {
                Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(board_io)?;
        rows.map(|row| {
            let (payload, assignee, summary) = row.map_err(board_io)?;
            Ok((
                serde_json::from_str(&payload)
                    .map_err(|err| BoardError::Corrupt(err.to_string()))?,
                assignee,
                summary,
            ))
        })
        .collect()
    }

    /// Event-writing connection for integration adapters such as the Discord
    /// bridge. Callers must insert through the same schema as `Self::event`.
    pub fn conn_for_events(&self) -> Result<BoardConnection<'_>, BoardError> {
        self.lock()
    }

    pub fn scratch_db(name: &str) -> PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("board-{name}-{}.db", Uuid::new_v4()))
    }

    fn lock(&self) -> Result<BoardConnection<'_>, BoardError> {
        let ptr = std::ptr::from_ref(self);
        if HELD_BOARDS.with(|held| held.borrow().contains(&ptr)) {
            return Err(BoardError::Io(
                "This thread already holds the board lock. End the transaction and drop the conn_for_events() guard before calling another board method.".into(),
            ));
        }
        // A panic drops its transaction, which rolls back. The connection
        // holds no half-written state, so a poisoned lock stays usable.
        let guard = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        HELD_BOARDS.with(|held| held.borrow_mut().push(ptr));
        Ok(BoardConnection { board: self, guard })
    }

    fn event(conn: &Connection, card_id: &str, kind: &str, detail: &str) -> Result<(), BoardError> {
        conn.execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![Utc::now().to_rfc3339(), card_id, kind, detail],
        )
        .map_err(|e| BoardError::Io(format!("event: {e}")))?;
        Ok(())
    }

    fn save(conn: &Connection, card: &Card) -> Result<(), BoardError> {
        let payload =
            serde_json::to_string(card).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        conn.execute(
            "UPDATE cards SET status = ?1, priority = ?2, payload = ?3 WHERE id = ?4",
            params![card.status.as_str(), card.priority, payload, card.id],
        )
        .map_err(|e| BoardError::Io(format!("save card: {e}")))?;
        Ok(())
    }
}

fn board_io(error: rusqlite::Error) -> BoardError {
    BoardError::Io(error.to_string())
}
