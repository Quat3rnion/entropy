//! Command log: full output is durable, the model sees a bounded excerpt and
//! a log handle. Headless questions pause a card and release its slot.

use crate::types::{scratch_root, Revision};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandLogError {
    NotFound(String),
    Io(String),
}

impl fmt::Display for CommandLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no command log {id}"),
            Self::Io(msg) => write!(f, "command log error: {msg}"),
        }
    }
}
impl std::error::Error for CommandLogError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRecord {
    pub handle: String,
    pub card_id: String,
    pub attempt_id: String,
    pub command: String,
    pub exit_status: i32,
    pub revision: Revision,
    pub full_output: String,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct CommandLog {
    conn: Mutex<Connection>,
}

impl CommandLog {
    pub fn open_in_memory() -> Result<Self, CommandLogError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn scratch(name: &str) -> std::path::PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("command-{name}-{}.db", Uuid::new_v4()))
    }

    pub fn open(path: &Path) -> Result<Self, CommandLogError> {
        let conn = Connection::open(path).map_err(|e| CommandLogError::Io(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS command_logs (
                 handle TEXT PRIMARY KEY, card_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
                 command TEXT NOT NULL, exit_status INTEGER NOT NULL, revision TEXT NOT NULL,
                 full_output TEXT NOT NULL, recorded_at TEXT NOT NULL
             );",
        )
        .map_err(|e| CommandLogError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, CommandLogError> {
        self.conn
            .lock()
            .map_err(|e| CommandLogError::Io(format!("lock: {e}")))
    }

    pub fn record(
        &self,
        card_id: &str,
        attempt_id: &str,
        command: &str,
        exit_status: i32,
        revision: &str,
        full_output: &str,
    ) -> Result<String, CommandLogError> {
        let conn = self.lock()?;
        let handle = format!("log-{}", Uuid::new_v4());
        conn.execute(
            "INSERT INTO command_logs (handle, card_id, attempt_id, command, exit_status,
                                        revision, full_output, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                handle,
                card_id,
                attempt_id,
                command,
                exit_status,
                revision,
                full_output,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(|e| CommandLogError::Io(format!("record: {e}")))?;
        Ok(handle)
    }

    pub fn full(&self, handle: &str) -> Result<CommandRecord, CommandLogError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT handle, card_id, attempt_id, command, exit_status, revision, full_output, recorded_at
             FROM command_logs WHERE handle = ?1",
            params![handle],
            |row| {
                let at: String = row.get(7)?;
                Ok(CommandRecord {
                    handle: row.get(0)?,
                    card_id: row.get(1)?,
                    attempt_id: row.get(2)?,
                    command: row.get(3)?,
                    exit_status: row.get(4)?,
                    revision: row.get(5)?,
                    full_output: row.get(6)?,
                    recorded_at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                })
            },
        )
        .map_err(|_| CommandLogError::NotFound(handle.to_string()))
    }

    /// Return at most `max_bytes` bytes plus the handle, so the model never
    /// receives an unbounded tool response but can ask for the full log.
    /// The clip never splits a character and always names the handle.
    pub fn excerpt(&self, handle: &str, max_bytes: usize) -> Result<String, CommandLogError> {
        let record = self.full(handle)?;
        let clipped = crate::types::excerpt(&record.full_output, max_bytes);
        let mut excerpt = clipped.to_owned();
        if clipped.len() < record.full_output.len() {
            excerpt.push_str("\n[truncated]");
        }
        Ok(format!("{excerpt}\n[log: {handle}]"))
    }
}
