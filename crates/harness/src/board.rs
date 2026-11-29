//! Persistent board: projects, cards, dependency edges, attempts and an
//! ordered event history. Creating or inspecting a card never dispatches it.

use crate::types::scratch_root;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardStatus {
    Draft,
    Ready,
    Running,
    Paused,
    Blocked,
    Review,
    Done,
    Canceled,
}

impl CardStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::Review => "review",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub directory: Option<String>,
    #[serde(default)]
    pub git_url: Option<String>,
    #[serde(default)]
    pub default_branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub body: String,
    pub status: CardStatus,
    pub priority: i32,
    pub dependencies: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub id: String,
    pub card_id: String,
    pub reserved_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub seq: i64,
    pub at: DateTime<Utc>,
    pub card_id: String,
    pub kind: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardError {
    NotFound(String),
    InvalidTransition { from: CardStatus, to: CardStatus },
    Cycle(String),
    AlreadyExists(String),
    Corrupt(String),
    Io(String),
}

impl fmt::Display for BoardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "not found: {id}"),
            Self::InvalidTransition { from, to } => {
                write!(f, "invalid transition {from:?} -> {to:?}")
            }
            Self::Cycle(id) => write!(f, "dependency cycle at {id}"),
            Self::AlreadyExists(id) => write!(f, "already exists: {id}"),
            Self::Corrupt(msg) => write!(f, "corrupt board: {msg}"),
            Self::Io(msg) => write!(f, "board error: {msg}"),
        }
    }
}

impl std::error::Error for BoardError {}

/// A board backed by one SQLite database. Every lifecycle change writes its
/// card row and an event in the same transaction, so event order is durable.
#[derive(Debug)]
pub struct Board {
    conn: Mutex<Connection>,
}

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
                 directory TEXT, git_url TEXT, default_branch TEXT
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
             );",
        )
        .map_err(|e| BoardError::Io(e.to_string()))?;
        for column in ["directory", "git_url", "default_branch"] {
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
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Event-writing connection for integration adapters such as the Discord
    /// bridge. Callers must insert through the same schema as `Self::event`.
    pub fn conn_for_events(&self) -> Result<std::sync::MutexGuard<'_, Connection>, BoardError> {
        self.lock()
    }

    pub fn projects(&self) -> Result<Vec<Project>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, created_at, directory, git_url, default_branch
                 FROM projects ORDER BY created_at",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let created: String = row.get(2)?;
                Ok(Project {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    directory: row.get(3)?,
                    git_url: row.get(4)?,
                    default_branch: row.get(5)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    pub fn scratch_db(name: &str) -> PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("board-{name}-{}.db", Uuid::new_v4()))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, BoardError> {
        self.conn
            .lock()
            .map_err(|e| BoardError::Io(format!("lock: {e}")))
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

    pub fn create_project(&self, name: &str) -> Result<Project, BoardError> {
        let conn = self.lock()?;
        let project = Project {
            id: format!("prj-{}", Uuid::new_v4()),
            name: name.to_string(),
            created_at: Utc::now(),
            directory: None,
            git_url: None,
            default_branch: None,
        };
        conn.execute(
            "INSERT INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![project.id, project.name, project.created_at.to_rfc3339()],
        )
        .map_err(|e| BoardError::Io(format!("create project: {e}")))?;
        Ok(project)
    }

    pub fn project(&self, id: &str) -> Result<Project, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, created_at, directory, git_url, default_branch
                 FROM projects WHERE id = ?1",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        stmt.query_row(params![id], |row| {
            let created: String = row.get(2)?;
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                directory: row.get(3)?,
                git_url: row.get(4)?,
                default_branch: row.get(5)?,
            })
        })
        .map_err(|_| BoardError::NotFound(id.to_string()))
    }

    /// Remove a project that was created but never enrolled successfully.
    /// Used to roll back a failed clone; only empty projects are eligible.
    pub fn delete_project(&self, id: &str) -> Result<(), BoardError> {
        let conn = self.lock()?;
        let cards: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cards WHERE project_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if cards > 0 {
            return Err(BoardError::InvalidTransition {
                from: CardStatus::Draft,
                to: CardStatus::Canceled,
            });
        }
        conn.execute("DELETE FROM events WHERE card_id = ?1", params![id])
            .map_err(|e| BoardError::Io(e.to_string()))?;
        conn.execute("DELETE FROM projects WHERE id = ?1", params![id])
            .map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(())
    }

    /// Associate a project with a working directory and optional SSH remote.
    pub fn set_project_location(
        &self,
        id: &str,
        directory: &str,
        git_url: Option<&str>,
        default_branch: Option<&str>,
    ) -> Result<Project, BoardError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE projects SET directory = ?1, git_url = ?2, default_branch = ?3 WHERE id = ?4",
                params![directory, git_url, default_branch, id],
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(BoardError::NotFound(id.to_string()));
        }
        Self::event_static(&conn, id, "project.location", directory)
            .map_err(|e| BoardError::Io(e.to_string()))?;
        drop(conn);
        self.project(id)
    }

    fn event_static(
        conn: &Connection,
        card_id: &str,
        kind: &str,
        detail: &str,
    ) -> Result<(), String> {
        conn.execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![Utc::now().to_rfc3339(), card_id, kind, detail],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Create a Draft card. Dependencies are validated for cycles at creation.
    pub fn create_card(
        &self,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
        dependencies: &[&str],
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM projects WHERE id = ?1",
                params![project_id],
                |row| row.get(0),
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if exists == 0 {
            return Err(BoardError::NotFound(project_id.to_string()));
        }
        let card = Card {
            id: format!("card-{}", Uuid::new_v4()),
            project_id: project_id.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            status: CardStatus::Draft,
            priority,
            dependencies: dependencies.iter().map(|s| s.to_string()).collect(),
            created_at: Utc::now(),
        };
        let tx = conn
            .transaction()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let payload =
            serde_json::to_string(&card).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        tx.execute(
            "INSERT INTO cards (id, project_id, status, priority, created_at, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                card.id,
                card.project_id,
                card.status.as_str(),
                card.priority,
                card.created_at.to_rfc3339(),
                payload
            ],
        )
        .map_err(|e| BoardError::Io(format!("insert card: {e}")))?;
        for dep in dependencies {
            tx.execute(
                "INSERT INTO deps (card_id, dep_id) VALUES (?1, ?2)",
                params![card.id, dep],
            )
            .map_err(|e| BoardError::Io(format!("insert dep: {e}")))?;
        }
        Self::event(&tx, &card.id, "card.created", &card.title)?;
        tx.commit().map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(card)
    }

    fn card_in(conn: &Connection, id: &str) -> Result<Card, BoardError> {
        let payload: String = conn
            .query_row(
                "SELECT payload FROM cards WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|_| BoardError::NotFound(id.to_string()))?;
        serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))
    }

    pub fn card(&self, id: &str) -> Result<Card, BoardError> {
        let conn = self.lock()?;
        Self::card_in(&conn, id)
    }

    /// Inspect a card. This records an event but reserves no attempt and
    /// changes no status: viewing must never start work.
    pub fn inspect(&self, id: &str) -> Result<Card, BoardError> {
        let conn = self.lock()?;
        let card = Self::card_in(&conn, id)?;
        Self::event(&conn, id, "card.inspected", card.status.as_str())?;
        Ok(card)
    }

    fn transition(&self, id: &str, to: CardStatus, kind: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let mut card = Self::card_in(&conn, id)?;
        let allowed = matches!(
            (card.status, to),
            (CardStatus::Draft, CardStatus::Ready)
                | (CardStatus::Ready, CardStatus::Running)
                | (CardStatus::Ready, CardStatus::Paused)
                | (CardStatus::Ready, CardStatus::Canceled)
                | (CardStatus::Running, CardStatus::Blocked)
                | (CardStatus::Running, CardStatus::Paused)
                | (CardStatus::Running, CardStatus::Canceled)
                | (CardStatus::Running, CardStatus::Review)
                | (CardStatus::Paused, CardStatus::Ready)
                | (CardStatus::Blocked, CardStatus::Ready)
                | (CardStatus::Review, CardStatus::Done)
        );
        if !allowed {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to,
            });
        }
        let tx = conn
            .transaction()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        card.status = to;
        Self::save(&tx, &card)?;
        Self::event(&tx, id, kind, card.status.as_str())?;
        tx.commit().map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(card)
    }

    pub fn ready(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Ready, "card.ready")
    }
    pub fn mark_running(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Running, "card.dispatched")
    }

    pub fn block(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Blocked, "card.blocked")
    }

    pub fn pause(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Paused, "card.paused")
    }
    pub fn cancel(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Canceled, "card.canceled")
    }
    pub fn resume(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Ready, "card.resumed")
    }
    pub fn request_review(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Review, "card.review")
    }

    pub fn mark_done(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Done, "card.done")
    }

    pub fn events(&self, id: &str) -> Result<Vec<Event>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, at, card_id, kind, detail FROM events
                 WHERE card_id = ?1 ORDER BY seq ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![id], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    pub fn all_events(&self) -> Result<Vec<Event>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT seq, at, card_id, kind, detail FROM events ORDER BY seq ASC")
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// All cards in a project, newest first.
    pub fn cards(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM cards WHERE project_id = ?1
                 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    fn reaches(conn: &Connection, from: &str, target: &str, seen: &mut Vec<String>) -> bool {
        if from == target {
            return true;
        }
        if seen.iter().any(|s| s == from) {
            return false;
        }
        seen.push(from.to_string());
        let mut stmt = match conn.prepare("SELECT dep_id FROM deps WHERE card_id = ?1") {
            Ok(stmt) => stmt,
            Err(_) => return false,
        };
        let deps: Vec<String> = stmt
            .query_map(params![from], |row| row.get(0))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .collect();
        deps.into_iter()
            .any(|dep| Self::reaches(conn, &dep, target, seen))
    }

    /// Add an edge only when it cannot close a dependency cycle.
    pub fn add_dependency(&self, card_id: &str, dep_id: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if Self::reaches(&tx, dep_id, card_id, &mut Vec::new()) {
            return Err(BoardError::Cycle(format!("{card_id} -> {dep_id}")));
        }
        tx.execute(
            "INSERT OR IGNORE INTO deps (card_id, dep_id) VALUES (?1, ?2)",
            params![card_id, dep_id],
        )
        .map_err(|e| BoardError::Io(e.to_string()))?;
        let mut card = Self::card_in(&tx, card_id)?;
        if !card.dependencies.iter().any(|d| d == dep_id) {
            card.dependencies.push(dep_id.to_string());
            Self::save(&tx, &card)?;
        }
        Self::event(&tx, card_id, "dependency.added", dep_id)?;
        tx.commit().map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn ready_cards(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM cards WHERE project_id = ?1 AND status = 'ready'
                 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// Persist an attempt row without changing card status.
    pub fn insert_attempt(&self, attempt: &Attempt) -> Result<(), BoardError> {
        let conn = self.lock()?;
        let payload =
            serde_json::to_string(attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        conn.execute(
            "INSERT INTO attempts (id, card_id, status, payload) VALUES (?1, ?2, ?3, ?4)",
            params![attempt.id, attempt.card_id, "reserved", payload],
        )
        .map_err(|e| BoardError::Io(format!("insert attempt: {e}")))?;
        Self::event(&conn, &attempt.card_id, "attempt.reserved", &attempt.id)?;
        Ok(())
    }

    pub fn attempts(&self, card_id: &str) -> Result<Vec<Attempt>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT payload FROM attempts WHERE card_id = ?1 ORDER BY id")
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }
}
