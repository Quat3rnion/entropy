//! Shared SQLite connection helper.
//!
//! Opens file-backed and in-memory databases with the standard busy timeout,
//! WAL journaling (and optional `synchronous = FULL`), and provides a
//! poison-aware mutex guard helper so individual stores do not repeat the same
//! setup and locking boilerplate.

use rusqlite::Connection;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct SqliteDb {
    conn: Mutex<Connection>,
}

impl SqliteDb {
    /// Open a file-backed SQLite database with `busy_timeout = 5s`,
    /// `PRAGMA journal_mode = WAL`, and initialize it with `schema`.
    pub(crate) fn open(path: &Path, schema: &str) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(DEFAULT_BUSY_TIMEOUT)?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        if !schema.is_empty() {
            conn.execute_batch(schema)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Open a file-backed SQLite database with `busy_timeout = 5s`,
    /// `PRAGMA journal_mode = WAL`, `PRAGMA synchronous = FULL`, and `schema`.
    pub(crate) fn open_strict(path: &Path, schema: &str) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(DEFAULT_BUSY_TIMEOUT)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;")?;
        if !schema.is_empty() {
            conn.execute_batch(schema)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Open an in-memory SQLite database with `busy_timeout = 5s` and `schema`.
    pub(crate) fn open_in_memory(schema: &str) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open_in_memory()?;
        conn.busy_timeout(DEFAULT_BUSY_TIMEOUT)?;
        if !schema.is_empty() {
            conn.execute_batch(schema)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Lock the underlying connection, mapping a poisoned mutex to a string.
    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.lock_err(|msg| msg)
    }

    /// Lock the underlying connection, mapping a poisoned mutex via `map`.
    pub(crate) fn lock_err<E>(
        &self,
        map: impl FnOnce(String) -> E,
    ) -> Result<MutexGuard<'_, Connection>, E> {
        self.conn
            .lock()
            .map_err(|e| map(format!("sqlite lock poisoned: {e}")))
    }

    /// Lock the underlying connection, recovering from a poisoned mutex.
    pub(crate) fn lock_recover(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteDb;

    #[test]
    fn open_in_memory_applies_schema_and_locks() {
        let db = SqliteDb::open_in_memory("CREATE TABLE items (id INTEGER PRIMARY KEY);").unwrap();
        let conn = db.lock().unwrap();
        conn.execute("INSERT INTO items (id) VALUES (1)", [])
            .unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn open_and_open_strict_use_wal() {
        let dir = std::env::temp_dir().join(format!("entropy-sqlite-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let wal_path = dir.join("wal.db");
        let db = SqliteDb::open(&wal_path, "CREATE TABLE t (x INTEGER);").unwrap();
        let mode: String = db
            .lock()
            .unwrap()
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");

        let strict_path = dir.join("strict.db");
        let strict = SqliteDb::open_strict(&strict_path, "CREATE TABLE t (x INTEGER);").unwrap();
        let conn = strict.lock().unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        let sync: i64 = conn
            .query_row("PRAGMA synchronous;", [], |r| r.get(0))
            .unwrap();
        drop(conn);
        assert_eq!(mode.to_lowercase(), "wal");
        assert_eq!(sync, 2); // FULL

        let _ = std::fs::remove_dir_all(&dir);
    }
}
