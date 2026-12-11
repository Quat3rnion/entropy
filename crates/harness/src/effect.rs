use chrono::{DateTime, Utc};
use rusqlite::{params, types::Type, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/effect.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectStatus {
    Pending,
    Completed,
    Reconciled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectRecord {
    pub key: String,
    pub intent_id: String,
    pub status: EffectStatus,
    pub result_ref: Option<String>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// The outcome of [`EffectLedger::begin`]: whether this call inserted the
/// reservation or found an existing record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectBegin {
    /// The key was free and a new Pending record was inserted.
    Inserted(EffectRecord),
    /// The key already had a record; the record is returned unchanged.
    Existing(EffectRecord),
}

impl EffectBegin {
    /// The record, whether this call inserted it or found it.
    pub fn into_record(self) -> EffectRecord {
        match self {
            EffectBegin::Inserted(record) | EffectBegin::Existing(record) => record,
        }
    }
}

crate::store_facade::store_facade! {
/// Stores effect reservations and outcomes. A pending record does not
/// authorize replay: check the downstream source of truth before retrying.
EffectLedger(EffectStorage, SqliteEffectLedger) -> String;
    [in_memory open_in_memory;]
    /// Reserve the key, or report the existing record without changing it.
    pub fn begin(&self, key: &str, intent_id: &str) -> Result<EffectBegin, String>;
    fn finish(&self, key: &str, result_ref: &str, status: &str) -> Result<EffectRecord, String>;
    pub fn get(&self, key: &str) -> Result<Option<EffectRecord>, String>;
}

impl EffectLedger {
    /// Record the downstream reference. Keep the first terminal outcome.
    pub fn complete(&self, key: &str, result_ref: &str) -> Result<EffectRecord, String> {
        self.finish(key, result_ref, "completed")
    }

    /// Record an effect already observed downstream without executing it.
    pub fn reconcile(&self, key: &str, observed_ref: &str) -> Result<EffectRecord, String> {
        self.finish(key, observed_ref, "reconciled")
    }
}

#[derive(Debug)]
struct SqliteEffectLedger {
    conn: Mutex<Connection>,
}

impl SqliteEffectLedger {
    fn open(path: &Path) -> Result<Self, String> {
        Self::initialize(Connection::open(path).map_err(ledger_error)?)
    }

    fn open_in_memory() -> Result<Self, String> {
        Self::initialize(Connection::open_in_memory().map_err(ledger_error)?)
    }

    fn initialize(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS effect_records (
                 key TEXT NOT NULL PRIMARY KEY,
                 intent_id TEXT NOT NULL,
                 status TEXT NOT NULL,
                 result_ref TEXT,
                 created_at TEXT NOT NULL,
                 completed_at TEXT,
                 CHECK (
                     (status = 'pending' AND result_ref IS NULL AND completed_at IS NULL)
                     OR (status IN ('completed', 'reconciled')
                         AND result_ref IS NOT NULL AND completed_at IS NOT NULL)
                 )
             );",
        )
        .map_err(ledger_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(ledger_error)
    }

    fn begin(&self, key: &str, intent_id: &str) -> Result<EffectBegin, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(ledger_error)?;
        // A conflicting insert changes no rows, so the row count tells the
        // two cases apart inside the same transaction.
        let inserted = tx
            .execute(
                "INSERT INTO effect_records (key, intent_id, status, created_at)
                 VALUES (?1, ?2, 'pending', ?3) ON CONFLICT(key) DO NOTHING",
                params![key, intent_id, Utc::now().to_rfc3339()],
            )
            .map_err(ledger_error)?;
        let record = find_effect(&tx, key)?.ok_or_else(|| unknown_key(key))?;
        tx.commit().map_err(ledger_error)?;
        Ok(if inserted > 0 {
            EffectBegin::Inserted(record)
        } else {
            EffectBegin::Existing(record)
        })
    }

    fn finish(&self, key: &str, result_ref: &str, status: &str) -> Result<EffectRecord, String> {
        if result_ref.trim().is_empty() {
            return Err("effect ledger: downstream reference must not be empty".into());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(ledger_error)?;
        tx.execute(
            "UPDATE effect_records SET status = ?2, result_ref = ?3, completed_at = ?4
             WHERE key = ?1 AND status = 'pending'",
            params![key, status, result_ref, Utc::now().to_rfc3339()],
        )
        .map_err(ledger_error)?;
        let record = find_effect(&tx, key)?.ok_or_else(|| unknown_key(key))?;
        tx.commit().map_err(ledger_error)?;
        Ok(record)
    }

    fn get(&self, key: &str) -> Result<Option<EffectRecord>, String> {
        let conn = self.lock()?;
        find_effect(&conn, key)
    }
}

fn find_effect(conn: &Connection, key: &str) -> Result<Option<EffectRecord>, String> {
    conn.query_one(
        "SELECT key, intent_id, status, result_ref, created_at, completed_at
         FROM effect_records WHERE key = ?1",
        [key],
        |row| {
            let status: String = row.get(2)?;
            let status = match status.as_str() {
                "pending" => EffectStatus::Pending,
                "completed" => EffectStatus::Completed,
                "reconciled" => EffectStatus::Reconciled,
                _ => {
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        2,
                        Type::Text,
                        format!("invalid effect status: {status}").into(),
                    ));
                }
            };
            Ok(EffectRecord {
                key: row.get(0)?,
                intent_id: row.get(1)?,
                status,
                result_ref: row.get(3)?,
                created_at: parse_timestamp(&row.get::<_, String>(4)?, 4)?,
                completed_at: row
                    .get::<_, Option<String>>(5)?
                    .as_deref()
                    .map(|timestamp| parse_timestamp(timestamp, 5))
                    .transpose()?,
            })
        },
    )
    .optional()
    .map_err(ledger_error)
}

fn parse_timestamp(value: &str, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    value
        .parse()
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(err)))
}

fn unknown_key(key: &str) -> String {
    format!("effect ledger: unknown effect key {key:?}")
}

fn ledger_error(err: impl std::fmt::Display) -> String {
    format!("effect ledger: {err}")
}

/// Compute a SHA-256 hex key from ordered, length-prefixed parts.
/// The byte length and colon before each part keep field boundaries distinct.
pub fn effect_key(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.len().to_string());
        hash.update(b":");
        hash.update(part.as_bytes());
    }
    let mut key = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(&mut key, "{byte:02x}").expect("writing to a String cannot fail");
    }
    key
}
