use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardRef {
    pub slug: String,
    pub name: String,
    pub db_path: PathBuf,
    pub tenant: Option<String>,
}

#[derive(Debug)]
pub struct BoardRegistry {
    root: PathBuf,
    conn: Mutex<Connection>,
}

impl BoardRegistry {
    pub fn open(root: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(root).map_err(|err| err.to_string())?;
        let conn = Connection::open(root.join("boards.db")).map_err(|err| err.to_string())?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS boards (
                 slug TEXT PRIMARY KEY NOT NULL,
                 name TEXT NOT NULL,
                 tenant TEXT
             );
             CREATE TABLE IF NOT EXISTS current_board (
                 singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                 slug TEXT NOT NULL REFERENCES boards (slug)
             );",
        )
        .map_err(|err| err.to_string())?;
        Ok(Self {
            root: root.to_path_buf(),
            conn: Mutex::new(conn),
        })
    }

    pub fn create(&self, slug: &str, name: &str) -> Result<BoardRef, String> {
        let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let mut bytes = slug.bytes();
        if slug.len() > 64
            || !bytes.next().is_some_and(alphanumeric)
            || !bytes.all(|byte| alphanumeric(byte) || matches!(byte, b'-' | b'_'))
        {
            return Err(format!("invalid board slug: {slug:?}"));
        }
        let inserted = self
            .lock()?
            .execute(
                "INSERT INTO boards (slug, name) VALUES (?1, ?2) ON CONFLICT (slug) DO NOTHING",
                params![slug, name],
            )
            .map_err(|err| err.to_string())?;
        if inserted == 0 {
            return Err(format!("board already exists: {slug}"));
        }
        Ok(self.board_ref(slug.to_owned(), name.to_owned(), None))
    }

    pub fn list(&self) -> Result<Vec<BoardRef>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT slug, name, tenant FROM boards ORDER BY slug")
            .map_err(|err| err.to_string())?;
        let rows = stmt
            .query_map([], |row| self.read_board(row))
            .map_err(|err| err.to_string())?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(|err| err.to_string())
    }

    pub fn get(&self, slug: &str) -> Result<Option<BoardRef>, String> {
        self.lock()?
            .query_row(
                "SELECT slug, name, tenant FROM boards WHERE slug = ?1",
                [slug],
                |row| self.read_board(row),
            )
            .optional()
            .map_err(|err| err.to_string())
    }

    pub fn set_current(&self, slug: &str) -> Result<(), String> {
        let changed = self
            .lock()?
            .execute(
                "INSERT INTO current_board (singleton, slug)
                 SELECT 1, slug FROM boards WHERE slug = ?1
                 ON CONFLICT (singleton) DO UPDATE SET slug = excluded.slug",
                [slug],
            )
            .map_err(|err| err.to_string())?;
        if changed == 0 {
            return Err(format!("unknown board: {slug}"));
        }
        Ok(())
    }

    pub fn current(&self) -> Result<Option<BoardRef>, String> {
        self.lock()?
            .query_row(
                "SELECT boards.slug, boards.name, boards.tenant
                 FROM current_board JOIN boards USING (slug)
                 WHERE current_board.singleton = 1",
                [],
                |row| self.read_board(row),
            )
            .optional()
            .map_err(|err| err.to_string())
    }

    pub fn set_tenant(&self, slug: &str, tenant: Option<&str>) -> Result<BoardRef, String> {
        self.lock()?
            .query_row(
                "UPDATE boards SET tenant = ?2 WHERE slug = ?1 RETURNING slug, name, tenant",
                params![slug, tenant],
                |row| self.read_board(row),
            )
            .optional()
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("unknown board: {slug}"))
    }

    /// A soft filter for a board reference, not an authorization check.
    pub fn visible(&self, board: &BoardRef, tenant: Option<&str>) -> bool {
        board.tenant.is_none() || tenant.is_none() || board.tenant.as_deref() == tenant
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "board registry lock poisoned".to_owned())
    }

    fn read_board(&self, row: &Row<'_>) -> rusqlite::Result<BoardRef> {
        Ok(self.board_ref(row.get(0)?, row.get(1)?, row.get(2)?))
    }

    fn board_ref(&self, slug: String, name: String, tenant: Option<String>) -> BoardRef {
        let db_path = self.root.join("boards").join(&slug).join("board.db");
        BoardRef {
            slug,
            name,
            db_path,
            tenant,
        }
    }
}
