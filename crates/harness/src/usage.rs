//! Durable token, cost, and latency measurements for model attempts.

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, types::Type, Connection, Params, Row};
use serde::{Deserialize, Serialize};
use std::ops::{Add, AddAssign};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSample {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost: Option<f64>,
    pub latency_ms: u64,
}

impl UsageSample {
    fn checked_add(&self, rhs: &Self) -> Option<Self> {
        Some(Self {
            input_tokens: self.input_tokens.checked_add(rhs.input_tokens)?,
            output_tokens: self.output_tokens.checked_add(rhs.output_tokens)?,
            cache_read_tokens: self.cache_read_tokens.checked_add(rhs.cache_read_tokens)?,
            cache_write_tokens: self
                .cache_write_tokens
                .checked_add(rhs.cache_write_tokens)?,
            cost: self.cost.zip(rhs.cost).map(|(left, right)| left + right),
            latency_ms: self.latency_ms.checked_add(rhs.latency_ms)?,
        })
    }

    fn from_row(row: &Row<'_>, start: usize) -> rusqlite::Result<Self> {
        let counter = |col| {
            let value: i64 = row.get(col)?;
            u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(col, value))
        };
        Ok(Self {
            input_tokens: counter(start)?,
            output_tokens: counter(start + 1)?,
            cache_read_tokens: counter(start + 2)?,
            cache_write_tokens: counter(start + 3)?,
            cost: row.get(start + 4)?,
            latency_ms: counter(start + 5)?,
        })
    }
}

impl Add for UsageSample {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        self.checked_add(&rhs).expect("usage sample overflow")
    }
}

impl AddAssign for UsageSample {
    fn add_assign(&mut self, rhs: Self) {
        *self = self.checked_add(&rhs).expect("usage sample overflow");
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub session_id: String,
    pub attempt_id: String,
    pub agent: String,
    pub model: String,
    pub sample: UsageSample,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost: Option<f64>,
    pub latency_ms: u64,
    pub records: usize,
}

impl UsageSummary {
    /// Output tokens per second across recorded runs. None when the timing
    /// or token data is unknown, so the UI can show `unknown` honestly.
    pub fn output_tokens_per_second(&self) -> Option<f64> {
        if self.latency_ms == 0 || self.records == 0 {
            return None;
        }
        Some(self.output_tokens as f64 / (self.latency_ms as f64 / 1000.0))
    }

    pub fn cache_hit_rate(&self) -> f64 {
        let read = self.cache_read_tokens as f64;
        let total = self.input_tokens as f64 + read;
        if total == 0.0 {
            0.0
        } else {
            read / total
        }
    }
}

/// How full a model's context was at its latest request. `tokens` is the
/// prompt plus completion of that one request (not a sum across tool rounds,
/// which would overstate it). `window` is None when the model's limit is
/// unknown; `estimated` marks a count computed locally because the provider
/// reported no usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSnapshot {
    /// "card", "session" or "chat" (a project's chat without a session).
    pub scope: String,
    pub scope_id: String,
    pub model: String,
    pub tokens: u64,
    pub window: Option<u64>,
    pub estimated: bool,
    /// Times the loop compacted this context so far.
    #[serde(default)]
    pub compactions: u64,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct UsageLedger {
    conn: Mutex<Connection>,
}

impl UsageLedger {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::initialize(Connection::open(path).map_err(ledger_error)?)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::initialize(Connection::open_in_memory().map_err(ledger_error)?)
    }

    fn initialize(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS usage_records (
                 id TEXT NOT NULL PRIMARY KEY,
                 session_id TEXT NOT NULL,
                 attempt_id TEXT NOT NULL,
                 agent TEXT NOT NULL,
                 model TEXT NOT NULL,
                 input_tokens INTEGER NOT NULL,
                 output_tokens INTEGER NOT NULL,
                 cache_read_tokens INTEGER NOT NULL,
                 cache_write_tokens INTEGER NOT NULL,
                 cost REAL,
                 latency_ms INTEGER NOT NULL,
                 recorded_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS usage_records_session ON usage_records (session_id);
             CREATE INDEX IF NOT EXISTS usage_records_agent ON usage_records (agent);
             CREATE TABLE IF NOT EXISTS context_snapshots (
                 scope TEXT NOT NULL,
                 scope_id TEXT NOT NULL,
                 snapshot TEXT NOT NULL,
                 recorded_at TEXT NOT NULL,
                 PRIMARY KEY (scope, scope_id)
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

    /// Insert a new record. Duplicate IDs and counters outside SQLite's signed
    /// integer range return errors.
    pub fn record(&self, record: &UsageRecord) -> Result<(), String> {
        let sample = &record.sample;
        if sample.cost.is_some_and(|cost| !cost.is_finite()) {
            return Err("usage ledger: cost must be finite".into());
        }
        let counter = |value| {
            i64::try_from(value).map_err(|_| "usage ledger: counter exceeds SQLite integer range")
        };
        self.lock()?
            .execute(
                "INSERT INTO usage_records (
                     id, session_id, attempt_id, agent, model, input_tokens, output_tokens,
                     cache_read_tokens, cache_write_tokens, cost, latency_ms, recorded_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    record.id,
                    record.session_id,
                    record.attempt_id,
                    record.agent,
                    record.model,
                    counter(sample.input_tokens)?,
                    counter(sample.output_tokens)?,
                    counter(sample.cache_read_tokens)?,
                    counter(sample.cache_write_tokens)?,
                    sample.cost,
                    counter(sample.latency_ms)?,
                    record
                        .recorded_at
                        .to_rfc3339_opts(SecondsFormat::Nanos, true),
                ],
            )
            .map_err(ledger_error)?;
        Ok(())
    }

    /// Store the latest context snapshot for its scope, replacing the last.
    pub fn record_context(&self, snapshot: &ContextSnapshot) -> Result<(), String> {
        let json = serde_json::to_string(snapshot).map_err(ledger_error)?;
        self.lock()?
            .execute(
                "INSERT INTO context_snapshots (scope, scope_id, snapshot, recorded_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(scope, scope_id) DO UPDATE SET
                   snapshot=excluded.snapshot, recorded_at=excluded.recorded_at",
                params![
                    snapshot.scope,
                    snapshot.scope_id,
                    json,
                    snapshot
                        .recorded_at
                        .to_rfc3339_opts(SecondsFormat::Nanos, true)
                ],
            )
            .map_err(ledger_error)?;
        Ok(())
    }

    /// Latest snapshot for one scope, or None when nothing was measured.
    pub fn context(&self, scope: &str, scope_id: &str) -> Result<Option<ContextSnapshot>, String> {
        Ok(self
            .contexts(scope, &[scope_id.to_string()])?
            .into_iter()
            .next())
    }

    /// Latest snapshots for several ids of one scope; ids never measured are
    /// absent from the result.
    pub fn contexts(&self, scope: &str, ids: &[String]) -> Result<Vec<ContextSnapshot>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT snapshot FROM context_snapshots WHERE scope = ?1 AND scope_id = ?2")
            .map_err(ledger_error)?;
        let mut out = Vec::new();
        for id in ids {
            let found: Option<String> = stmt
                .query_row(params![scope, id], |row| row.get(0))
                .map(Some)
                .or_else(|err| match err {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    err => Err(err),
                })
                .map_err(ledger_error)?;
            if let Some(json) = found {
                if let Ok(snapshot) = serde_json::from_str(&json) {
                    out.push(snapshot);
                }
            }
        }
        Ok(out)
    }

    pub fn summary_for_session(&self, session_id: &str) -> Result<UsageSummary, String> {
        self.summary("WHERE session_id = ?1", [session_id])
    }

    pub fn summary_for_agent(&self, agent: &str) -> Result<UsageSummary, String> {
        self.summary("WHERE agent = ?1", [agent])
    }

    pub fn summary_all(&self) -> Result<UsageSummary, String> {
        self.summary("", [])
    }

    /// Export a JSON array of records, ordered by timestamp and then ID.
    pub fn export_json(&self) -> Result<String, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, attempt_id, agent, model, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, cost, latency_ms, recorded_at
                 FROM usage_records ORDER BY recorded_at, id",
            )
            .map_err(ledger_error)?;
        let records = stmt
            .query_map([], |row| {
                let timestamp: String = row.get(11)?;
                let recorded_at = timestamp.parse().map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(11, Type::Text, Box::new(err))
                })?;
                Ok(UsageRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    attempt_id: row.get(2)?,
                    agent: row.get(3)?,
                    model: row.get(4)?,
                    sample: UsageSample::from_row(row, 5)?,
                    recorded_at,
                })
            })
            .map_err(ledger_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(ledger_error)?;
        serde_json::to_string(&records).map_err(ledger_error)
    }

    fn summary(&self, filter: &str, bindings: impl Params) -> Result<UsageSummary, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                        cost, latency_ms FROM usage_records {filter}"
            ))
            .map_err(ledger_error)?;
        let mut rows = stmt.query(bindings).map_err(ledger_error)?;
        let mut total = UsageSample {
            cost: Some(0.0),
            ..UsageSample::default()
        };
        let mut records = 0;
        while let Some(row) = rows.next().map_err(ledger_error)? {
            let sample = UsageSample::from_row(row, 0).map_err(ledger_error)?;
            total = total
                .checked_add(&sample)
                .ok_or("usage ledger: summary counter overflow")?;
            records += 1;
        }
        if total.cost.is_some_and(|cost| !cost.is_finite()) {
            return Err("usage ledger: summary cost overflow".into());
        }
        Ok(UsageSummary {
            input_tokens: total.input_tokens,
            output_tokens: total.output_tokens,
            cache_read_tokens: total.cache_read_tokens,
            cache_write_tokens: total.cache_write_tokens,
            cost: if records == 0 { None } else { total.cost },
            latency_ms: total.latency_ms,
            records,
        })
    }
}

fn ledger_error(err: impl std::fmt::Display) -> String {
    format!("usage ledger: {err}")
}
