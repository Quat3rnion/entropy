//! Live session registry and in-flight message injection.
//!
//! A session is an operator-visible record with a durable transcript, an
//! explicit status and an injection queue. Stop is distinct from steer and
//! queue; an injected message is acknowledged only when the worker takes it.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Running,
    Waiting,
    Stopped,
    Completed,
    Failed,
    /// A turn ended without a trustworthy outcome. Never replay implicitly.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectionKind {
    Steer,
    Queue,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectionState {
    Pending,
    Delivered,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Injection {
    pub id: String,
    pub session_id: String,
    pub kind: InjectionKind,
    pub text: String,
    pub state: InjectionState,
    pub created_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub agent: String,
    pub project: String,
    pub goal: String,
    pub status: SessionStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub index: i64,
    pub at: DateTime<Utc>,
    pub role: String,
    pub text: String,
    pub reverted: bool,
    pub redoable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    NotFound(String),
    Stopped(String),
    Io(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no session {id}"),
            Self::Stopped(id) => write!(f, "session {id} is stopped"),
            Self::Io(msg) => write!(f, "session error: {msg}"),
        }
    }
}
impl std::error::Error for SessionError {}

#[derive(Debug)]
pub struct SessionRegistry {
    conn: Mutex<Connection>,
}

impl SessionRegistry {
    pub fn open_in_memory() -> Result<Self, SessionError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, SessionError> {
        let conn = Connection::open(path).map_err(|e| SessionError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS sessions (
                 id TEXT PRIMARY KEY, agent TEXT NOT NULL, project TEXT NOT NULL,
                 goal TEXT NOT NULL, status TEXT NOT NULL,
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS transcript (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                 at TEXT NOT NULL, role TEXT NOT NULL, text TEXT NOT NULL,
                 rewind_id TEXT
             );
             CREATE TABLE IF NOT EXISTS session_rewinds (
                 session_id TEXT PRIMARY KEY, id TEXT NOT NULL, boundary INTEGER,
                 plan TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_instructions (
                 session_id TEXT PRIMARY KEY, payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS card_sessions (
                 card_id TEXT NOT NULL, session_id TEXT NOT NULL PRIMARY KEY,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS injections (
                 id TEXT PRIMARY KEY, session_id TEXT NOT NULL, kind TEXT NOT NULL,
                 text TEXT NOT NULL, state TEXT NOT NULL,
                 created_at TEXT NOT NULL, delivered_at TEXT
             );",
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        let has_rewind = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('transcript') WHERE name='rewind_id'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if has_rewind == 0 {
            conn.execute("ALTER TABLE transcript ADD COLUMN rewind_id TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, SessionError> {
        self.conn
            .lock()
            .map_err(|e| SessionError::Io(format!("lock: {e}")))
    }

    fn parse_session(row: &rusqlite::Row<'_>) -> Result<Session, rusqlite::Error> {
        let created: String = row.get(5)?;
        let updated: String = row.get(6)?;
        let status: String = row.get(4)?;
        Ok(Session {
            id: row.get(0)?,
            agent: row.get(1)?,
            project: row.get(2)?,
            goal: row.get(3)?,
            status: match status.as_str() {
                "running" => SessionStatus::Running,
                "waiting" => SessionStatus::Waiting,
                "stopped" => SessionStatus::Stopped,
                "completed" => SessionStatus::Completed,
                "failed" => SessionStatus::Failed,
                "unknown" => SessionStatus::Unknown,
                _ => SessionStatus::Failed,
            },
            created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
            updated_at: updated.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub fn create(&self, agent: &str, project: &str, goal: &str) -> Result<Session, SessionError> {
        let conn = self.lock()?;
        let now = Utc::now();
        let session = Session {
            id: format!("ses-{}", Uuid::new_v4()),
            agent: agent.to_string(),
            project: project.to_string(),
            goal: goal.to_string(),
            status: SessionStatus::Running,
            created_at: now,
            updated_at: now,
        };
        conn.execute(
            "INSERT INTO sessions (id, agent, project, goal, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                session.id,
                session.agent,
                session.project,
                session.goal,
                "running",
                now.to_rfc3339(),
                now.to_rfc3339()
            ],
        )
        .map_err(|e| SessionError::Io(format!("create: {e}")))?;
        Ok(session)
    }

    pub fn get(&self, id: &str) -> Result<Option<Session>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, agent, project, goal, status, created_at, updated_at
                 FROM sessions WHERE id = ?1",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let found = stmt
            .query_row(params![id], Self::parse_session)
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(found)
    }

    pub fn list(&self, project: Option<&str>) -> Result<Vec<Session>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, agent, project, goal, status, created_at, updated_at FROM sessions",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], Self::parse_session)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            let session = row.map_err(|e| SessionError::Io(e.to_string()))?;
            if project.map_or(true, |p| session.project == p) {
                out.push(session);
            }
        }
        Ok(out)
    }

    pub fn set_status(&self, id: &str, status: SessionStatus) -> Result<(), SessionError> {
        let conn = self.lock()?;
        let label = match status {
            SessionStatus::Running => "running",
            SessionStatus::Waiting => "waiting",
            SessionStatus::Stopped => "stopped",
            SessionStatus::Completed => "completed",
            SessionStatus::Failed => "failed",
            SessionStatus::Unknown => "unknown",
        };
        let changed = conn
            .execute(
                "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![label, Utc::now().to_rfc3339(), id],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(SessionError::NotFound(id.to_string()));
        }
        Ok(())
    }

    pub fn append(&self, id: &str, role: &str, text: &str) -> Result<(), SessionError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, ?3, ?4)",
            params![id, Utc::now().to_rfc3339(), role, text],
        )
        .map_err(|e| SessionError::Io(format!("append: {e}")))?;
        conn.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![Utc::now().to_rfc3339(), id],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(())
    }

    pub(crate) fn instructions(
        &self,
        id: &str,
    ) -> Result<Option<crate::instructions::Instructions>, String> {
        let conn = self.lock().map_err(|error| error.to_string())?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM session_instructions WHERE session_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        payload
            .map(|text| serde_json::from_str(&text))
            .transpose()
            .map_err(|error| error.to_string())
    }

    pub(crate) fn save_instructions(
        &self,
        id: &str,
        instructions: &crate::instructions::Instructions,
    ) -> Result<(), String> {
        let payload = serde_json::to_string(instructions).map_err(|error| error.to_string())?;
        self.lock()
            .map_err(|error| error.to_string())?
            .execute(
                "INSERT INTO session_instructions (session_id, payload) VALUES (?1, ?2)
             ON CONFLICT (session_id) DO UPDATE SET payload = excluded.payload",
                params![id, payload],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// Keep a user's attachment references adjacent to their text even if
    /// other turns or tools are writing to the same transcript.
    pub(crate) fn append_chat_user(
        &self,
        id: &str,
        text: &str,
        ids: &[&str],
    ) -> Result<i64, SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<i64> {
            let tx = conn.transaction()?;
            let at = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'user', ?3)",
                params![id, at, text],
            )?;
            let index = tx.last_insert_rowid();
            if !ids.is_empty() {
                let refs = serde_json::json!({"ids": ids}).to_string();
                tx.execute("INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'attachments', ?3)", params![id, at, refs])?;
            }
            tx.execute("DELETE FROM session_rewinds WHERE session_id=?1", [id])?;
            tx.execute("UPDATE sessions SET updated_at = ?1 WHERE id = ?2", params![at, id])?;
            tx.commit()?;
            Ok(index)
        })().map_err(|err| SessionError::Io(format!("append: {err}")))
    }

    pub(crate) fn rewind(
        &self,
        session: &str,
    ) -> Result<Option<(String, Option<i64>, String)>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT id, boundary, plan FROM session_rewinds WHERE session_id=?1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(crate) fn mark_reverted(
        &self,
        session: &str,
        id: &str,
        boundary: Option<i64>,
        plan: &str,
    ) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE transcript SET rewind_id=?2 WHERE session_id=?1 AND id>=?3 AND rewind_id IS NULL",
                params![session, id, boundary],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO session_rewinds (session_id,id,boundary,plan) VALUES (?1,?2,?3,?4)",
                params![session, id, boundary, plan],
            )?;
            tx.execute("UPDATE sessions SET updated_at=?2 WHERE id=?1", params![session, Utc::now().to_rfc3339()])?;
            tx.commit()
        })().map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(crate) fn mark_redone(&self, session: &str, id: &str) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE transcript SET rewind_id=NULL WHERE session_id=?1 AND rewind_id=?2",
                params![session, id],
            )?;
            tx.execute(
                "DELETE FROM session_rewinds WHERE session_id=?1 AND id=?2",
                params![session, id],
            )?;
            tx.execute(
                "UPDATE sessions SET updated_at=?2 WHERE id=?1",
                params![session, Utc::now().to_rfc3339()],
            )?;
            tx.commit()
        })()
        .map_err(|e| SessionError::Io(e.to_string()))
    }

    /// Record that `session_id` is a run of `card_id`.
    pub fn link_card(&self, card_id: &str, session_id: &str) -> Result<(), SessionError> {
        self.lock()?
            .execute(
                "INSERT OR IGNORE INTO card_sessions (card_id, session_id, created_at)
                 VALUES (?1, ?2, ?3)",
                params![card_id, session_id, Utc::now().to_rfc3339()],
            )
            .map_err(|e| SessionError::Io(format!("link card: {e}")))?;
        Ok(())
    }

    /// Whether a session is a card run.
    pub fn is_card_run(&self, session_id: &str) -> Result<bool, SessionError> {
        self.card_for_session(session_id).map(|card| card.is_some())
    }

    pub(crate) fn card_for_session(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT card_id FROM card_sessions WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    /// Run sessions of a card, newest first.
    pub fn card_sessions(&self, card_id: &str) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT session_id FROM card_sessions WHERE card_id = ?1
                 ORDER BY created_at DESC, rowid DESC",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| row.get(0))
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<String>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub fn transcript(&self, id: &str) -> Result<Vec<TranscriptEntry>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT t.at, t.role, t.text, t.id, t.rewind_id IS NOT NULL,
                coalesce(t.rewind_id = r.id, 0)
                FROM transcript t LEFT JOIN session_rewinds r ON r.session_id=t.session_id
                WHERE t.session_id = ?1 ORDER BY t.id",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![id], |row| {
                let at: String = row.get(0)?;
                Ok(TranscriptEntry {
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    role: row.get(1)?,
                    text: row.get(2)?,
                    index: row.get(3)?,
                    reverted: row.get(4)?,
                    redoable: row.get(5)?,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn recent_shell_commands(
        &self,
        id: &str,
        terminal: &str,
    ) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT substr(json_extract(text, '$.arguments.command'), 1, 240),
                    json_type(text, '$.arguments.secret_env') IS NOT NULL
             FROM transcript
             WHERE session_id=?1 AND role='tool' AND rewind_id IS NULL
               AND CASE WHEN json_valid(text) THEN json_extract(text, '$.name')='managed_shell'
                    AND coalesce(json_extract(text, '$.arguments.terminal'), 'default')=?2
                    AND json_type(text, '$.arguments.command')='text' ELSE 0 END
             ORDER BY id DESC LIMIT 8",
            )
            .map_err(|err| SessionError::Io(err.to_string()))?;
        let commands = stmt
            .query_map(params![id, terminal], |row| {
                let hidden: bool = row.get(1)?;
                let text: String = row.get(0)?;
                Ok(if hidden {
                    "[REDACTED command]".into()
                } else {
                    crate::terminal::redact(&text, &[])
                })
            })
            .map_err(|err| SessionError::Io(err.to_string()))?;
        let mut commands = commands
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| SessionError::Io(err.to_string()))?;
        commands.reverse();
        Ok(commands)
    }

    /// Queue an injection. The caller receives a stable ID and can check its
    /// delivery state; a replayed ID never creates a second injection.
    pub fn inject(
        &self,
        session_id: &str,
        kind: InjectionKind,
        text: &str,
    ) -> Result<Injection, SessionError> {
        let conn = self.lock()?;
        let session = conn
            .query_row(
                "SELECT id FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?
            .ok_or_else(|| SessionError::NotFound(session_id.to_string()))?;
        let _ = session;
        let injection = Injection {
            id: format!("inj-{}", Uuid::new_v4()),
            session_id: session_id.to_string(),
            kind,
            text: text.to_string(),
            state: InjectionState::Pending,
            created_at: Utc::now(),
            delivered_at: None,
        };
        conn.execute(
            "INSERT INTO injections (id, session_id, kind, text, state, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                injection.id,
                injection.session_id,
                match injection.kind {
                    InjectionKind::Steer => "steer",
                    InjectionKind::Queue => "queue",
                    InjectionKind::Stop => "stop",
                },
                injection.text,
                "pending",
                injection.created_at.to_rfc3339()
            ],
        )
        .map_err(|e| SessionError::Io(format!("inject: {e}")))?;
        Ok(injection)
    }

    pub fn injections(&self, session_id: &str) -> Result<Vec<Injection>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, kind, text, state, created_at, delivered_at
                 FROM injections WHERE session_id = ?1 ORDER BY created_at",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![session_id], |row| {
                let kind: String = row.get(2)?;
                let state: String = row.get(4)?;
                let created: String = row.get(5)?;
                let delivered: Option<String> = row.get(6)?;
                Ok(Injection {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    kind: match kind.as_str() {
                        "steer" => InjectionKind::Steer,
                        "queue" => InjectionKind::Queue,
                        _ => InjectionKind::Stop,
                    },
                    text: row.get(3)?,
                    state: match state.as_str() {
                        "delivered" => InjectionState::Delivered,
                        "rejected" => InjectionState::Rejected,
                        _ => InjectionState::Pending,
                    },
                    created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    delivered_at: delivered
                        .map(|v| v.parse().map_err(|_| rusqlite::Error::InvalidQuery))
                        .transpose()?,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    /// Take the oldest pending injection and mark it delivered. The worker
    /// calls this between tool calls; stop must be handled before steer.
    pub fn take_injection(&self, session_id: &str) -> Result<Option<Injection>, SessionError> {
        let pending: Vec<Injection> = self
            .injections(session_id)?
            .into_iter()
            .filter(|i| i.state == InjectionState::Pending)
            .collect();
        let Some(injection) = pending.first() else {
            return Ok(None);
        };
        let conn = self.lock()?;
        conn.execute(
            "UPDATE injections SET state = 'delivered', delivered_at = ?1 WHERE id = ?2",
            params![Utc::now().to_rfc3339(), injection.id],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(Some(Injection {
            state: InjectionState::Delivered,
            delivered_at: Some(Utc::now()),
            ..injection.clone()
        }))
    }

    /// An unknown turn is resolved only by an explicit operator decision.
    pub fn reconcile(&self, session_id: &str, status: SessionStatus) -> Result<(), SessionError> {
        if matches!(
            status,
            SessionStatus::Running | SessionStatus::Waiting | SessionStatus::Unknown
        ) {
            return Err(SessionError::Io(
                "reconciliation must choose completed, failed or stopped".to_string(),
            ));
        }
        let current = self
            .get(session_id)?
            .ok_or_else(|| SessionError::NotFound(session_id.to_string()))?;
        if current.status != SessionStatus::Unknown {
            return Err(SessionError::Io(format!(
                "session {} is {:?}, not unknown",
                session_id, current.status
            )));
        }
        self.set_status(session_id, status)
    }

    /// Search goals and transcript text in one project. Results carry the
    /// session id so the operator can open the exact context.
    pub fn search(&self, project: &str, needle: &str) -> Result<Vec<Session>, SessionError> {
        let conn = self.lock()?;
        let pattern = format!("%{needle}%");
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at
                 FROM sessions s LEFT JOIN transcript t ON t.session_id = s.id
                 WHERE s.project = ?1 AND (s.goal LIKE ?2 OR t.text LIKE ?2)
                 ORDER BY s.updated_at DESC",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project, pattern], Self::parse_session)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub fn is_stopped(&self, session_id: &str) -> bool {
        self.get(session_id)
            .ok()
            .flatten()
            .is_some_and(|s| s.status == SessionStatus::Stopped)
    }
}
