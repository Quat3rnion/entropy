//! The documentation store: one SQLite database at `<state>/docs/docs.db`.
//! It is not part of the board database, so rebuilds, vectors and a corrupt
//! docs store never block card state. This module owns the schema and every
//! query; the indexer and search build on it.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::MutexGuard;

/// Where a library's documentation comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Website,
    Git,
    Registry,
    Local,
}

impl SourceKind {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Website => "website",
            Self::Git => "git",
            Self::Registry => "registry",
            Self::Local => "local",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "website" => Self::Website,
            "git" => Self::Git,
            "registry" => Self::Registry,
            "local" => Self::Local,
            _ => return None,
        })
    }
}

/// How far a version's index is trustworthy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VersionState {
    Indexed,
    Fetching,
    Failed,
    Stale,
    Approximate,
}

impl VersionState {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Indexed => "indexed",
            Self::Fetching => "fetching",
            Self::Failed => "failed",
            Self::Stale => "stale",
            Self::Approximate => "approximate",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "indexed" => Self::Indexed,
            "fetching" => Self::Fetching,
            "failed" => Self::Failed,
            "stale" => Self::Stale,
            "approximate" => Self::Approximate,
            _ => return None,
        })
    }
}

/// How a version choice was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VersionOrigin {
    Lockfile,
    Manual,
    Registry,
}

impl VersionOrigin {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Lockfile => "lockfile",
            Self::Manual => "manual",
            Self::Registry => "registry",
        }
    }
}

/// How a page's last freshness check ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    Ok,
    NotModified,
    Failed,
    NeverChecked,
}

impl CheckState {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotModified => "not_modified",
            Self::Failed => "failed",
            Self::NeverChecked => "never_checked",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "ok" => Self::Ok,
            "not_modified" => Self::NotModified,
            "failed" => Self::Failed,
            "never_checked" => Self::NeverChecked,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Library {
    pub id: i64,
    pub name: String,
    pub kind: SourceKind,
    pub source_ref: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Version {
    pub id: i64,
    pub library_id: i64,
    pub version: String,
    pub state: VersionState,
    pub origin: VersionOrigin,
    pub fetched_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PageRecord {
    pub id: i64,
    pub version_id: i64,
    pub uri: String,
    pub title: String,
    pub content_type: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_hash: String,
    pub byte_size: u64,
    pub fetched_at: DateTime<Utc>,
    pub check_state: CheckState,
    pub body: String,
}

/// One library plus its versions, page counts and freshness, shaped for the
/// docs_list report.
#[derive(Clone, Debug, Serialize)]
pub struct LibraryReport {
    pub library: Library,
    pub versions: Vec<VersionReport>,
}

#[derive(Clone, Debug, Serialize)]
pub struct VersionReport {
    pub version: Version,
    pub pages: u64,
    pub last_fetched: Option<DateTime<Utc>>,
    pub stale: bool,
}

/// The result of indexing a local folder.
#[derive(Clone, Copy, Debug)]
pub struct IndexReport {
    pub pages: usize,
    pub bytes: usize,
    pub skipped: usize,
}

/// Per-source crawl limits. The defaults are the operator-confirmed values
/// from the design; the hard caps bound what any source can ask for.
#[derive(Clone, Copy, Debug)]
pub struct SourceLimits {
    pub max_depth: u32,
    pub max_pages: u64,
    pub max_bytes: u64,
    pub politeness_ms: u64,
}

impl Default for SourceLimits {
    fn default() -> Self {
        Self {
            max_depth: 2,
            max_pages: 500,
            max_bytes: 256 * 1024 * 1024,
            politeness_ms: 1000,
        }
    }
}

impl SourceLimits {
    /// Clamp to the design's hard caps: depth 5, pages 5000.
    pub(crate) fn clamped(mut self) -> Self {
        self.max_depth = self.max_depth.min(5).max(1);
        self.max_pages = self.max_pages.min(5000).max(1);
        self.max_bytes = self.max_bytes.max(1);
        self
    }
}

/// One ranked full-text hit, before shaping for the tool channel.
#[derive(Clone, Debug)]
pub struct RawHit {
    pub chunk_id: i64,
    pub library: String,
    pub version: String,
    pub page_uri: String,
    pub heading_path: Vec<String>,
    pub excerpt: String,
    pub byte_start: u64,
    pub byte_end: u64,
    pub score: f64,
}

/// The saved embedding provider settings. The API key is not stored here:
/// it is a named secret in the secret store, and `secret_name` points at
/// it. `dim` is the vector dimension the probe on save recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedSettings {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub secret_name: Option<String>,
    pub dim: u32,
    pub probed_at: DateTime<Utc>,
}

impl EmbedSettings {
    /// The stable identity of this embedding model. The same string
    /// identifies vector rows and usage rows, and a vector from one model
    /// never mixes with another.
    pub fn model_label(&self) -> String {
        format!("capability:embed:{}/{}", self.provider, self.model)
    }
}

fn error(err: impl std::fmt::Display) -> String {
    format!("docs store: {err}")
}

/// Decode a little-endian f32 blob stored in the vectors table.
fn decode_f32_blob(bytes: &[u8]) -> Result<Vec<f32>, rusqlite::Error> {
    if bytes.len() % 4 != 0 {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            1,
            rusqlite::types::Type::Blob,
            "vector blob is not a whole number of f32 values".into(),
        ));
    }
    Ok(bytes
        .chunks(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

fn now() -> DateTime<Utc> {
    Utc::now()
}

pub struct DocsStore {
    conn: Mutex<Connection>,
}

impl DocsStore {
    /// Open (or create) `<dir>/docs/docs.db`.
    pub fn open(dir: &Path) -> Result<Self, String> {
        let dir = dir.join("docs");
        std::fs::create_dir_all(&dir).map_err(error)?;
        Self::open_at(&dir.join("docs.db"))
    }

    #[doc(hidden)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Self::initialize(Connection::open_in_memory().map_err(error)?)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn open_at(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(error)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(error)?;
        let conn = Self::initialize(conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn initialize(conn: Connection) -> Result<Connection, String> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS libraries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL UNIQUE,
                 source_kind TEXT NOT NULL CHECK (source_kind IN ('website','git','registry','local')),
                 source_ref TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS library_pins (
                 project TEXT NOT NULL,
                 library_id INTEGER NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
                 version_constraint TEXT NOT NULL,
                 PRIMARY KEY (project, library_id)
             );
             CREATE TABLE IF NOT EXISTS versions (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 library_id INTEGER NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
                 version TEXT NOT NULL,
                 state TEXT NOT NULL CHECK (state IN ('indexed','fetching','failed','stale','approximate')),
                 origin TEXT NOT NULL CHECK (origin IN ('lockfile','manual','registry')),
                 fetched_at TEXT,
                 UNIQUE (library_id, version)
             );
             CREATE TABLE IF NOT EXISTS sources (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 library_id INTEGER NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
                 kind TEXT NOT NULL,
                 target TEXT NOT NULL,
                 include_globs TEXT NOT NULL DEFAULT '[]',
                 exclude_globs TEXT NOT NULL DEFAULT '[]',
                 max_depth INTEGER NOT NULL DEFAULT 2,
                 max_pages INTEGER NOT NULL DEFAULT 500,
                 max_bytes INTEGER NOT NULL DEFAULT 268435456,
                 politeness_ms INTEGER NOT NULL DEFAULT 1000,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS pages (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 version_id INTEGER NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
                 uri TEXT NOT NULL,
                 title TEXT NOT NULL DEFAULT '',
                 content_type TEXT NOT NULL,
                 etag TEXT,
                 last_modified TEXT,
                 content_hash TEXT NOT NULL,
                 byte_size INTEGER NOT NULL,
                 fetched_at TEXT NOT NULL,
                 check_state TEXT NOT NULL CHECK (check_state IN ('ok','not_modified','failed','never_checked')),
                 body TEXT NOT NULL,
                 UNIQUE (version_id, uri)
             );
             CREATE TABLE IF NOT EXISTS chunks (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 page_id INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
                 ordinal INTEGER NOT NULL,
                 heading_path TEXT NOT NULL,
                 text TEXT NOT NULL,
                 byte_start INTEGER NOT NULL,
                 byte_end INTEGER NOT NULL,
                 content_hash TEXT NOT NULL,
                 continuation INTEGER NOT NULL DEFAULT 0,
                 UNIQUE (page_id, ordinal)
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS chunk_fts USING fts5(
                 heading_path, text, chunk_id UNINDEXED, library_id UNINDEXED
             );
             CREATE TABLE IF NOT EXISTS vectors (
                 chunk_id INTEGER NOT NULL REFERENCES chunks(id) ON DELETE CASCADE,
                 model_id TEXT NOT NULL,
                 dim INTEGER NOT NULL,
                 vector BLOB NOT NULL,
                 PRIMARY KEY (chunk_id, model_id)
             );
             CREATE TABLE IF NOT EXISTS jobs (
                 id TEXT PRIMARY KEY,
                 kind TEXT NOT NULL CHECK (kind IN ('fetch','refresh','index','embed','remove')),
                 library_id INTEGER NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
                 version_id INTEGER REFERENCES versions(id) ON DELETE SET NULL,
                 state TEXT NOT NULL CHECK (state IN ('queued','running','done','failed','canceled')),
                 pages_done INTEGER NOT NULL DEFAULT 0,
                 pages_total INTEGER,
                 bytes_fetched INTEGER NOT NULL DEFAULT 0,
                 error TEXT,
                 created_at TEXT NOT NULL,
                 started_at TEXT,
                 heartbeat_at TEXT,
                 finished_at TEXT,
                 cancel_requested INTEGER NOT NULL DEFAULT 0,
                 requeues INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS etag_cache (
                 host TEXT NOT NULL,
                 path TEXT NOT NULL,
                 etag TEXT,
                 last_modified TEXT,
                 checked_at TEXT NOT NULL,
                 PRIMARY KEY (host, path)
             );
             CREATE TABLE IF NOT EXISTS embed_settings (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 provider TEXT NOT NULL,
                 base_url TEXT NOT NULL,
                 model TEXT NOT NULL,
                 secret_name TEXT,
                 dim INTEGER NOT NULL,
                 probed_at TEXT NOT NULL
             );",
        )
        .map_err(error)?;
        Ok(conn)
    }

    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(|err| error(err))
    }

    fn timestamp(value: DateTime<Utc>) -> String {
        value.to_rfc3339()
    }

    fn parse_timestamp(value: &str) -> Result<DateTime<Utc>, String> {
        value.parse().map_err(|err: chrono::ParseError| error(err))
    }

    // ---------- libraries ----------

    /// Register a library. The name is unique and stable for tools and UI.
    pub fn add_library(
        &self,
        name: &str,
        kind: SourceKind,
        source_ref: &str,
    ) -> Result<Library, String> {
        let name = name.trim();
        if name.is_empty() || name.len() > 200 {
            return Err("library name must be 1 to 200 characters".into());
        }
        let mut conn = self.lock()?;
        let library_id = {
            let tx = conn.transaction().map_err(error)?;
            let timestamp = Self::timestamp(now());
            tx.execute(
                "INSERT INTO libraries (name, source_kind, source_ref, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![name, kind.key(), source_ref, timestamp],
            )
            .map_err(|err| match &err {
                rusqlite::Error::SqliteFailure(_, Some(message))
                    if message.contains("UNIQUE constraint") =>
                {
                    format!("docs store: a library named {name} already exists")
                }
                other => error(other),
            })?;
            let library_id = tx.last_insert_rowid();
            // Every library starts with one source row carrying the default
            // limits. More sources can be added later.
            let limits = SourceLimits::default();
            tx.execute(
                "INSERT INTO sources (library_id, kind, target, max_depth, max_pages,
                    max_bytes, politeness_ms, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    library_id,
                    kind.key(),
                    source_ref,
                    limits.max_depth as i64,
                    limits.max_pages as i64,
                    limits.max_bytes as i64,
                    limits.politeness_ms as i64,
                    timestamp
                ],
            )
            .map_err(error)?;
            tx.commit().map_err(error)?;
            library_id
        };
        drop(conn);
        self.library(library_id)
            .ok_or_else(|| "docs store: library vanished after insert".to_string())
    }

    pub fn library(&self, id: i64) -> Option<Library> {
        let conn = self.lock().ok()?;
        conn.query_row(
            "SELECT id, name, source_kind, source_ref, created_at, updated_at
             FROM libraries WHERE id = ?1",
            params![id],
            |row| {
                Ok(Library {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: SourceKind::from_key(&row.get::<_, String>(2)?)
                        .unwrap_or(SourceKind::Local),
                    source_ref: row.get(3)?,
                    created_at: Self::parse_timestamp(&row.get::<_, String>(4)?)
                        .unwrap_or_else(|_| now()),
                    updated_at: Self::parse_timestamp(&row.get::<_, String>(5)?)
                        .unwrap_or_else(|_| now()),
                })
            },
        )
        .ok()
    }

    pub fn library_by_name(&self, name: &str) -> Option<Library> {
        let conn = self.lock().ok()?;
        conn.query_row(
            "SELECT id, name, source_kind, source_ref, created_at, updated_at
             FROM libraries WHERE name = ?1",
            params![name],
            library_row,
        )
        .ok()
    }

    pub fn list_libraries(&self) -> Result<Vec<Library>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, source_kind, source_ref, created_at, updated_at
             FROM libraries ORDER BY name",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map([], library_row)
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    // ---------- versions ----------

    /// Return the id of a version row, creating it when missing.
    pub fn ensure_version(
        &self,
        library_id: i64,
        version: &str,
        state: VersionState,
        origin: VersionOrigin,
    ) -> Result<i64, String> {
        let version = version.trim();
        if version.is_empty() || version.len() > 200 {
            return Err("version must be 1 to 200 characters".into());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO versions (library_id, version, state, origin)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (library_id, version) DO NOTHING",
            params![library_id, version, state.key(), origin.key()],
        )
        .map_err(error)?;
        conn.query_row(
            "SELECT id FROM versions WHERE library_id = ?1 AND version = ?2",
            params![library_id, version],
            |row| row.get::<_, i64>(0),
        )
        .map_err(error)
    }

    pub fn versions(&self, library_id: i64) -> Result<Vec<Version>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, library_id, version, state, origin, fetched_at
             FROM versions WHERE library_id = ?1 ORDER BY version",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map(params![library_id], |row| {
                Ok(Version {
                    id: row.get(0)?,
                    library_id: row.get(1)?,
                    version: row.get(2)?,
                    state: VersionState::from_key(&row.get::<_, String>(3)?)
                        .unwrap_or(VersionState::Failed),
                    origin: match row.get::<_, String>(4)?.as_str() {
                        "lockfile" => VersionOrigin::Lockfile,
                        "registry" => VersionOrigin::Registry,
                        _ => VersionOrigin::Manual,
                    },
                    fetched_at: row
                        .get::<_, Option<String>>(5)?
                        .as_deref()
                        .and_then(|value| Self::parse_timestamp(value).ok()),
                })
            })
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    pub fn page_count(&self, library_id: i64) -> Result<u64, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT COUNT(*) FROM pages
             JOIN versions ON versions.id = pages.version_id
             WHERE versions.library_id = ?1",
            params![library_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count.max(0) as u64)
        .map_err(error)
    }

    // ---------- pages, chunks and the full-text index ----------

    /// Store one page body and rebuild its chunks and full-text rows in a
    /// single transaction. Re-indexing a URI replaces its old chunks.
    pub fn store_page(
        &self,
        version_id: i64,
        uri: &str,
        content_type: &str,
        title: &str,
        body: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
        check_state: CheckState,
    ) -> Result<i64, String> {
        let chunks = crate::docs_cache::chunk::chunk_markdown(body);
        let content_hash = {
            use sha2::{Digest, Sha256};
            let mut hash = Sha256::new();
            hash.update(body.as_bytes());
            hash.finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(error)?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM pages WHERE version_id = ?1 AND uri = ?2",
                params![version_id, uri],
                |row| row.get(0),
            )
            .optional()
            .map_err(error)?;
        let page_id = match existing {
            Some(page_id) => {
                tx.execute(
                    "UPDATE pages SET title = ?2, content_type = ?3, etag = ?4,
                        last_modified = ?5, content_hash = ?6, byte_size = ?7,
                        fetched_at = ?8, check_state = ?9, body = ?10
                     WHERE id = ?1",
                    params![
                        page_id,
                        title,
                        content_type,
                        etag,
                        last_modified,
                        content_hash,
                        body.len() as i64,
                        Self::timestamp(now()),
                        check_state.key(),
                        body
                    ],
                )
                .map_err(error)?;
                page_id
            }
            None => {
                tx.execute(
                    "INSERT INTO pages (version_id, uri, title, content_type, etag,
                        last_modified, content_hash, byte_size, fetched_at, check_state, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        version_id,
                        uri,
                        title,
                        content_type,
                        etag,
                        last_modified,
                        content_hash,
                        body.len() as i64,
                        Self::timestamp(now()),
                        check_state.key(),
                        body
                    ],
                )
                .map_err(error)?;
                tx.last_insert_rowid()
            }
        };
        // Replace the chunks and their FTS rows together.
        let stale: Vec<i64> = {
            let mut stmt = tx
                .prepare("SELECT id FROM chunks WHERE page_id = ?1")
                .map_err(error)?;
            let ids = stmt
                .query_map(params![page_id], |row| row.get(0))
                .map_err(error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(error)?;
            ids
        };
        for chunk_id in &stale {
            tx.execute("DELETE FROM chunk_fts WHERE rowid = ?1", params![chunk_id])
                .map_err(error)?;
            // Replaced chunks lose their vectors: a vector from one model
            // never mixes with another, and an orphan vector matches
            // nothing.
            tx.execute("DELETE FROM vectors WHERE chunk_id = ?1", params![chunk_id])
                .map_err(error)?;
        }
        tx.execute("DELETE FROM chunks WHERE page_id = ?1", params![page_id])
            .map_err(error)?;
        let library_id: i64 = tx
            .query_row(
                "SELECT versions.library_id FROM versions WHERE versions.id = ?1",
                params![version_id],
                |row| row.get(0),
            )
            .map_err(error)?;
        for (ordinal, chunk) in chunks.iter().enumerate() {
            let chunk_hash = {
                use sha2::{Digest, Sha256};
                let mut hash = Sha256::new();
                hash.update(chunk.text.as_bytes());
                hash.finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            };
            tx.execute(
                "INSERT INTO chunks (page_id, ordinal, heading_path, text, byte_start,
                    byte_end, content_hash, continuation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    page_id,
                    ordinal as i64,
                    serde_json::Value::Array(
                        chunk
                            .heading_path
                            .iter()
                            .map(|heading| serde_json::Value::String(heading.clone()))
                            .collect()
                    )
                    .to_string(),
                    chunk.text,
                    chunk.byte_start as i64,
                    chunk.byte_end as i64,
                    chunk_hash,
                    chunk.continuation as i64
                ],
            )
            .map_err(error)?;
            let chunk_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO chunk_fts (rowid, heading_path, text, chunk_id, library_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    chunk_id,
                    chunk.heading_path.join(" > "),
                    chunk.text,
                    chunk_id.to_string(),
                    library_id.to_string()
                ],
            )
            .map_err(error)?;
        }
        tx.execute(
            "UPDATE libraries SET updated_at = ?2
             WHERE id = (SELECT library_id FROM versions WHERE id = ?1)",
            params![version_id, Self::timestamp(now())],
        )
        .map_err(error)?;
        tx.commit().map_err(error)?;
        Ok(page_id)
    }

    pub fn page(
        &self,
        library_name: &str,
        version: &str,
        uri: &str,
    ) -> Result<Option<PageRecord>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT p.id, p.version_id, p.uri, p.title, p.content_type, p.etag,
                p.last_modified, p.content_hash, p.byte_size, p.fetched_at, p.check_state, p.body
             FROM pages p
             JOIN versions v ON v.id = p.version_id
             JOIN libraries l ON l.id = v.library_id
             WHERE l.name = ?1 AND v.version = ?2 AND p.uri = ?3",
            params![library_name, version, uri],
            page_row,
        )
        .optional()
        .map_err(error)
    }

    pub fn set_page_check(
        &self,
        page_id: i64,
        check_state: CheckState,
        checked_at: DateTime<Utc>,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE pages SET check_state = ?2, fetched_at = ?3 WHERE id = ?1",
            params![page_id, check_state.key(), Self::timestamp(checked_at)],
        )
        .map_err(error)?;
        Ok(())
    }

    // ---------- full-text search ----------

    /// Run one FTS5 BM25 query. `match_expr` is a prepared FTS5 MATCH
    /// expression. Optional library and version names filter by exact match.
    /// Returns at most `limit` rows, best rank first.
    pub fn fts_query(
        &self,
        match_expr: &str,
        library: Option<&str>,
        version: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RawHit>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.id, l.name, v.version, p.uri, c.heading_path,
                    snippet(chunk_fts, 1, '', '', ' ... ', 24), bm25(chunk_fts),
                    c.byte_start, c.byte_end
             FROM chunk_fts
             JOIN chunks c ON c.id = chunk_fts.rowid
             JOIN pages p ON p.id = c.page_id
             JOIN versions v ON v.id = p.version_id
             JOIN libraries l ON l.id = v.library_id
             WHERE chunk_fts MATCH ?1
               AND (?2 IS NULL OR l.name = ?2)
               AND (?3 IS NULL OR v.version = ?3)
             ORDER BY rank
             LIMIT ?4",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map(params![match_expr, library, version, limit as i64], |row| {
                let heading: String = row.get(4)?;
                Ok(RawHit {
                    chunk_id: row.get(0)?,
                    library: row.get(1)?,
                    version: row.get(2)?,
                    page_uri: row.get(3)?,
                    heading_path: serde_json::from_str(&heading).unwrap_or_default(),
                    excerpt: row.get(5)?,
                    score: row.get(6)?,
                    byte_start: row.get::<_, i64>(7)?.max(0) as u64,
                    byte_end: row.get::<_, i64>(8)?.max(0) as u64,
                })
            })
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    /// The chunk content hashes for one model, used to plan re-embedding.
    pub fn embedded_chunks(&self, model_id: &str) -> Result<Vec<i64>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT chunk_id FROM vectors WHERE model_id = ?1")
            .map_err(error)?;
        let rows = stmt
            .query_map(params![model_id], |row| row.get(0))
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    // ---------- sources, limits and freshness ----------

    /// Limits for the library's first source row, or the design defaults
    /// when no source row exists yet.
    pub fn source_limits(&self, library_id: i64) -> Result<Option<SourceLimits>, String> {
        let conn = self.lock()?;
        let limits = conn
            .query_row(
                "SELECT max_depth, max_pages, max_bytes, politeness_ms FROM sources
             WHERE library_id = ?1 ORDER BY id LIMIT 1",
                params![library_id],
                |row| {
                    Ok(SourceLimits {
                        max_depth: row.get::<_, i64>(0)?.max(0) as u32,
                        max_pages: row.get::<_, i64>(1)?.max(0) as u64,
                        max_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                        politeness_ms: row.get::<_, i64>(3)?.max(0) as u64,
                    })
                },
            )
            .optional()
            .map_err(error)?;
        Ok(limits.map(|limits| limits.clamped()))
    }

    /// Override the politeness of the library's first source row, in
    /// milliseconds between requests to one host.
    pub fn set_source_politeness(&self, library_id: i64, politeness_ms: u64) -> Result<(), String> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE sources SET politeness_ms = ?2
                 WHERE id = (SELECT id FROM sources WHERE library_id = ?1 ORDER BY id LIMIT 1)",
                params![library_id, politeness_ms as i64],
            )
            .map_err(error)?;
        if changed == 0 {
            return Err(error(format!("library {library_id} has no source row")));
        }
        Ok(())
    }

    pub fn set_version_state(
        &self,
        version_id: i64,
        state: VersionState,
        fetched_at: DateTime<Utc>,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE versions SET state = ?2, fetched_at = ?3 WHERE id = ?1",
            params![version_id, state.key(), Self::timestamp(fetched_at)],
        )
        .map_err(error)?;
        Ok(())
    }

    /// Remember the freshness headers of one fetched URL.
    pub fn remember_freshness(
        &self,
        url: &url::Url,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<(), String> {
        let host = url.host_str().unwrap_or_default().to_string();
        let path = url.path().to_string();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO etag_cache (host, path, etag, last_modified, checked_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (host, path) DO UPDATE SET
                etag = COALESCE(excluded.etag, etag_cache.etag),
                last_modified = COALESCE(excluded.last_modified, etag_cache.last_modified),
                checked_at = excluded.checked_at",
            params![host, path, etag, last_modified, Self::timestamp(Utc::now())],
        )
        .map_err(error)?;
        Ok(())
    }

    /// Freshness headers cached for one URL, for conditional requests.
    pub fn cached_freshness(&self, url: &url::Url) -> Result<Option<(String, String)>, String> {
        let host = url.host_str().unwrap_or_default();
        let path = url.path();
        let conn = self.lock()?;
        let cached = conn
            .query_row(
                "SELECT COALESCE(etag, ''), COALESCE(last_modified, '') FROM etag_cache
             WHERE host = ?1 AND path = ?2",
                params![host, path],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(error)?;
        Ok(cached)
    }

    /// Find a stored page by its version and URI.
    pub fn page_by_uri(&self, version_id: i64, uri: &str) -> Result<Option<PageRecord>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, version_id, uri, title, content_type, etag, last_modified,
                content_hash, byte_size, fetched_at, check_state, body
             FROM pages WHERE version_id = ?1 AND uri = ?2",
            params![version_id, uri],
            page_row,
        )
        .optional()
        .map_err(error)
    }

    /// Age one page's fetch time, for tests and for honest staleness checks.
    pub fn set_page_fetch_time(&self, page_id: i64, at: DateTime<Utc>) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE pages SET fetched_at = ?2 WHERE id = ?1",
            params![page_id, Self::timestamp(at)],
        )
        .map_err(error)?;
        Ok(())
    }

    // ---------- embeddings and vectors (DC3) ----------

    /// The saved embedding provider settings, if any.
    pub fn embed_settings(&self) -> Result<Option<EmbedSettings>, String> {
        let conn = self.lock()?;
        let settings: Option<EmbedSettings> = conn
            .query_row(
                "SELECT provider, base_url, model, secret_name, dim, probed_at
                 FROM embed_settings WHERE id = 1",
                [],
                |row| {
                    let probed: String = row.get(5)?;
                    Ok(EmbedSettings {
                        provider: row.get(0)?,
                        base_url: row.get(1)?,
                        model: row.get(2)?,
                        secret_name: row.get(3)?,
                        dim: row.get::<_, i64>(4)?.max(0) as u32,
                        probed_at: Self::parse_timestamp(&probed).unwrap_or_else(|_| now()),
                    })
                },
            )
            .optional()
            .map_err(error)?;
        Ok(settings)
    }

    pub fn save_embed_settings(&self, settings: &EmbedSettings) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO embed_settings (id, provider, base_url, model, secret_name, dim, probed_at)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                 provider = excluded.provider,
                 base_url = excluded.base_url,
                 model = excluded.model,
                 secret_name = excluded.secret_name,
                 dim = excluded.dim,
                 probed_at = excluded.probed_at",
            params![
                settings.provider,
                settings.base_url,
                settings.model,
                settings.secret_name,
                settings.dim as i64,
                Self::timestamp(settings.probed_at)
            ],
        )
        .map_err(error)?;
        Ok(())
    }

    /// Store one chunk vector. A model's vectors all share one dimension,
    /// so (chunk_id, model_id) identifies the row; re-storing replaces it,
    /// and a replay cannot double-insert.
    pub fn store_vector(
        &self,
        chunk_id: i64,
        model_id: &str,
        dim: u32,
        vector: &[f32],
    ) -> Result<(), String> {
        let mut bytes = Vec::with_capacity(vector.len() * 4);
        for value in vector {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO vectors (chunk_id, model_id, dim, vector)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (chunk_id, model_id) DO UPDATE SET
                 dim = excluded.dim,
                 vector = excluded.vector",
            params![chunk_id, model_id, dim as i64, bytes],
        )
        .map_err(error)?;
        Ok(())
    }

    /// Vectors for one model inside the optional library and version
    /// filters, joined to existing chunks so orphans never match.
    pub fn vectors_for_model(
        &self,
        model_id: &str,
        library: Option<&str>,
        version: Option<&str>,
    ) -> Result<Vec<(i64, Vec<f32>)>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT v.chunk_id, v.vector
                 FROM vectors v
                 JOIN chunks c ON c.id = v.chunk_id
                 JOIN pages p ON p.id = c.page_id
                 JOIN versions ver ON ver.id = p.version_id
                 JOIN libraries l ON l.id = ver.library_id
                 WHERE v.model_id = ?1
                   AND (?2 IS NULL OR l.name = ?2)
                   AND (?3 IS NULL OR ver.version = ?3)",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map(params![model_id, library, version], |row| {
                let bytes: Vec<u8> = row.get(1)?;
                let vector = decode_f32_blob(&bytes)?;
                Ok((row.get(0)?, vector))
            })
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    /// Honest vector coverage for one model: how many chunks inside the
    /// filters have a vector, out of all chunks inside the filters.
    pub fn vector_coverage(
        &self,
        model_id: &str,
        library: Option<&str>,
        version: Option<&str>,
    ) -> Result<(u64, u64), String> {
        let conn = self.lock()?;
        let total: i64 = conn
            .query_row(
                "SELECT COUNT(*)
                 FROM chunks c
                 JOIN pages p ON p.id = c.page_id
                 JOIN versions ver ON ver.id = p.version_id
                 JOIN libraries l ON l.id = ver.library_id
                 WHERE (?1 IS NULL OR l.name = ?1)
                   AND (?2 IS NULL OR ver.version = ?2)",
                params![library, version],
                |row| row.get(0),
            )
            .map_err(error)?;
        let covered: i64 = conn
            .query_row(
                "SELECT COUNT(DISTINCT v.chunk_id)
                 FROM vectors v
                 JOIN chunks c ON c.id = v.chunk_id
                 JOIN pages p ON p.id = c.page_id
                 JOIN versions ver ON ver.id = p.version_id
                 JOIN libraries l ON l.id = ver.library_id
                 WHERE v.model_id = ?3
                   AND (?1 IS NULL OR l.name = ?1)
                   AND (?2 IS NULL OR ver.version = ?2)",
                params![library, version, model_id],
                |row| row.get(0),
            )
            .map_err(error)?;
        Ok((covered.max(0) as u64, total.max(0) as u64))
    }

    /// Chunks that have no vector for `model_id`, in page and ordinal
    /// order, at most `limit`. The embeddings phase embeds exactly these.
    pub fn chunks_needing_vectors(
        &self,
        model_id: &str,
        library_id: i64,
        version_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<(i64, String, String)>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.id, c.content_hash, c.text
                 FROM chunks c
                 JOIN pages p ON p.id = c.page_id
                 LEFT JOIN vectors v ON v.chunk_id = c.id AND v.model_id = ?1
                 WHERE v.chunk_id IS NULL
                   AND p.version_id IN (
                       SELECT id FROM versions
                       WHERE library_id = ?2
                         AND (?3 IS NULL OR id = ?3)
                   )
                 ORDER BY c.page_id, c.ordinal
                 LIMIT ?4",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map(params![model_id, library_id, version_id, limit], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    /// Delete every vector of one model. Returns how many rows went.
    pub fn delete_vectors_for_model(&self, model_id: &str) -> Result<u64, String> {
        let conn = self.lock()?;
        let removed = conn
            .execute("DELETE FROM vectors WHERE model_id = ?1", params![model_id])
            .map_err(error)?;
        Ok(removed as u64)
    }

    /// Libraries that hold at least one chunk, for queueing re-embed jobs.
    pub fn libraries_with_chunks(&self) -> Result<Vec<i64>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT ver.library_id
                 FROM chunks c
                 JOIN pages p ON p.id = c.page_id
                 JOIN versions ver ON ver.id = p.version_id
                 ORDER BY ver.library_id",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    /// Mark every version of one library stale without touching fetch
    /// times. Returns how many versions changed.
    pub fn mark_library_versions_stale(&self, library_id: i64) -> Result<u64, String> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE versions SET state = 'stale'
                 WHERE library_id = ?1 AND state <> 'stale'",
                params![library_id],
            )
            .map_err(error)?;
        Ok(changed as u64)
    }

    /// Restore stale versions of one library to indexed after a completed
    /// re-embed. Returns how many versions changed.
    pub fn restore_library_versions_indexed(&self, library_id: i64) -> Result<u64, String> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE versions SET state = 'indexed'
                 WHERE library_id = ?1 AND state = 'stale'",
                params![library_id],
            )
            .map_err(error)?;
        Ok(changed as u64)
    }

    /// Restore one stale version to indexed after its embeddings completed.
    /// Returns whether a version changed.
    pub fn restore_version_indexed(&self, version_id: i64) -> Result<bool, String> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE versions SET state = 'indexed' WHERE id = ?1 AND state = 'stale'",
                params![version_id],
            )
            .map_err(error)?;
        Ok(changed > 0)
    }

    /// Display data for one chunk, for vector hits full text missed.
    pub fn hit_for_chunk(&self, chunk_id: i64) -> Result<Option<RawHit>, String> {
        let conn = self.lock()?;
        let hit: Option<RawHit> = conn
            .query_row(
                "SELECT c.id, l.name, ver.version, p.uri, c.heading_path,
                        c.text, c.byte_start, c.byte_end
                 FROM chunks c
                 JOIN pages p ON p.id = c.page_id
                 JOIN versions ver ON ver.id = p.version_id
                 JOIN libraries l ON l.id = ver.library_id
                 WHERE c.id = ?1",
                params![chunk_id],
                |row| {
                    let heading: String = row.get(4)?;
                    Ok(RawHit {
                        chunk_id: row.get(0)?,
                        library: row.get(1)?,
                        version: row.get(2)?,
                        page_uri: row.get(3)?,
                        heading_path: serde_json::from_str(&heading).unwrap_or_default(),
                        excerpt: row.get(5)?,
                        score: 0.0,
                        byte_start: row.get::<_, i64>(6)?.max(0) as u64,
                        byte_end: row.get::<_, i64>(7)?.max(0) as u64,
                    })
                },
            )
            .optional()
            .map_err(error)?;
        Ok(hit)
    }

    /// Display data for many chunks in one query, keyed by chunk id. Chunks
    /// that do not exist are simply absent from the map.
    pub fn hits_for_chunks(&self, chunk_ids: &[i64]) -> Result<HashMap<i64, RawHit>, String> {
        let mut out = HashMap::new();
        if chunk_ids.is_empty() {
            return Ok(out);
        }
        let placeholders = vec!["?"; chunk_ids.len()].join(", ");
        let sql = format!(
            "SELECT c.id, l.name, ver.version, p.uri, c.heading_path,
                    c.text, c.byte_start, c.byte_end
             FROM chunks c
             JOIN pages p ON p.id = c.page_id
             JOIN versions ver ON ver.id = p.version_id
             JOIN libraries l ON l.id = ver.library_id
             WHERE c.id IN ({placeholders})"
        );
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&sql).map_err(error)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(chunk_ids.iter()), |row| {
                let heading: String = row.get(4)?;
                Ok(RawHit {
                    chunk_id: row.get(0)?,
                    library: row.get(1)?,
                    version: row.get(2)?,
                    page_uri: row.get(3)?,
                    heading_path: serde_json::from_str(&heading).unwrap_or_default(),
                    excerpt: row.get(5)?,
                    score: 0.0,
                    byte_start: row.get::<_, i64>(6)?.max(0) as u64,
                    byte_end: row.get::<_, i64>(7)?.max(0) as u64,
                })
            })
            .map_err(error)?;
        for hit in rows {
            let hit = hit.map_err(error)?;
            out.insert(hit.chunk_id, hit);
        }
        Ok(out)
    }

    // ---------- settings and misc ----------

    pub fn library_report(
        &self,
        library: &Library,
        stale_after_days: i64,
    ) -> Result<LibraryReport, String> {
        let cutoff = now() - chrono::Duration::days(stale_after_days);
        let mut versions = Vec::new();
        for version in self.versions(library.id)? {
            let conn = self.lock()?;
            let (pages, last_fetched): (i64, Option<String>) = conn
                .query_row(
                    "SELECT COUNT(*), MAX(fetched_at) FROM pages
                     WHERE version_id = ?1",
                    params![version.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(error)?;
            drop(conn);
            let last_fetched = last_fetched
                .as_deref()
                .and_then(|value| Self::parse_timestamp(value).ok());
            let stale = last_fetched.is_some_and(|at| at < cutoff);
            versions.push(VersionReport {
                version,
                pages: pages.max(0) as u64,
                last_fetched,
                stale,
            });
        }
        Ok(LibraryReport {
            library: library.clone(),
            versions,
        })
    }
}

fn library_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Library> {
    Ok(Library {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: SourceKind::from_key(&row.get::<_, String>(2)?).unwrap_or(SourceKind::Local),
        source_ref: row.get(3)?,
        created_at: DocsStore::parse_timestamp(&row.get::<_, String>(4)?).unwrap_or_else(|_| now()),
        updated_at: DocsStore::parse_timestamp(&row.get::<_, String>(5)?).unwrap_or_else(|_| now()),
    })
}

fn page_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PageRecord> {
    Ok(PageRecord {
        id: row.get(0)?,
        version_id: row.get(1)?,
        uri: row.get(2)?,
        title: row.get(3)?,
        content_type: row.get(4)?,
        etag: row.get(5)?,
        last_modified: row.get(6)?,
        content_hash: row.get(7)?,
        byte_size: row.get::<_, i64>(8)?.max(0) as u64,
        fetched_at: DocsStore::parse_timestamp(&row.get::<_, String>(9)?).unwrap_or_else(|_| now()),
        check_state: CheckState::from_key(&row.get::<_, String>(10)?)
            .unwrap_or(CheckState::NeverChecked),
        body: row.get(11)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bundled SQLite must provide FTS5 with BM25 ranking. This proves
    /// the search foundation stays available.
    #[test]
    fn fts5_and_bm25_work_in_the_bundled_build() {
        let store = DocsStore::open_in_memory().unwrap();
        let library = store
            .add_library("fts-proof", SourceKind::Local, "/nowhere")
            .unwrap();
        let version = store
            .ensure_version(
                library.id,
                "1.0.0",
                VersionState::Indexed,
                VersionOrigin::Manual,
            )
            .unwrap();
        store
            .store_page(
                version,
                "a.md",
                "text/markdown",
                "A",
                "# A\n\nThe quick brown fox indexes well.\n",
                None,
                None,
                CheckState::Ok,
            )
            .unwrap();
        store
            .store_page(
                version,
                "b.md",
                "text/markdown",
                "B",
                "# B\n\nSomething else entirely about databases.\n",
                None,
                None,
                CheckState::Ok,
            )
            .unwrap();
        let hits = store.fts_query("\"fox\"*", None, None, 10).unwrap();
        assert_eq!(
            hits.len(),
            1,
            "BM25 must return the matching page: {hits:?}"
        );
        assert_eq!(hits[0].page_uri, "a.md");
        assert!(
            hits[0].score < 0.0,
            "BM25 rank is negative: {}",
            hits[0].score
        );
    }
}
