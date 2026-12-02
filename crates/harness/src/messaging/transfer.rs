//! Content-addressed files. Bytes are staged before the message transaction.

use super::{db, Messaging};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const MAX_FILES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransferSettings {
    pub max_file_bytes: u64,
    pub max_message_bytes: u64,
    pub retention_days: u32,
}

impl Default for TransferSettings {
    fn default() -> Self {
        Self {
            max_file_bytes: 2_000_000_000,
            max_message_bytes: 10_000_000_000,
            retention_days: 30,
        }
    }
}

impl TransferSettings {
    pub(crate) fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferredFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub transfer_id: Uuid,
}

#[derive(Serialize)]
pub struct TransferStats {
    pub blobs: i64,
    pub bytes: i64,
    pub references: i64,
}

pub(super) const SCHEMA: &str = "
    PRAGMA foreign_keys = ON;
    CREATE TABLE IF NOT EXISTS transfer_blobs (
        sha256 TEXT PRIMARY KEY, size INTEGER NOT NULL, retention_days INTEGER NOT NULL,
        unreferenced_at INTEGER
    );
    CREATE TABLE IF NOT EXISTS transferred_files (
        id TEXT PRIMARY KEY, message INTEGER NOT NULL REFERENCES m4_messages(id) ON DELETE CASCADE,
        sha256 TEXT NOT NULL REFERENCES transfer_blobs(sha256), name TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS transferred_files_by_blob ON transferred_files(sha256);
    CREATE TRIGGER IF NOT EXISTS transfer_last_reference AFTER DELETE ON transferred_files
    WHEN NOT EXISTS (SELECT 1 FROM transferred_files WHERE sha256 = OLD.sha256)
    BEGIN
        UPDATE transfer_blobs SET unreferenced_at = unixepoch() WHERE sha256 = OLD.sha256;
    END;";

pub(crate) struct StagedFile {
    path: PathBuf,
    file: TransferredFile,
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(crate) struct Upload<'a> {
    dir: &'a Path,
    pub(super) limits: &'a TransferSettings,
    names: HashSet<String>,
    total: u64,
    pub(super) files: Vec<StagedFile>,
}

impl Upload<'_> {
    pub(crate) fn add(&mut self, name: &str, mut input: impl Read) -> Result<(), String> {
        if self.files.len() == MAX_FILES {
            return Err(format!("a message may carry at most {MAX_FILES} files"));
        }
        if name.is_empty()
            || name.len() > 255
            || matches!(name, "." | "..")
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            return Err("invalid transfer file name".into());
        }
        if !self.names.insert(name.into()) {
            return Err("file names must be unique within a message".into());
        }
        let remaining = self.limits.max_message_bytes.saturating_sub(self.total);
        let limit = self.limits.max_file_bytes.min(remaining);
        let transfer_id = Uuid::new_v4();
        let path = self.dir.join("staging").join(transfer_id.to_string());
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(&path).map_err(io_error)?;
        let mut staged = StagedFile {
            path,
            file: TransferredFile {
                name: name.into(),
                size: 0,
                sha256: String::new(),
                transfer_id,
            },
        };
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let len = input.read(&mut buffer).map_err(io_error)?;
            if len == 0 {
                break;
            }
            staged.file.size += len as u64;
            if staged.file.size > limit {
                return Err(if remaining < self.limits.max_file_bytes {
                    "message exceeds max_message_bytes"
                } else {
                    "file exceeds max_file_bytes"
                }
                .into());
            }
            hash.update(&buffer[..len]);
            output.write_all(&buffer[..len]).map_err(io_error)?;
        }
        let mut permissions = output.metadata().map_err(io_error)?.permissions();
        permissions.set_readonly(true);
        output.set_permissions(permissions).map_err(io_error)?;
        output.sync_all().map_err(io_error)?;
        staged.file.sha256 = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.total += staged.file.size;
        self.files.push(staged);
        Ok(())
    }
}

impl Messaging {
    pub(crate) fn upload<'a>(&'a self, limits: &'a TransferSettings) -> Result<Upload<'a>, String> {
        Ok(Upload {
            dir: self.transfer_root()?,
            limits,
            names: HashSet::new(),
            total: 0,
            files: Vec::new(),
        })
    }

    pub(super) fn persist_files(
        &self,
        tx: &Transaction<'_>,
        message: i64,
        files: &[StagedFile],
        limits: &TransferSettings,
    ) -> Result<(), String> {
        for StagedFile { path, file } in files {
            let dest = self.blob_path(&file.sha256)?;
            match fs::hard_link(path, dest) {
                Ok(()) => sync_directory(self.transfer_root()?)?,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(io_error(err)),
            }
            tx.execute(
                "INSERT INTO transfer_blobs VALUES (?1, ?2, ?3, NULL)
                 ON CONFLICT(sha256) DO UPDATE SET unreferenced_at = NULL,
                   retention_days = max(retention_days, excluded.retention_days)",
                params![
                    file.sha256,
                    i64::try_from(file.size).map_err(|err| err.to_string())?,
                    limits.retention_days
                ],
            )
            .map_err(db)?;
            tx.execute(
                "INSERT INTO transferred_files VALUES (?1, ?2, ?3, ?4)",
                params![
                    file.transfer_id.to_string(),
                    message,
                    file.sha256,
                    file.name
                ],
            )
            .map_err(db)?;
        }
        Ok(())
    }

    pub(crate) fn transfer_content(&self, id: &str) -> Result<Option<(String, File, u64)>, String> {
        let Ok(id) = Uuid::parse_str(id) else {
            return Ok(None);
        };
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT f.name, b.sha256, b.size FROM transferred_files f
                 JOIN transfer_blobs b ON b.sha256 = f.sha256 WHERE f.id = ?1",
                [id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(db)?;
        row.map(|(name, sha256, size)| {
            let file = File::open(self.blob_path(&sha256)?).map_err(io_error)?;
            Ok((
                name,
                file,
                u64::try_from(size).map_err(|err| err.to_string())?,
            ))
        })
        .transpose()
    }

    pub fn transfer_stats(&self) -> Result<TransferStats, String> {
        self.conn()
            .query_row(
                "SELECT count(*), coalesce(sum(size), 0), (SELECT count(*) FROM transferred_files)
                 FROM transfer_blobs",
                [],
                |row| {
                    Ok(TransferStats {
                        blobs: row.get(0)?,
                        bytes: row.get(1)?,
                        references: row.get(2)?,
                    })
                },
            )
            .map_err(db)
    }

    pub fn prune_transfers(&self, now: DateTime<Utc>) -> Result<usize, String> {
        let root = self.transfer_root()?;
        let conn = self.conn();
        let tx = Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(db)?;
        let expired = {
            let mut stmt = tx
                .prepare(
                    "SELECT sha256 FROM transfer_blobs b
                 WHERE unreferenced_at + retention_days * 86400 <= ?1
                   AND NOT EXISTS (SELECT 1 FROM transferred_files WHERE sha256 = b.sha256)",
                )
                .map_err(db)?;
            let rows = stmt
                .query_map([now.timestamp()], |row| row.get::<_, String>(0))
                .map_err(db)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(db)?
        };
        for hash in &expired {
            remove_if_present(&self.blob_path(hash)?)?;
            tx.execute("DELETE FROM transfer_blobs WHERE sha256 = ?1", [hash])
                .map_err(db)?;
        }
        // Recover files installed just before a crash or a rolled-back transaction.
        let cutoff =
            now - chrono::Duration::days(i64::from(TransferSettings::default().retention_days));
        for entry in fs::read_dir(root).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            let name = entry.file_name();
            let Some(hash) = name.to_str().filter(|hash| valid_hash(hash)) else {
                continue;
            };
            if entry
                .metadata()
                .and_then(|meta| meta.modified())
                .is_ok_and(|date| DateTime::<Utc>::from(date) <= cutoff)
                && !tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM transfer_blobs WHERE sha256 = ?1)",
                        [hash],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(db)?
            {
                remove_if_present(&entry.path())?;
            }
        }
        tx.commit().map_err(db)?;
        Ok(expired.len())
    }

    fn transfer_root(&self) -> Result<&Path, String> {
        self.transfers
            .as_deref()
            .ok_or("transfer store is unavailable".into())
    }

    pub(super) fn blob_path(&self, hash: &str) -> Result<PathBuf, String> {
        if !valid_hash(hash) {
            return Err("invalid transfer digest".into());
        }
        Ok(self.transfer_root()?.join(hash))
    }
}

pub(super) fn file_refs(files: &[StagedFile]) -> Vec<TransferredFile> {
    files.iter().map(|file| file.file.clone()).collect()
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(err)),
    }
}

fn sync_directory(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(io_error)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn io_error(err: io::Error) -> String {
    format!("transfer I/O: {err}")
}
