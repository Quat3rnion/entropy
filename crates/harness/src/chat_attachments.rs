//! Chat file attachments. Files are stored under the controller state
//! directory and addressed by generated IDs; client-supplied names never
//! become filesystem paths.

use base64::Engine;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

pub(crate) const MAX_BYTES: usize = 10 * 1024 * 1024;

pub(crate) fn is_inline_image(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    #[default]
    Upload,
    Generated,
    Screenshot,
    Mcp,
}

impl AttachmentKind {
    fn key(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Generated => "generated",
            Self::Screenshot => "screenshot",
            Self::Mcp => "mcp",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAttachment {
    pub id: String,
    pub session_id: String,
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub sha256: String,
    pub path: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub kind: AttachmentKind,
}

impl ChatAttachment {
    pub(crate) fn image_input(&self) -> Result<crate::agent::ImageInput, std::io::Error> {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(&self.path)?
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid image size",
            ));
        }
        Ok(crate::agent::ImageInput {
            mime: self.mime.clone(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentError {
    Invalid(String),
    Io(String),
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "invalid attachment: {msg}"),
            Self::Io(msg) => write!(f, "attachment error: {msg}"),
        }
    }
}
impl std::error::Error for AttachmentError {}

#[derive(Debug)]
pub struct AttachmentStore {
    root: PathBuf,
    conn: Mutex<Connection>,
}

impl AttachmentStore {
    pub fn open(dir: &Path) -> Result<Self, AttachmentError> {
        std::fs::create_dir_all(dir.join("attachments"))
            .map_err(|e| AttachmentError::Io(e.to_string()))?;
        let mut conn = Connection::open(dir.join("attachments.db"))
            .map_err(|e| AttachmentError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS chat_attachments (
                 id TEXT PRIMARY KEY, session_id TEXT NOT NULL, name TEXT NOT NULL,
                 mime TEXT NOT NULL, size INTEGER NOT NULL, sha256 TEXT NOT NULL,
                 path TEXT NOT NULL, created_at TEXT NOT NULL,
                 kind TEXT NOT NULL DEFAULT 'upload'
             );",
        )
        .map_err(|e| AttachmentError::Io(e.to_string()))?;
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let has_kind: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('chat_attachments') WHERE name = 'kind')",
                [],
                |row| row.get(0),
            )?;
            if !has_kind {
                tx.execute("ALTER TABLE chat_attachments ADD COLUMN kind TEXT NOT NULL DEFAULT 'upload'", [])?;
            }
            tx.commit()
        })().map_err(|e| AttachmentError::Io(e.to_string()))?;
        Ok(Self {
            root: dir
                .join("attachments")
                .canonicalize()
                .map_err(|e| AttachmentError::Io(e.to_string()))?,
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, AttachmentError> {
        self.conn
            .lock()
            .map_err(|e| AttachmentError::Io(format!("lock: {e}")))
    }

    /// Store a base64-encoded upload. The generated ID is the only path
    /// component derived from the request.
    pub fn attach(
        &self,
        session_id: &str,
        name: &str,
        mime: &str,
        encoded: &str,
    ) -> Result<ChatAttachment, AttachmentError> {
        // Reject oversized input before allocating its decoded bytes.
        if encoded.len() > MAX_BYTES.div_ceil(3) * 4 {
            return Err(AttachmentError::Invalid(format!(
                "file exceeds {MAX_BYTES} bytes"
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| AttachmentError::Invalid(format!("invalid base64: {e}")))?;
        self.store_bytes(session_id, name, mime, &bytes, AttachmentKind::Upload)
    }

    pub fn store_bytes(
        &self,
        session_id: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
        kind: AttachmentKind,
    ) -> Result<ChatAttachment, AttachmentError> {
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(AttachmentError::Invalid("unsafe file name".to_string()));
        }
        let clean_name = Path::new(name)
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .filter(|value| !value.is_empty() && !value.starts_with('.'))
            .ok_or_else(|| AttachmentError::Invalid("unsafe file name".to_string()))?;
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(AttachmentError::Invalid(format!(
                "file size must be between 1 and {MAX_BYTES} bytes"
            )));
        }
        let id = format!("att-{}", Uuid::new_v4());
        let path = self.root.join(&id);
        std::fs::write(&path, bytes).map_err(|e| AttachmentError::Io(e.to_string()))?;
        let digest = sha2::Sha256::digest(bytes)
            .iter()
            .fold(String::new(), |mut out, byte| {
                out.push_str(&format!("{byte:02x}"));
                out
            });
        let record = ChatAttachment {
            id,
            session_id: session_id.to_string(),
            name: clean_name,
            mime: mime.to_string(),
            size: bytes.len(),
            sha256: digest,
            path: path.to_string_lossy().to_string(),
            created_at: Utc::now(),
            kind,
        };
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO chat_attachments (id, session_id, name, mime, size, sha256, path, created_at, kind)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                record.id,
                record.session_id,
                record.name,
                record.mime,
                record.size as i64,
                record.sha256,
                record.path,
                record.created_at.to_rfc3339(),
                record.kind.key()
            ],
        )
        .map_err(|e| AttachmentError::Io(e.to_string()))?;
        Ok(record)
    }

    fn parse(row: &rusqlite::Row<'_>) -> Result<ChatAttachment, rusqlite::Error> {
        let created: String = row.get(7)?;
        let size: i64 = row.get(4)?;
        let kind: String = row.get(8)?;
        Ok(ChatAttachment {
            id: row.get(0)?,
            session_id: row.get(1)?,
            name: row.get(2)?,
            mime: row.get(3)?,
            size: size as usize,
            sha256: row.get(5)?,
            path: row.get(6)?,
            created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
            kind: match kind.as_str() {
                "upload" => AttachmentKind::Upload,
                "generated" => AttachmentKind::Generated,
                "screenshot" => AttachmentKind::Screenshot,
                "mcp" => AttachmentKind::Mcp,
                _ => return Err(rusqlite::Error::InvalidQuery),
            },
        })
    }

    pub fn list(&self, session_id: Option<&str>) -> Result<Vec<ChatAttachment>, AttachmentError> {
        let conn = self.lock()?;
        let (sql, param): (&str, Option<&str>) = match session_id {
            Some(id) => (
                "SELECT id, session_id, name, mime, size, sha256, path, created_at, kind
                 FROM chat_attachments WHERE session_id = ?1 ORDER BY created_at",
                Some(id),
            ),
            None => (
                "SELECT id, session_id, name, mime, size, sha256, path, created_at, kind
                 FROM chat_attachments ORDER BY created_at",
                None,
            ),
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| AttachmentError::Io(e.to_string()))?;
        let rows = if let Some(id) = param {
            stmt.query_map(params![id], Self::parse)
        } else {
            stmt.query_map([], Self::parse)
        }
        .map_err(|e| AttachmentError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| AttachmentError::Io(e.to_string()))
    }

    pub fn get(&self, id: &str) -> Result<Option<ChatAttachment>, AttachmentError> {
        self.lock()?
            .query_row(
                "SELECT id, session_id, name, mime, size, sha256, path, created_at, kind
             FROM chat_attachments WHERE id = ?1",
                params![id],
                Self::parse,
            )
            .optional()
            .map_err(|e| AttachmentError::Io(e.to_string()))
    }

    pub fn remove(&self, id: &str) -> Result<(), AttachmentError> {
        let conn = self.lock()?;
        let path: Option<String> = conn
            .query_row(
                "SELECT path FROM chat_attachments WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| AttachmentError::Io(e.to_string()))?;
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
        conn.execute("DELETE FROM chat_attachments WHERE id = ?1", params![id])
            .map_err(|e| AttachmentError::Io(e.to_string()))?;
        Ok(())
    }
}

use rusqlite::OptionalExtension;
