//! Persistent memory for trusted callers. Select project and user identities
//! from the authenticated run, not from model input. History is never injected
//! into a run automatically.

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::Path,
    sync::{Mutex, MutexGuard},
    time::Duration,
};
use uuid::Uuid;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/memory.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

/// Visibility of a memory item. A private preference belongs to a user in
/// one project, not to every project that user can access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryScope {
    Project { project: String },
    Private { project: String, user: String },
    Global,
}

/// Inspectable current revision and the source of its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub scope: MemoryScope,
    pub source: String,
    pub revision: i64,
    pub text: String,
}

/// Transcript entry scoped to the current project and user. The session ID
/// is the source; this is not a learned fact or preference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHistory {
    pub id: String,
    pub session: String,
    pub revision: i64,
    pub text: String,
}

/// An out-of-scope item is indistinguishable from an absent one.
#[derive(Debug)]
pub enum MemoryError {
    NotFound,
    Conflict,
    Storage(rusqlite::Error),
    Backend(String),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("memory item not found"),
            Self::Conflict => f.write_str("memory revision is stale"),
            Self::Storage(err) => write!(f, "memory storage: {err}"),
            Self::Backend(err) => write!(f, "memory storage: {err}"),
        }
    }
}

impl std::error::Error for MemoryError {}

impl From<rusqlite::Error> for MemoryError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(err)
    }
}

crate::store_facade::store_facade! {
    /// Durable memory catalog. Each caller can open an independent connection.
    MemoryStore(MemoryStorage, SqliteMemoryStore) -> MemoryError;
    []
    fn insert(&self, scope: MemoryScope, source: &str, text: &str) -> Result<MemoryEntry, MemoryError>;
    fn change(&self, project: &str, user: &str, selection: EditableScope, id: &str, revision: i64, correction: Option<(&str, &str)>) -> Result<Option<MemoryEntry>, MemoryError>;
    fn inspect(&self, project: &str, user: &str, id: &str) -> Result<Option<MemoryEntry>, MemoryError>;
    fn context(&self, project: &str, user: &str) -> Result<Vec<MemoryEntry>, MemoryError>;
    fn append_history(&self, project: &str, user: &str, session: &str, text: &str) -> Result<SessionHistory, MemoryError>;
    fn search_history(&self, project: &str, user: &str, needle: &str) -> Result<Vec<SessionHistory>, MemoryError>;
    fn inspect_history(&self, project: &str, user: &str, id: &str) -> Result<Option<SessionHistory>, MemoryError>;
    fn change_history(&self, project: &str, user: &str, id: &str, revision: i64, text: Option<&str>) -> Result<Option<SessionHistory>, MemoryError>;
}

#[derive(Clone, Copy)]
enum EditableScope {
    Local,
    Global,
}

#[derive(Debug)]
struct SqliteMemoryStore {
    db: Mutex<Connection>,
}

/// Worker-visible scope. It cannot create, correct, or forget global items.
pub struct MemoryView<'a> {
    store: &'a MemoryStore,
    project: &'a str,
    user: &'a str,
}

const VISIBLE: &str = "(kind = 'global' OR (project = ?1 AND
    (kind = 'project' OR (kind = 'private' AND owner = ?2))))";
const LOCAL: &str = "(project = ?1 AND (kind = 'project' OR (kind = 'private' AND owner = ?2)))";
const GLOBAL: &str = "kind = 'global' AND project = ?1 AND owner = ?2";

fn entry(row: &Row<'_>) -> rusqlite::Result<MemoryEntry> {
    let scope = match row.get::<_, String>("kind")?.as_str() {
        "project" => MemoryScope::Project {
            project: row.get("project")?,
        },
        "private" => MemoryScope::Private {
            project: row.get("project")?,
            user: row.get("owner")?,
        },
        "global" => MemoryScope::Global,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(MemoryEntry {
        id: row.get("id")?,
        scope,
        source: row.get("source")?,
        revision: row.get("revision")?,
        text: row.get("text")?,
    })
}

fn history(row: &Row<'_>) -> rusqlite::Result<SessionHistory> {
    Ok(SessionHistory {
        id: row.get("id")?,
        session: row.get("session")?,
        revision: row.get("revision")?,
        text: row.get("text")?,
    })
}

impl MemoryStore {
    /// Bind a view to the trusted project and user identities.
    pub fn view<'a>(&'a self, project: &'a str, user: &'a str) -> MemoryView<'a> {
        MemoryView {
            store: self,
            project,
            user,
        }
    }

    /// Explicit operator action: create a new global convention. This never
    /// changes the scope of an existing item.
    pub fn share_convention(&self, source: &str, text: &str) -> Result<MemoryEntry, MemoryError> {
        self.insert(MemoryScope::Global, source, text)
    }

    /// Explicit operator action: correct a global convention, not a local item.
    pub fn correct_convention(
        &self,
        id: &str,
        revision: i64,
        source: &str,
        text: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        self.change(
            "",
            "",
            EditableScope::Global,
            id,
            revision,
            Some((source, text)),
        )?
        .ok_or(MemoryError::NotFound)
    }

    /// Explicit operator action: forget a global convention.
    pub fn forget_convention(&self, id: &str, revision: i64) -> Result<(), MemoryError> {
        self.change("", "", EditableScope::Global, id, revision, None)?;
        Ok(())
    }
}

impl SqliteMemoryStore {
    /// Open the catalog and enable SQLite's secure deletion for live pages.
    fn open(path: &Path) -> Result<Self, MemoryError> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS memory_items (
                 id TEXT PRIMARY KEY, kind TEXT NOT NULL
                     CHECK (kind IN ('project', 'private', 'global')),
                 project TEXT NOT NULL, owner TEXT NOT NULL,
                 source TEXT NOT NULL, revision INTEGER NOT NULL, text TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS memory_history (
                 id TEXT PRIMARY KEY, project TEXT NOT NULL, owner TEXT NOT NULL,
                 session TEXT NOT NULL, revision INTEGER NOT NULL, text TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS memory_history_scope ON memory_history(project, owner);",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, MemoryError> {
        self.db
            .lock()
            .map_err(|_| MemoryError::Storage(rusqlite::Error::UnwindingPanic))
    }

    fn insert(
        &self,
        scope: MemoryScope,
        source: &str,
        text: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        let id = Uuid::new_v4().to_string();
        let (kind, project, owner) = match &scope {
            MemoryScope::Project { project } => ("project", project.as_str(), ""),
            MemoryScope::Private { project, user } => ("private", project.as_str(), user.as_str()),
            MemoryScope::Global => ("global", "", ""),
        };
        Ok(self.lock()?.query_row(
            "INSERT INTO memory_items (id, kind, project, owner, source, revision, text)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6) RETURNING *",
            params![id, kind, project, owner, source, text],
            entry,
        )?)
    }

    /// Use one writer transaction for the scope check and the mutation.
    fn change(
        &self,
        project: &str,
        user: &str,
        selection: EditableScope,
        id: &str,
        revision: i64,
        correction: Option<(&str, &str)>,
    ) -> Result<Option<MemoryEntry>, MemoryError> {
        let db = self.lock()?;
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        let predicate = match selection {
            EditableScope::Local => LOCAL,
            EditableScope::Global => GLOBAL,
        };
        let current: i64 = tx
            .query_row(
                &format!("SELECT revision FROM memory_items WHERE {predicate} AND id = ?3"),
                params![project, user, id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(MemoryError::NotFound)?;
        if current != revision {
            return Err(MemoryError::Conflict);
        }
        let updated = if let Some((source, text)) = correction {
            Some(tx.query_row(
                "UPDATE memory_items SET revision = revision + 1, source = ?2, text = ?3
                 WHERE id = ?1 RETURNING *",
                params![id, source, text],
                entry,
            )?)
        } else {
            tx.execute("DELETE FROM memory_items WHERE id = ?1", [id])?;
            None
        };
        tx.commit()?;
        Ok(updated)
    }
}

impl MemoryView<'_> {
    /// Record a fact in this project only.
    pub fn remember_fact(&self, source: &str, text: &str) -> Result<MemoryEntry, MemoryError> {
        self.store.insert(
            MemoryScope::Project {
                project: self.project.into(),
            },
            source,
            text,
        )
    }

    /// Record a preference private to this user in this project.
    pub fn remember_preference(
        &self,
        source: &str,
        text: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        self.store.insert(
            MemoryScope::Private {
                project: self.project.into(),
                user: self.user.into(),
            },
            source,
            text,
        )
    }

    /// Read one item if it is visible to the current run.
    pub fn inspect(&self, id: &str) -> Result<Option<MemoryEntry>, MemoryError> {
        self.store.inspect(self.project, self.user, id)
    }

    /// Load only visible facts, preferences, and explicitly shared rules.
    pub fn context(&self) -> Result<Vec<MemoryEntry>, MemoryError> {
        self.store.context(self.project, self.user)
    }

    /// Replace local text and source if the caller has the current revision.
    pub fn correct(
        &self,
        id: &str,
        revision: i64,
        source: &str,
        text: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        self.store
            .change(
                self.project,
                self.user,
                EditableScope::Local,
                id,
                revision,
                Some((source, text)),
            )?
            .ok_or(MemoryError::NotFound)
    }

    /// Delete a local item if the caller has the current revision.
    pub fn forget(&self, id: &str, revision: i64) -> Result<(), MemoryError> {
        self.store.change(
            self.project,
            self.user,
            EditableScope::Local,
            id,
            revision,
            None,
        )?;
        Ok(())
    }

    /// Append a transcript entry to this user's project history.
    pub fn append_history(&self, session: &str, text: &str) -> Result<SessionHistory, MemoryError> {
        self.store
            .append_history(self.project, self.user, session, text)
    }

    /// Search history using a literal substring. This never searches facts.
    pub fn search_history(&self, needle: &str) -> Result<Vec<SessionHistory>, MemoryError> {
        self.store.search_history(self.project, self.user, needle)
    }

    /// Read one transcript entry within the bound user and project.
    pub fn inspect_history(&self, id: &str) -> Result<Option<SessionHistory>, MemoryError> {
        self.store.inspect_history(self.project, self.user, id)
    }

    /// Correct or redact a history entry without changing its source session.
    pub fn correct_history(
        &self,
        id: &str,
        revision: i64,
        text: &str,
    ) -> Result<SessionHistory, MemoryError> {
        self.change_history(id, revision, Some(text))?
            .ok_or(MemoryError::NotFound)
    }

    /// Delete one transcript entry if the caller has the current revision.
    pub fn forget_history(&self, id: &str, revision: i64) -> Result<(), MemoryError> {
        self.change_history(id, revision, None)?;
        Ok(())
    }

    fn change_history(
        &self,
        id: &str,
        revision: i64,
        text: Option<&str>,
    ) -> Result<Option<SessionHistory>, MemoryError> {
        self.store
            .change_history(self.project, self.user, id, revision, text)
    }
}

impl SqliteMemoryStore {
    fn inspect(
        &self,
        project: &str,
        user: &str,
        id: &str,
    ) -> Result<Option<MemoryEntry>, MemoryError> {
        Ok(self
            .lock()?
            .query_row(
                &format!("SELECT * FROM memory_items WHERE {VISIBLE} AND id = ?3"),
                params![project, user, id],
                entry,
            )
            .optional()?)
    }

    fn context(&self, project: &str, user: &str) -> Result<Vec<MemoryEntry>, MemoryError> {
        let db = self.lock()?;
        let mut stmt = db.prepare(&format!(
            "SELECT * FROM memory_items WHERE {VISIBLE} ORDER BY rowid"
        ))?;
        let rows = stmt.query_map(params![project, user], entry)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn append_history(
        &self,
        project: &str,
        user: &str,
        session: &str,
        text: &str,
    ) -> Result<SessionHistory, MemoryError> {
        Ok(self.lock()?.query_row(
            "INSERT INTO memory_history (id, project, owner, session, revision, text)
             VALUES (?1, ?2, ?3, ?4, 1, ?5) RETURNING *",
            params![Uuid::new_v4().to_string(), project, user, session, text],
            history,
        )?)
    }

    fn search_history(
        &self,
        project: &str,
        user: &str,
        needle: &str,
    ) -> Result<Vec<SessionHistory>, MemoryError> {
        let db = self.lock()?;
        let mut stmt = db.prepare(
            "SELECT * FROM memory_history WHERE project = ?1 AND owner = ?2
                 AND instr(text, ?3) > 0 ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![project, user, needle], history)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn inspect_history(
        &self,
        project: &str,
        user: &str,
        id: &str,
    ) -> Result<Option<SessionHistory>, MemoryError> {
        Ok(self
            .lock()?
            .query_row(
                "SELECT * FROM memory_history WHERE project = ?1 AND owner = ?2 AND id = ?3",
                params![project, user, id],
                history,
            )
            .optional()?)
    }

    fn change_history(
        &self,
        project: &str,
        user: &str,
        id: &str,
        revision: i64,
        text: Option<&str>,
    ) -> Result<Option<SessionHistory>, MemoryError> {
        let db = self.lock()?;
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        let current: i64 = tx
            .query_row(
                "SELECT revision FROM memory_history WHERE project = ?1 AND owner = ?2 AND id = ?3",
                params![project, user, id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(MemoryError::NotFound)?;
        if revision != current {
            return Err(MemoryError::Conflict);
        }
        let updated = if let Some(text) = text {
            Some(tx.query_row(
                "UPDATE memory_history SET revision = revision + 1, text = ?2
                 WHERE id = ?1 RETURNING *",
                params![id, text],
                history,
            )?)
        } else {
            tx.execute("DELETE FROM memory_history WHERE id = ?1", [id])?;
            None
        };
        tx.commit()?;
        Ok(updated)
    }
}
