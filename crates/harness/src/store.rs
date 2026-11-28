//! Durable and in-memory claim stores.
//!
//! The store owns the atomic primitive: a whole-file path can be inserted only
//! once, and an existing claim can change owner only through a compare-and-swap
//! on its generation. Both implementations expose the same contract so tests
//! can run fast in memory and the deployed service can use SQLite.

use crate::types::{ClaimError, FileClaim};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::fmt::Debug;
use std::path::Path;
use std::sync::Mutex;

pub trait ClaimStore: Send + Sync + Debug {
    /// Insert a claim only if the path is currently unclaimed.
    fn insert(&self, claim: &FileClaim) -> Result<(), ClaimError>;
    fn get(&self, path: &str) -> Result<Option<FileClaim>, ClaimError>;
    /// Replace an existing claim only if its generation still equals `expected`.
    fn cas(&self, path: &str, expected: u64, claim: FileClaim) -> Result<(), ClaimError>;
    /// Remove a claim only if its generation still equals `expected`.
    fn remove(&self, path: &str, expected: u64) -> Result<(), ClaimError>;
    fn list(&self) -> Result<Vec<FileClaim>, ClaimError>;
}

/// Fast store for deterministic unit tests.
#[derive(Debug, Default)]
pub struct MemoryStore {
    claims: Mutex<HashMap<String, FileClaim>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ClaimStore for MemoryStore {
    fn insert(&self, claim: &FileClaim) -> Result<(), ClaimError> {
        let mut claims = self
            .claims
            .lock()
            .map_err(|e| ClaimError::Io(format!("store lock poisoned: {e}")))?;
        if let Some(existing) = claims.get(&claim.path) {
            return Err(ClaimError::Conflict {
                path: claim.path.clone(),
                owner: existing.owner.clone(),
            });
        }
        claims.insert(claim.path.clone(), claim.clone());
        Ok(())
    }

    fn get(&self, path: &str) -> Result<Option<FileClaim>, ClaimError> {
        let claims = self
            .claims
            .lock()
            .map_err(|e| ClaimError::Io(format!("store lock poisoned: {e}")))?;
        Ok(claims.get(path).cloned())
    }

    fn cas(&self, path: &str, expected: u64, claim: FileClaim) -> Result<(), ClaimError> {
        let mut claims = self
            .claims
            .lock()
            .map_err(|e| ClaimError::Io(format!("store lock poisoned: {e}")))?;
        let actual = claims
            .get(path)
            .map(|c| c.generation)
            .ok_or_else(|| ClaimError::NotFound(path.to_string()))?;
        if actual != expected {
            return Err(ClaimError::StaleGeneration {
                path: path.to_string(),
                expected,
                actual,
            });
        }
        claims.insert(path.to_string(), claim);
        Ok(())
    }

    fn remove(&self, path: &str, expected: u64) -> Result<(), ClaimError> {
        let mut claims = self
            .claims
            .lock()
            .map_err(|e| ClaimError::Io(format!("store lock poisoned: {e}")))?;
        let actual = claims
            .get(path)
            .map(|c| c.generation)
            .ok_or_else(|| ClaimError::NotFound(path.to_string()))?;
        if actual != expected {
            return Err(ClaimError::StaleGeneration {
                path: path.to_string(),
                expected,
                actual,
            });
        }
        claims.remove(path);
        Ok(())
    }

    fn list(&self) -> Result<Vec<FileClaim>, ClaimError> {
        let claims = self
            .claims
            .lock()
            .map_err(|e| ClaimError::Io(format!("store lock poisoned: {e}")))?;
        let mut out: Vec<FileClaim> = claims.values().cloned().collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

/// SQLite-backed store. Every mutation is a single serialised transaction;
/// INSERT on the primary key and guarded UPDATE provide the CAS semantics.
#[derive(Debug)]
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open_in_memory() -> Result<Self, ClaimError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, ClaimError> {
        let conn = Connection::open(path)
            .map_err(|e| ClaimError::Io(format!("open store {}: {e}", path.display())))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;
             CREATE TABLE IF NOT EXISTS claims (
                 path TEXT PRIMARY KEY,
                 owner TEXT NOT NULL,
                 generation INTEGER NOT NULL,
                 base_revision TEXT NOT NULL
             );",
        )
        .map_err(|e| ClaimError::Io(format!("init store: {e}")))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, ClaimError> {
        self.conn
            .lock()
            .map_err(|e| ClaimError::Io(format!("store lock poisoned: {e}")))
    }
}

impl ClaimStore for SqliteStore {
    fn insert(&self, claim: &FileClaim) -> Result<(), ClaimError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO claims (path, owner, generation, base_revision) VALUES (?1, ?2, ?3, ?4)",
            params![
                claim.path,
                claim.owner,
                claim.generation as i64,
                claim.base_revision
            ],
        )
        .map_err(|e| {
            if e.to_string().to_lowercase().contains("unique") {
                ClaimError::Conflict {
                    path: claim.path.clone(),
                    owner: String::from("<existing owner>"),
                }
            } else {
                ClaimError::Io(format!("insert claim: {e}"))
            }
        })?;
        Ok(())
    }

    fn get(&self, path: &str) -> Result<Option<FileClaim>, ClaimError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT path, owner, generation, base_revision FROM claims WHERE path = ?1")
            .map_err(|e| ClaimError::Io(format!("prepare get: {e}")))?;
        let mut rows = stmt
            .query(params![path])
            .map_err(|e| ClaimError::Io(format!("query get: {e}")))?;
        match rows
            .next()
            .map_err(|e| ClaimError::Io(format!("row get: {e}")))?
        {
            None => Ok(None),
            Some(row) => Ok(Some(FileClaim {
                path: row
                    .get(0)
                    .map_err(|e| ClaimError::Io(format!("row: {e}")))?,
                owner: row
                    .get(1)
                    .map_err(|e| ClaimError::Io(format!("row: {e}")))?,
                generation: row
                    .get::<_, i64>(2)
                    .map_err(|e| ClaimError::Io(format!("row: {e}")))?
                    as u64,
                base_revision: row
                    .get(3)
                    .map_err(|e| ClaimError::Io(format!("row: {e}")))?,
            })),
        }
    }

    fn cas(&self, path: &str, expected: u64, claim: FileClaim) -> Result<(), ClaimError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE claims SET owner = ?1, generation = ?2, base_revision = ?3
                 WHERE path = ?4 AND generation = ?5",
                params![
                    claim.owner,
                    claim.generation as i64,
                    claim.base_revision,
                    path,
                    expected as i64
                ],
            )
            .map_err(|e| ClaimError::Io(format!("cas: {e}")))?;
        if changed == 1 {
            Ok(())
        } else {
            let actual = self
                .get(path)?
                .map(|c| c.generation)
                .unwrap_or(expected + 1);
            Err(ClaimError::StaleGeneration {
                path: path.to_string(),
                expected,
                actual,
            })
        }
    }

    fn remove(&self, path: &str, expected: u64) -> Result<(), ClaimError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "DELETE FROM claims WHERE path = ?1 AND generation = ?2",
                params![path, expected as i64],
            )
            .map_err(|e| ClaimError::Io(format!("remove claim: {e}")))?;
        if changed == 1 {
            Ok(())
        } else {
            Err(ClaimError::StaleGeneration {
                path: path.to_string(),
                expected,
                actual: expected + 1,
            })
        }
    }

    fn list(&self) -> Result<Vec<FileClaim>, ClaimError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT path, owner, generation, base_revision FROM claims ORDER BY path")
            .map_err(|e| ClaimError::Io(format!("prepare list: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(FileClaim {
                    path: row.get(0)?,
                    owner: row.get(1)?,
                    generation: row.get::<_, i64>(2)? as u64,
                    base_revision: row.get(3)?,
                })
            })
            .map_err(|e| ClaimError::Io(format!("query list: {e}")))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| ClaimError::Io(format!("list row: {e}")))
    }
}
