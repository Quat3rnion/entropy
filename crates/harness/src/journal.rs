//! Intent/outcome journal and controller recovery.
//!
//! An intent is written before a tool runs; its observed outcome is written
//! after. If the controller dies between the two, the next controller
//! reconciles the unknown outcome against the file system before it retries,
//! so a tool that already took effect is never run twice.

use crate::attribution::Delta;
use crate::types::{scratch_root, Revision};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/journal.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectState {
    Unknown,
    Observed,
    Retried,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub id: String,
    pub card_id: String,
    pub attempt_id: String,
    pub tool: String,
    pub args: String,
    pub revision_before: Revision,
    pub state: EffectState,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub intent_id: String,
    pub exit_status: i32,
    pub revision_after: Revision,
    pub log_handle: String,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub card_id: String,
    pub name: String,
    pub passed: bool,
    pub revision: Revision,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub card_id: String,
    pub prompt: String,
    pub answer: Option<String>,
    pub unread: bool,
    pub asked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryAction {
    Dispatch,
    RetryUnknown(String),
    ResumeObserved(String),
    AwaitAnswer(String),
    AwaitReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryState {
    pub patch: Vec<Delta>,
    pub checks: Vec<Check>,
    pub unread_questions: Vec<Question>,
    pub next_action: RecoveryAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalError {
    NotFound(String),
    Io(String),
    Corrupt(String),
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "not found: {id}"),
            Self::Io(msg) => write!(f, "journal error: {msg}"),
            Self::Corrupt(msg) => write!(f, "corrupt journal: {msg}"),
        }
    }
}

impl std::error::Error for JournalError {}

crate::store_facade::store_facade! {
/// Durable journal. A fresh instance over the same file is a controller
/// restart: all state needed to recover an in-flight attempt is in the file.
Journal(JournalStorage, SqliteJournal) -> JournalError;
    [in_memory open_in_memory;
    field event_sink: Option<(std::sync::Arc<crate::event_memory::EventLog>,std::sync::Weak<crate::board::Board>)>;]
    @storage [
        fn begin_intent(&self, card_id: &str, attempt_id: &str, tool: &str, args: &str, revision_before: &str) -> Result<Intent, JournalError>;
        fn finish_intent(&self, intent_id: &str, exit_status: i32, revision_after: &str, log_handle: &str) -> Result<Outcome, JournalError>;
        fn record_check(&self, check: &Check) -> Result<(), JournalError>;
        fn ask(&self, card_id: &str, prompt: &str) -> Result<Question, JournalError>;
        fn answer(&self, id: &str, answer: &str) -> Result<(), JournalError>;
    ]
    /// Intents with no reply. These are exactly the cases a crash can leave.
    pub fn unresolved(&self) -> Result<Vec<Intent>, JournalError>;
    /// Reconcile an unknown outcome against observed evidence. If the file
    /// revision moved or a log handle exists, the effect happened: record the
    /// outcome and never retry. Otherwise mark it for retry.
    pub fn reconcile(&self, intent: &Intent, observed_revision: &str, log_exists: bool) -> Result<RecoveryAction, JournalError>;
    pub fn record_delta(&self, delta: &Delta) -> Result<(), JournalError>;
    /// Everything a restarted controller needs to continue one card.
    pub fn recover(&self, card_id: &str) -> Result<RecoveryState, JournalError>;
}

impl Journal {
    pub(crate) fn with_event_log(
        mut self,
        log: std::sync::Arc<crate::event_memory::EventLog>,
        board: &std::sync::Arc<crate::board::Board>,
    ) -> Self {
        if log.enabled() {
            self.event_sink = Some((log, std::sync::Arc::downgrade(board)));
        }
        self
    }

    fn record(&self, card: &str, kind: &str, body: serde_json::Value, key: Option<&str>) {
        if let Some((log, board)) = &self.event_sink {
            let card_row = board.upgrade().and_then(|board| board.card(card).ok());
            let project = card_row
                .as_ref()
                .map(|card| card.project_id.as_str())
                .unwrap_or_default();
            log.record(
                crate::event_memory::Scope {
                    project,
                    profile: "",
                    session: None,
                    card: Some(card),
                },
                kind,
                body,
                key,
            );
        }
    }

    /// Write the intent first. The tool may run only after this returns.
    pub fn begin_intent(
        &self,
        card_id: &str,
        attempt_id: &str,
        tool: &str,
        args: &str,
        revision_before: &str,
    ) -> Result<Intent, JournalError> {
        let intent = self
            .storage
            .begin_intent(card_id, attempt_id, tool, args, revision_before)?;
        self.record(
            card_id,
            "journal.intent",
            serde_json::json!({
                "id":intent.id,"attempt":intent.attempt_id,"tool":intent.tool,
                "arguments":crate::event_memory::parse_body(&intent.args)
            }),
            Some(&format!("journal-intent:{}", intent.id)),
        );
        Ok(intent)
    }

    /// Write the observed outcome after the tool replies.
    pub fn finish_intent(
        &self,
        intent_id: &str,
        exit_status: i32,
        revision_after: &str,
        log_handle: &str,
    ) -> Result<Outcome, JournalError> {
        let outcome =
            self.storage
                .finish_intent(intent_id, exit_status, revision_after, log_handle)?;
        if let Some((log, _)) = &self.event_sink {
            log.record_decision(
                &format!("journal-intent:{intent_id}"),
                None,
                None,
                "journal.outcome",
                serde_json::json!(outcome),
            );
        }
        Ok(outcome)
    }

    pub fn record_check(&self, check: &Check) -> Result<(), JournalError> {
        self.storage.record_check(check)?;
        self.record(
            &check.card_id,
            "journal.check",
            serde_json::json!(check),
            None,
        );
        Ok(())
    }

    pub fn ask(&self, card_id: &str, prompt: &str) -> Result<Question, JournalError> {
        let question = self.storage.ask(card_id, prompt)?;
        self.record(
            card_id,
            "journal.question",
            serde_json::json!(question),
            Some(&format!("journal-question:{}", question.id)),
        );
        Ok(question)
    }

    pub fn answer(&self, id: &str, answer: &str) -> Result<(), JournalError> {
        self.storage.answer(id, answer)?;
        if let Some((log, _)) = &self.event_sink {
            log.record_decision(
                &format!("journal-question:{id}"),
                None,
                None,
                "journal.answer",
                serde_json::json!({"id":id,"answer":answer}),
            );
        }
        Ok(())
    }

    pub fn scratch(name: &str) -> std::path::PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("journal-{name}-{}.db", Uuid::new_v4()))
    }
}

#[derive(Debug)]
struct SqliteJournal {
    conn: Mutex<Connection>,
}

impl SqliteJournal {
    fn open_in_memory() -> Result<Self, JournalError> {
        Self::open(Path::new(":memory:"))
    }

    fn open(path: &Path) -> Result<Self, JournalError> {
        let conn = Connection::open(path).map_err(|e| JournalError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS intents (
                 id TEXT PRIMARY KEY, card_id TEXT NOT NULL, attempt_id TEXT NOT NULL,
                 tool TEXT NOT NULL, args TEXT NOT NULL, revision_before TEXT NOT NULL,
                 state TEXT NOT NULL, recorded_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS outcomes (
                 intent_id TEXT PRIMARY KEY, exit_status INTEGER NOT NULL,
                 revision_after TEXT NOT NULL, log_handle TEXT NOT NULL,
                 observed_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS deltas (
                 card_id TEXT NOT NULL, payload TEXT NOT NULL, recorded_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS checks (
                 card_id TEXT NOT NULL, name TEXT NOT NULL, passed INTEGER NOT NULL,
                 revision TEXT NOT NULL, recorded_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS questions (
                 id TEXT PRIMARY KEY, card_id TEXT NOT NULL, prompt TEXT NOT NULL,
                 answer TEXT, unread INTEGER NOT NULL, asked_at TEXT NOT NULL
             );",
        )
        .map_err(|e| JournalError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, JournalError> {
        self.conn
            .lock()
            .map_err(|e| JournalError::Io(format!("lock: {e}")))
    }

    fn begin_intent(
        &self,
        card_id: &str,
        attempt_id: &str,
        tool: &str,
        args: &str,
        revision_before: &str,
    ) -> Result<Intent, JournalError> {
        let conn = self.lock()?;
        let intent = Intent {
            id: format!("intent-{}", Uuid::new_v4()),
            card_id: card_id.to_string(),
            attempt_id: attempt_id.to_string(),
            tool: tool.to_string(),
            args: args.to_string(),
            revision_before: revision_before.to_string(),
            state: EffectState::Unknown,
            recorded_at: Utc::now(),
        };
        conn.execute(
            "INSERT INTO intents (id, card_id, attempt_id, tool, args, revision_before, state, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                intent.id,
                intent.card_id,
                intent.attempt_id,
                intent.tool,
                intent.args,
                intent.revision_before,
                "unknown",
                intent.recorded_at.to_rfc3339()
            ],
        )
        .map_err(|e| JournalError::Io(format!("begin intent: {e}")))?;
        Ok(intent)
    }

    fn finish_intent(
        &self,
        intent_id: &str,
        exit_status: i32,
        revision_after: &str,
        log_handle: &str,
    ) -> Result<Outcome, JournalError> {
        let mut conn = self.lock()?;
        let outcome = Outcome {
            intent_id: intent_id.to_string(),
            exit_status,
            revision_after: revision_after.to_string(),
            log_handle: log_handle.to_string(),
            observed_at: Utc::now(),
        };
        let tx = conn
            .transaction()
            .map_err(|e| JournalError::Io(e.to_string()))?;
        tx.execute(
            "INSERT INTO outcomes (intent_id, exit_status, revision_after, log_handle, observed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                outcome.intent_id,
                outcome.exit_status,
                outcome.revision_after,
                outcome.log_handle,
                outcome.observed_at.to_rfc3339()
            ],
        )
        .map_err(|e| JournalError::Io(format!("finish intent: {e}")))?;
        tx.execute(
            "UPDATE intents SET state = 'observed' WHERE id = ?1",
            params![intent_id],
        )
        .map_err(|e| JournalError::Io(e.to_string()))?;
        tx.commit().map_err(|e| JournalError::Io(e.to_string()))?;
        Ok(outcome)
    }

    fn unresolved_in(conn: &Connection) -> Result<Vec<Intent>, JournalError> {
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, attempt_id, tool, args, revision_before, state, recorded_at
                 FROM intents WHERE state = 'unknown' ORDER BY recorded_at",
            )
            .map_err(|e| JournalError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let at: String = row.get(7)?;
                Ok(Intent {
                    id: row.get(0)?,
                    card_id: row.get(1)?,
                    attempt_id: row.get(2)?,
                    tool: row.get(3)?,
                    args: row.get(4)?,
                    revision_before: row.get(5)?,
                    state: EffectState::Unknown,
                    recorded_at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                })
            })
            .map_err(|e| JournalError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| JournalError::Io(e.to_string()))
    }

    fn unresolved(&self) -> Result<Vec<Intent>, JournalError> {
        let conn = self.lock()?;
        Self::unresolved_in(&conn)
    }

    fn reconcile(
        &self,
        intent: &Intent,
        observed_revision: &str,
        log_exists: bool,
    ) -> Result<RecoveryAction, JournalError> {
        if observed_revision != intent.revision_before || log_exists {
            self.finish_intent(&intent.id, 0, observed_revision, "recovered-log")?;
            Ok(RecoveryAction::ResumeObserved(intent.id.clone()))
        } else {
            let conn = self.lock()?;
            conn.execute(
                "UPDATE intents SET state = 'retried' WHERE id = ?1",
                params![intent.id],
            )
            .map_err(|e| JournalError::Io(e.to_string()))?;
            Ok(RecoveryAction::RetryUnknown(intent.id.clone()))
        }
    }

    fn record_delta(&self, delta: &Delta) -> Result<(), JournalError> {
        let conn = self.lock()?;
        let payload =
            serde_json::to_string(delta).map_err(|e| JournalError::Corrupt(e.to_string()))?;
        conn.execute(
            "INSERT INTO deltas (card_id, payload, recorded_at) VALUES (?1, ?2, ?3)",
            params![delta.card_id, payload, Utc::now().to_rfc3339()],
        )
        .map_err(|e| JournalError::Io(format!("record delta: {e}")))?;
        Ok(())
    }

    fn record_check(&self, check: &Check) -> Result<(), JournalError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO checks (card_id, name, passed, revision, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                check.card_id,
                check.name,
                check.passed,
                check.revision,
                check.recorded_at.to_rfc3339()
            ],
        )
        .map_err(|e| JournalError::Io(format!("record check: {e}")))?;
        Ok(())
    }

    fn ask(&self, card_id: &str, prompt: &str) -> Result<Question, JournalError> {
        let conn = self.lock()?;
        let question = Question {
            id: format!("q-{}", Uuid::new_v4()),
            card_id: card_id.to_string(),
            prompt: prompt.to_string(),
            answer: None,
            unread: true,
            asked_at: Utc::now(),
        };
        conn.execute(
            "INSERT INTO questions (id, card_id, prompt, answer, unread, asked_at)
             VALUES (?1, ?2, ?3, NULL, 1, ?4)",
            params![
                question.id,
                question.card_id,
                question.prompt,
                question.asked_at.to_rfc3339()
            ],
        )
        .map_err(|e| JournalError::Io(format!("ask: {e}")))?;
        Ok(question)
    }

    fn answer(&self, id: &str, answer: &str) -> Result<(), JournalError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE questions SET answer = ?1, unread = 0 WHERE id = ?2",
            params![answer, id],
        )
        .map_err(|e| JournalError::Io(format!("answer: {e}")))?;
        Ok(())
    }

    fn recover(&self, card_id: &str) -> Result<RecoveryState, JournalError> {
        let conn = self.lock()?;
        let mut patch = Vec::new();
        let mut stmt = conn
            .prepare("SELECT payload FROM deltas WHERE card_id = ?1 ORDER BY recorded_at")
            .map_err(|e| JournalError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| JournalError::Io(e.to_string()))?;
        for row in rows {
            patch.push(row.map_err(|e| JournalError::Io(e.to_string()))?);
        }

        let mut checks = Vec::new();
        let mut stmt = conn
            .prepare(
                "SELECT card_id, name, passed, revision, recorded_at FROM checks
                 WHERE card_id = ?1 ORDER BY recorded_at",
            )
            .map_err(|e| JournalError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                let at: String = row.get(4)?;
                let passed: i64 = row.get(2)?;
                Ok(Check {
                    card_id: row.get(0)?,
                    name: row.get(1)?,
                    passed: passed != 0,
                    revision: row.get(3)?,
                    recorded_at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                })
            })
            .map_err(|e| JournalError::Io(e.to_string()))?;
        for row in rows {
            checks.push(row.map_err(|e| JournalError::Io(e.to_string()))?);
        }

        let mut unread_questions = Vec::new();
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, prompt, answer, unread, asked_at FROM questions
                 WHERE card_id = ?1 AND unread = 1 ORDER BY asked_at",
            )
            .map_err(|e| JournalError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                let at: String = row.get(5)?;
                let unread: i64 = row.get(4)?;
                Ok(Question {
                    id: row.get(0)?,
                    card_id: row.get(1)?,
                    prompt: row.get(2)?,
                    answer: row.get(3)?,
                    unread: unread != 0,
                    asked_at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                })
            })
            .map_err(|e| JournalError::Io(e.to_string()))?;
        for row in rows {
            unread_questions.push(row.map_err(|e| JournalError::Io(e.to_string()))?);
        }
        drop(stmt);

        let unresolved = Self::unresolved_in(&conn)?;
        let next_action = if !unread_questions.is_empty() {
            RecoveryAction::AwaitAnswer(unread_questions[0].id.clone())
        } else if let Some(intent) = unresolved
            .iter()
            .find(|intent| intent.card_id == card_id && !intent.tool.starts_with("publish."))
        {
            RecoveryAction::RetryUnknown(intent.id.clone())
        } else if !checks.is_empty() {
            RecoveryAction::AwaitReview
        } else {
            RecoveryAction::Dispatch
        };

        Ok(RecoveryState {
            patch,
            checks,
            unread_questions,
            next_action,
        })
    }
}
