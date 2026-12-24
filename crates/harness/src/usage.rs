//! Durable token, cost, and latency measurements for model attempts.

use crate::pricing::{CodexComparison, CodexUsage};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, types::Type, Connection, Row};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::{Add, AddAssign};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/usage.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageKind {
    Chat,
    Card,
    Schedule,
    Subagent,
    #[default]
    Other,
}

impl UsageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Card => "card",
            Self::Schedule => "schedule",
            Self::Subagent => "subagent",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolCount {
    pub calls: u64,
    pub errors: u64,
}

/// Additional measurements kept separate from the legacy usage export.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageDetails {
    pub project_id: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub phase: Option<crate::model_routing::RunPhase>,
    pub kind: UsageKind,
    pub card_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub estimated: bool,
    pub reasoning_tokens: u64,
    pub tool_calls: u64,
    pub tool_errors: u64,
    pub requests: u64,
    pub errors: u64,
    pub ttft_ms: Option<u64>,
    pub tools: BTreeMap<String, ToolCount>,
}

impl Default for UsageDetails {
    fn default() -> Self {
        Self {
            project_id: None,
            provider_id: None,
            model_id: None,
            phase: None,
            kind: UsageKind::Other,
            card_id: None,
            parent_session_id: None,
            estimated: false,
            reasoning_tokens: 0,
            tool_calls: 0,
            tool_errors: 0,
            requests: 1,
            errors: 0,
            ttft_ms: None,
            tools: BTreeMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct StatsRecord {
    pub usage: UsageRecord,
    pub details: UsageDetails,
}

/// Receives `stats_records` rows in bounded pages, oldest first, so callers
/// can aggregate large ledgers without materializing every record.
pub(crate) type StatsPageSink<'a> = &'a mut dyn FnMut(Vec<StatsRecord>) -> Result<(), String>;

/// An export larger than this fails the whole export instead of growing
/// without bound. 64 MiB covers a 100k-record ledger (about 29 MB) with room
/// to spare; a larger ledger must be narrowed or exported elsewhere.
pub(crate) const MAX_EXPORT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost: Option<f64>,
    pub latency_ms: u64,
    pub records: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimated: bool,
}

pub(crate) enum UsageSelection<'a> {
    All,
    Agent(&'a str),
    Session(&'a str),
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

crate::store_facade::store_facade! {
UsageLedger(UsageStorage, SqliteUsageLedger) -> String;
    [in_memory open_in_memory;]
    pub fn record_with_details(&self, record: &UsageRecord, details: &UsageDetails) -> Result<(), String>;
    pub(crate) fn finish_request(&self, id: &str, sample: &UsageSample, metrics: crate::agent::InferenceMeasurements) -> Result<(), String>;
    pub(crate) fn rearm_request(&self, id: &str, at: DateTime<Utc>) -> Result<(), String>;
    fn finish_tools(&self, attempt: &str, session: &str, phase: Option<crate::model_routing::RunPhase>, rows: &mut dyn Iterator<Item = (String, String, BTreeMap<String, ToolCount>)>) -> Result<(), String>;
    pub(crate) fn backfill(&self, sessions: &crate::sessions::SessionRegistry, providers: &[crate::provider_config::ProviderConfig]) -> Result<(), String>;
    /// The rows of one attempt, oldest first. The attempt ID is indexed.
    pub(crate) fn attempt_records(&self, attempt: &str) -> Result<Vec<StatsRecord>, String>;
    pub(crate) fn stats_records(&self, project: Option<&str>, provider: Option<&str>, model: Option<&str>, kind: Option<&str>, phase: Option<crate::model_routing::RunPhase>, from: Option<DateTime<Utc>>, to: DateTime<Utc>, with_tools: bool) -> Result<Vec<StatsRecord>, String>;
    /// The rows of `stats_records` delivered in bounded pages, oldest first.
    /// A stable dataset yields the same order and content as one large page.
    pub(crate) fn stats_records_stream(&self, project: Option<&str>, provider: Option<&str>, model: Option<&str>, kind: Option<&str>, phase: Option<crate::model_routing::RunPhase>, from: Option<DateTime<Utc>>, to: DateTime<Utc>, with_tools: bool, page_size: usize, sink: StatsPageSink) -> Result<(), String>;
    /// Store the latest context snapshot for its scope, replacing the last.
    pub fn record_context(&self, snapshot: &ContextSnapshot) -> Result<(), String>;
    /// Latest snapshots for several ids of one scope; ids never measured are
    /// absent from the result.
    pub fn contexts(&self, scope: &str, ids: &[String]) -> Result<Vec<ContextSnapshot>, String>;
    pub(crate) fn summary_selected(&self, selection: UsageSelection<'_>, comparison: Option<&CodexComparison<'_>>) -> Result<(UsageSummary, Option<f64>), String>;
    /// Export a JSON array of records, ordered by timestamp and then ID.
    /// Fails whole (no partial export) when the result exceeds
    /// [`MAX_EXPORT_BYTES`].
    pub fn export_json(&self) -> Result<String, String>;
}

impl UsageLedger {
    pub fn summary_for_session(&self, session_id: &str) -> Result<UsageSummary, String> {
        self.summary_selected(UsageSelection::Session(session_id), None)
            .map(|(summary, _)| summary)
    }

    pub fn summary_for_agent(&self, agent: &str) -> Result<UsageSummary, String> {
        self.summary_selected(UsageSelection::Agent(agent), None)
            .map(|(summary, _)| summary)
    }

    pub fn summary_all(&self) -> Result<UsageSummary, String> {
        self.summary_selected(UsageSelection::All, None)
            .map(|(summary, _)| summary)
    }

    /// Insert a new record. Duplicate IDs and counters outside SQLite's signed
    /// integer range return errors.
    pub fn record(&self, record: &UsageRecord) -> Result<(), String> {
        self.record_with_details(record, &UsageDetails::default())
    }

    pub(crate) fn finish_request_tools(
        &self,
        attempt: &str,
        session: &str,
        phase: Option<crate::model_routing::RunPhase>,
        mut rows: impl Iterator<Item = (String, String, BTreeMap<String, ToolCount>)>,
    ) -> Result<(), String> {
        self.finish_tools(attempt, session, phase, &mut rows)
    }

    /// Latest snapshot for one scope, or None when nothing was measured.
    pub fn context(&self, scope: &str, scope_id: &str) -> Result<Option<ContextSnapshot>, String> {
        Ok(self
            .contexts(scope, &[scope_id.to_string()])?
            .into_iter()
            .next())
    }
}

#[derive(Debug)]
struct SqliteUsageLedger {
    conn: Mutex<Connection>,
    /// A second connection for long reads of a ledger file, so that they do
    /// not make agent requests wait.
    reader: Option<Mutex<Connection>>,
}

impl SqliteUsageLedger {
    fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(ledger_error)?;
        // Keep the pre-dispatch intent durable across power loss, but use
        // one WAL sync per steady-state commit instead of a rollback journal.
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
            .map_err(ledger_error)?;
        let mut ledger = Self::initialize(conn)?;
        let reader = Connection::open(path).map_err(ledger_error)?;
        reader
            .execute_batch("PRAGMA query_only=ON;")
            .map_err(ledger_error)?;
        ledger.reader = Some(Mutex::new(reader));
        Ok(ledger)
    }

    fn open_in_memory() -> Result<Self, String> {
        Self::initialize(Connection::open_in_memory().map_err(ledger_error)?)
    }

    fn initialize(mut conn: Connection) -> Result<Self, String> {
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
                 recorded_at TEXT NOT NULL,
                 phase TEXT
             );
             CREATE INDEX IF NOT EXISTS usage_records_session ON usage_records (session_id);
             CREATE INDEX IF NOT EXISTS usage_records_agent ON usage_records (agent);
             CREATE INDEX IF NOT EXISTS usage_records_attempt ON usage_records (attempt_id);
             CREATE TABLE IF NOT EXISTS context_snapshots (
                 scope TEXT NOT NULL,
                 scope_id TEXT NOT NULL,
                 snapshot TEXT NOT NULL,
                 recorded_at TEXT NOT NULL,
                 PRIMARY KEY (scope, scope_id)
             );",
        )
        .map_err(ledger_error)?;
        let tx = conn.transaction().map_err(ledger_error)?;
        let columns = {
            let mut stmt = tx
                .prepare("PRAGMA table_info(usage_records)")
                .map_err(ledger_error)?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(ledger_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(ledger_error)?
        };
        for (name, definition) in [
            ("project_id", "TEXT"),
            ("provider_id", "TEXT"),
            ("model_id", "TEXT"),
            ("phase", "TEXT"),
            ("kind", "TEXT NOT NULL DEFAULT 'other'"),
            ("card_id", "TEXT"),
            ("parent_session_id", "TEXT"),
            ("estimated", "INTEGER NOT NULL DEFAULT 0"),
            ("reasoning_tokens", "INTEGER NOT NULL DEFAULT 0"),
            ("tool_calls", "INTEGER NOT NULL DEFAULT 0"),
            ("tool_errors", "INTEGER NOT NULL DEFAULT 0"),
            ("requests", "INTEGER NOT NULL DEFAULT 1"),
            ("errors", "INTEGER NOT NULL DEFAULT 0"),
            ("ttft_ms", "INTEGER"),
        ] {
            if !columns.iter().any(|column| column == name) {
                tx.execute(
                    &format!("ALTER TABLE usage_records ADD COLUMN {name} {definition}"),
                    [],
                )
                .map_err(ledger_error)?;
            }
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS usage_records_time ON usage_records (recorded_at);
             CREATE INDEX IF NOT EXISTS usage_records_parent ON usage_records (parent_session_id);
             CREATE INDEX IF NOT EXISTS usage_records_project
                 ON usage_records (project_id, recorded_at);
             CREATE TABLE IF NOT EXISTS usage_tool_counts (
                 record_id TEXT NOT NULL REFERENCES usage_records(id) ON DELETE CASCADE,
                 tool TEXT NOT NULL, calls INTEGER NOT NULL, errors INTEGER NOT NULL,
                 PRIMARY KEY (record_id, tool)
             );",
        )
        .map_err(ledger_error)?;
        tx.commit().map_err(ledger_error)?;
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(ledger_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
            reader: None,
        })
    }

    fn read_lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        match &self.reader {
            Some(reader) => Ok(reader.lock().unwrap_or_else(|err| err.into_inner())),
            None => self.lock(),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        // A transaction rolls back when a panic drops it, so a poisoned
        // connection stays usable.
        Ok(self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn record_with_details(
        &self,
        record: &UsageRecord,
        details: &UsageDetails,
    ) -> Result<(), String> {
        let sample = &record.sample;
        if sample.cost.is_some_and(|cost| !cost.is_finite()) {
            return Err("usage ledger: cost must be finite".into());
        }
        let counter = |value| {
            i64::try_from(value).map_err(|_| "usage ledger: counter exceeds SQLite integer range")
        };
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(ledger_error)?;
        tx.execute(
            "INSERT INTO usage_records (
                     id, session_id, attempt_id, agent, model, input_tokens, output_tokens,
                     cache_read_tokens, cache_write_tokens, cost, latency_ms, recorded_at,
                     project_id, provider_id, model_id, kind, card_id, reasoning_tokens,
                     tool_calls, tool_errors, requests, errors, ttft_ms, parent_session_id, estimated, phase
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                           ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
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
                details.project_id,
                details.provider_id,
                details.model_id,
                details.kind.as_str(),
                details.card_id,
                counter(details.reasoning_tokens)?,
                counter(details.tool_calls)?,
                counter(details.tool_errors)?,
                counter(details.requests)?,
                counter(details.errors)?,
                details.ttft_ms.map(counter).transpose()?,
                details.parent_session_id,
                details.estimated,
                details.phase.map(crate::model_routing::RunPhase::as_str),
            ],
        )
        .map_err(ledger_error)?;
        for (tool, count) in &details.tools {
            tx.execute(
                "INSERT INTO usage_tool_counts VALUES (?1, ?2, ?3, ?4)",
                params![
                    record.id,
                    tool,
                    counter(count.calls)?,
                    counter(count.errors)?
                ],
            )
            .map_err(ledger_error)?;
        }
        tx.commit().map_err(ledger_error)
    }

    fn finish_request(
        &self,
        id: &str,
        sample: &UsageSample,
        metrics: crate::agent::InferenceMeasurements,
    ) -> Result<(), String> {
        let counter = |v| i64::try_from(v).map_err(ledger_error);
        if sample.cost.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return Err("usage ledger: invalid reported cost".into());
        }
        let n = self
            .lock()?
            .execute(
                "UPDATE usage_records SET input_tokens=?2, output_tokens=?3, cache_read_tokens=?4,
             cache_write_tokens=?5, cost=?6, latency_ms=?7, reasoning_tokens=?8,
             errors=?9, ttft_ms=?10, estimated=?11 WHERE id=?1",
                params![
                    id,
                    counter(sample.input_tokens)?,
                    counter(sample.output_tokens)?,
                    counter(sample.cache_read_tokens)?,
                    counter(sample.cache_write_tokens)?,
                    sample.cost,
                    counter(sample.latency_ms)?,
                    counter(metrics.reasoning_tokens)?,
                    counter(metrics.errors)?,
                    metrics.ttft_ms.map(counter).transpose()?,
                    metrics.estimated
                ],
            )
            .map_err(ledger_error)?;
        if n != 1 {
            return Err("usage ledger: request intent not found".into());
        }
        Ok(())
    }

    fn rearm_request(&self, id: &str, at: DateTime<Utc>) -> Result<(), String> {
        let n = self
            .lock()?
            .execute(
                "UPDATE usage_records SET cost=NULL, recorded_at=?2
             WHERE id=?1 AND errors=1 AND cost=0",
                params![id, at.to_rfc3339_opts(SecondsFormat::Nanos, true)],
            )
            .map_err(ledger_error)?;
        if n != 1 {
            return Err("usage ledger: retry intent is not settled as unsent".into());
        }
        Ok(())
    }

    fn finish_tools(
        &self,
        attempt: &str,
        session: &str,
        phase: Option<crate::model_routing::RunPhase>,
        rows: &mut dyn Iterator<Item = (String, String, BTreeMap<String, ToolCount>)>,
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(ledger_error)?;
        tx.execute(
            "UPDATE usage_records SET session_id=?2 WHERE attempt_id=?1 AND session_id<>?2 AND phase IS ?3",
            params![attempt, session, phase.map(crate::model_routing::RunPhase::as_str)],
        )
        .map_err(ledger_error)?;
        for (provider, model, tools) in rows {
            if tools.is_empty() {
                continue;
            }
            let id = tx.query_row(
                "SELECT id FROM usage_records WHERE attempt_id=?1 AND provider_id=?2 AND model_id=?3 AND phase IS ?4
                 ORDER BY rowid DESC LIMIT 1",
                params![attempt, provider, model, phase.map(crate::model_routing::RunPhase::as_str)], |r| r.get::<_, String>(0),
            );
            let id = match id {
                Ok(id) => id,
                // Direct task dispatch can run no model on its parent.
                Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                Err(err) => return Err(ledger_error(err)),
            };
            tx.execute(
                "UPDATE usage_records SET tool_calls=?2, tool_errors=?3 WHERE id=?1",
                params![
                    id,
                    tools.values().map(|c| c.calls as i64).sum::<i64>(),
                    tools.values().map(|c| c.errors as i64).sum::<i64>()
                ],
            )
            .map_err(ledger_error)?;
            for (tool, count) in tools {
                tx.execute(
                    "INSERT INTO usage_tool_counts VALUES (?1, ?2, ?3, ?4)",
                    params![id, tool, count.calls as i64, count.errors as i64],
                )
                .map_err(ledger_error)?;
            }
        }
        tx.commit().map_err(ledger_error)
    }

    fn backfill(
        &self,
        sessions: &crate::sessions::SessionRegistry,
        providers: &[crate::provider_config::ProviderConfig],
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(ledger_error)?;
        let pending = {
            let mut stmt = tx
                .prepare("SELECT DISTINCT session_id FROM usage_records WHERE project_id IS NULL OR kind='other'")
                .map_err(ledger_error)?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(ledger_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(ledger_error)?
        };
        for id in pending {
            let Some(session) = sessions.get(&id).map_err(ledger_error)? else {
                continue;
            };
            tx.execute(
                "UPDATE usage_records
                    SET project_id = COALESCE(project_id, NULLIF(?2, '')),
                        kind = CASE WHEN kind != 'other' THEN kind
                                    WHEN ?3 IS NOT NULL THEN 'card'
                                    WHEN agent = 'orchestrator' OR ?4 = 'orchestrator' THEN 'chat'
                                    ELSE kind END,
                        card_id = COALESCE(card_id, ?3)
                  WHERE session_id = ?1 AND (project_id IS NULL OR kind = 'other')",
                params![id, session.project, session.card_id, session.agent],
            )
            .map_err(ledger_error)?;
        }
        for (name, id) in backfill_provider_names(providers) {
            tx.execute(
                "UPDATE usage_records SET provider_id = ?1, model_id = substr(model, length(?2) + 1)
                  WHERE provider_id IS NULL AND substr(model, 1, length(?2)) = ?2
                    AND length(model) > length(?2)",
                params![id, format!("{name}:")],
            )
            .map_err(ledger_error)?;
        }
        tx.commit().map_err(ledger_error)
    }

    fn stats_records(
        &self,
        project: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
        kind: Option<&str>,
        phase: Option<crate::model_routing::RunPhase>,
        from: Option<DateTime<Utc>>,
        to: DateTime<Utc>,
        with_tools: bool,
    ) -> Result<Vec<StatsRecord>, String> {
        let mut records = Vec::new();
        self.stats_records_stream(
            project,
            provider,
            model,
            kind,
            phase,
            from,
            to,
            with_tools,
            usize::MAX,
            &mut |page| {
                records.extend(page);
                Ok(())
            },
        )?;
        Ok(records)
    }

    fn stats_records_stream(
        &self,
        project: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
        kind: Option<&str>,
        phase: Option<crate::model_routing::RunPhase>,
        from: Option<DateTime<Utc>>,
        to: DateTime<Utc>,
        with_tools: bool,
        page_size: usize,
        sink: StatsPageSink,
    ) -> Result<(), String> {
        let page = page_size.min(1 << 20);
        let conn = self.read_lock()?;
        let mut stmt = conn
            .prepare(&stats_sql(project.is_some()))
            .map_err(ledger_error)?;
        // Bound the scan by UTC dates, then compare parsed timestamps for
        // exact inclusive endpoints, including old rows with less precision.
        let from_day = from.map(|t| t.format("%Y-%m-%d").to_string());
        let next_day = to
            .date_naive()
            .succ_opt()
            .ok_or("invalid end date")?
            .to_string();
        let rows = stmt
            .query_map(
                params![
                    project,
                    provider,
                    model,
                    kind,
                    from_day,
                    next_day,
                    phase.map(crate::model_routing::RunPhase::as_str)
                ],
                read_stats_row,
            )
            .map_err(ledger_error)?;
        let mut tools_stmt = conn
            .prepare("SELECT tool, calls, errors FROM usage_tool_counts WHERE record_id = ?1")
            .map_err(ledger_error)?;
        let mut buffered: Vec<StatsRecord> = Vec::new();
        for row in rows {
            let mut row = row.map_err(ledger_error)?;
            if from.is_some_and(|from| row.usage.recorded_at < from) || row.usage.recorded_at > to {
                continue;
            }
            if with_tools && row.details.tool_calls > 0 {
                row.details.tools = tools_stmt
                    .query_map([&row.usage.id], |r| {
                        Ok((
                            r.get(0)?,
                            ToolCount {
                                calls: unsigned(r, 1)?,
                                errors: unsigned(r, 2)?,
                            },
                        ))
                    })
                    .map_err(ledger_error)?
                    .collect::<Result<_, _>>()
                    .map_err(ledger_error)?;
            }
            buffered.push(row);
            if buffered.len() >= page {
                sink(std::mem::take(&mut buffered))?;
            }
        }
        if !buffered.is_empty() {
            sink(buffered)?;
        }
        Ok(())
    }

    fn attempt_records(&self, attempt: &str) -> Result<Vec<StatsRecord>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, attempt_id, agent, model, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, cost, latency_ms, recorded_at,
                    project_id, provider_id, model_id, kind, card_id, reasoning_tokens,
                    tool_calls, tool_errors, requests, errors, ttft_ms, parent_session_id, estimated, phase
             FROM usage_records WHERE attempt_id = ?1 ORDER BY recorded_at, id",
            )
            .map_err(ledger_error)?;
        let rows = stmt
            .query_map([attempt], read_stats_row)
            .map_err(ledger_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(ledger_error)?;
        Ok(rows)
    }

    fn record_context(&self, snapshot: &ContextSnapshot) -> Result<(), String> {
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

    fn contexts(&self, scope: &str, ids: &[String]) -> Result<Vec<ContextSnapshot>, String> {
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

    fn summary_selected(
        &self,
        selection: UsageSelection<'_>,
        comparison: Option<&CodexComparison<'_>>,
    ) -> Result<(UsageSummary, Option<f64>), String> {
        match selection {
            UsageSelection::All => self.summary("", &[], comparison),
            UsageSelection::Agent(agent) => self.summary("WHERE agent = ?1", &[agent], comparison),
            UsageSelection::Session("chat") => self.summary(
                "WHERE session_id = 'chat' OR session_id GLOB 'chat:*'",
                &[],
                comparison,
            ),
            UsageSelection::Session(session_id) => self.summary(
                "WHERE session_id IN (
                    WITH RECURSIVE family(id) AS (
                        VALUES (?1)
                        UNION
                        SELECT u.session_id FROM usage_records u JOIN family f ON u.parent_session_id = f.id
                    ) SELECT id FROM family
                )",
                &[session_id],
                comparison,
            ),
        }
    }

    fn export_json(&self) -> Result<String, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, attempt_id, agent, model, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, cost, latency_ms, recorded_at,
                        kind, parent_session_id, estimated
                 FROM usage_records ORDER BY recorded_at, id",
            )
            .map_err(ledger_error)?;
        // Serialize record by record: the intermediate value vector would
        // double peak memory on large ledgers.
        let mut out = String::from("[");
        let mut first = true;
        for row in stmt
            .query_map([], |row| {
                let record = read_record(row)?;
                let kind: String = row.get(12)?;
                let parent: Option<String> = row.get(13)?;
                let estimated: bool = row.get(14)?;
                Ok((record, kind, parent, estimated))
            })
            .map_err(ledger_error)?
        {
            let (record, kind, parent, estimated) = row.map_err(ledger_error)?;
            if !first {
                out.push(',');
            }
            first = false;
            let mut value = serde_json::to_value(&record).map_err(ledger_error)?;
            if let Some(parent) = parent {
                value["kind"] = serde_json::json!(kind);
                value["parent_session_id"] = serde_json::json!(parent);
            }
            if estimated {
                value["estimated"] = serde_json::json!(estimated);
            }
            out.push_str(&serde_json::to_string(&value).map_err(ledger_error)?);
            // Reserve the final byte for the closing bracket.
            if out.len() >= MAX_EXPORT_BYTES {
                return Err(format!(
                    "usage export exceeds the {MAX_EXPORT_BYTES} byte limit"
                ));
            }
        }
        out.push(']');
        Ok(out)
    }

    fn summary(
        &self,
        filter: &str,
        bindings: &[&str],
        comparison: Option<&CodexComparison<'_>>,
    ) -> Result<(UsageSummary, Option<f64>), String> {
        let conn = self.read_lock()?;
        if comparison.is_none() {
            // A counter that SQLite cannot add goes to the row loop below.
            if let Ok(summary) = summed(&conn, filter, bindings) {
                return Ok((summary, None));
            }
        }
        let extra = if comparison.is_some() {
            ", id, attempt_id, provider_id, model_id, requests, errors"
        } else {
            ""
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                        cost, latency_ms, estimated{extra} FROM usage_records {filter}"
            ))
            .map_err(ledger_error)?;
        let mut rows = stmt
            .query(rusqlite::params_from_iter(bindings))
            .map_err(ledger_error)?;
        let mut total = UsageSample {
            cost: Some(0.0),
            ..UsageSample::default()
        };
        let mut records = 0;
        let mut estimated = false;
        let mut api_equivalent = None;
        while let Some(row) = rows.next().map_err(ledger_error)? {
            let sample = UsageSample::from_row(row, 0).map_err(ledger_error)?;
            let row_estimated = row.get::<_, bool>(6).map_err(ledger_error)?;
            if let Some(prices) = comparison {
                let cost = prices.cost(
                    &sample,
                    CodexUsage {
                        id: row
                            .get_ref(7)
                            .and_then(|v| Ok(v.as_str()?))
                            .map_err(ledger_error)?,
                        attempt_id: row
                            .get_ref(8)
                            .and_then(|v| Ok(v.as_str()?))
                            .map_err(ledger_error)?,
                        provider_id: row
                            .get_ref(9)
                            .and_then(|v| Ok(v.as_str_or_null()?))
                            .map_err(ledger_error)?,
                        model_id: row
                            .get_ref(10)
                            .and_then(|v| Ok(v.as_str_or_null()?))
                            .map_err(ledger_error)?,
                        requests: unsigned(row, 11).map_err(ledger_error)?,
                        errors: unsigned(row, 12).map_err(ledger_error)?,
                        estimated: row_estimated,
                    },
                );
                if let Some(cost) = cost {
                    *api_equivalent.get_or_insert(0.0) += cost;
                }
            }
            total = total
                .checked_add(&sample)
                .ok_or("usage ledger: summary counter overflow")?;
            records += 1;
            estimated |= row_estimated;
        }
        if total.cost.is_some_and(|cost| !cost.is_finite()) {
            return Err("usage ledger: summary cost overflow".into());
        }
        Ok((
            UsageSummary {
                input_tokens: total.input_tokens,
                output_tokens: total.output_tokens,
                cache_read_tokens: total.cache_read_tokens,
                cache_write_tokens: total.cache_write_tokens,
                cost: if records == 0 { None } else { total.cost },
                latency_ms: total.latency_ms,
                records,
                estimated,
            },
            api_equivalent,
        ))
    }
}

/// The totals with SQLite sums. Cost is still added row by row in the same
/// order as before: SQLite adds REAL values with a different rounding.
fn summed(conn: &Connection, filter: &str, bindings: &[&str]) -> Result<UsageSummary, String> {
    // One snapshot for both statements.
    let tx = conn.unchecked_transaction().map_err(ledger_error)?;
    let params = || rusqlite::params_from_iter(bindings);
    let (mut summary, priced) = tx
        .query_row(
            &format!(
                "SELECT COUNT(*), COUNT(cost), COALESCE(SUM(input_tokens), 0),
                        COALESCE(SUM(output_tokens), 0), COALESCE(SUM(cache_read_tokens), 0),
                        COALESCE(SUM(cache_write_tokens), 0), COALESCE(SUM(latency_ms), 0),
                        COALESCE(MAX(estimated), 0)
                 FROM usage_records {filter}"
            ),
            params(),
            |row| {
                Ok((
                    UsageSummary {
                        records: unsigned(row, 0)? as _,
                        input_tokens: unsigned(row, 2)?,
                        output_tokens: unsigned(row, 3)?,
                        cache_read_tokens: unsigned(row, 4)?,
                        cache_write_tokens: unsigned(row, 5)?,
                        latency_ms: unsigned(row, 6)?,
                        estimated: row.get(7)?,
                        cost: None,
                    },
                    unsigned(row, 1)?,
                ))
            },
        )
        .map_err(ledger_error)?;
    if priced > 0 && priced == summary.records as u64 {
        let mut stmt = tx
            .prepare(&format!("SELECT cost FROM usage_records {filter}"))
            .map_err(ledger_error)?;
        let mut total = 0.0;
        for cost in stmt
            .query_map(params(), |row| row.get::<_, f64>(0))
            .map_err(ledger_error)?
        {
            total += cost.map_err(ledger_error)?;
        }
        if !total.is_finite() {
            return Err("usage ledger: summary cost overflow".into());
        }
        summary.cost = Some(total);
    }
    Ok(summary)
}

fn backfill_provider_names(
    providers: &[crate::provider_config::ProviderConfig],
) -> Vec<(&str, &str)> {
    // Match a unique name and a literal prefix. Use the longest match when
    // names themselves contain colons.
    let mut names = BTreeMap::<&str, Vec<&str>>::new();
    for provider in providers {
        names.entry(&provider.name).or_default().push(&provider.id);
    }
    let mut names: Vec<_> = names
        .into_iter()
        .filter_map(|(name, ids)| (ids.len() == 1).then(|| (name, ids[0])))
        .collect();
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    names
}

/// The project filter is written out, so that SQLite can use its index.
fn stats_sql(one_project: bool) -> String {
    let project = if one_project {
        "project_id = ?1"
    } else {
        "?1 IS NULL"
    };
    format!(
        "SELECT id, session_id, attempt_id, agent, model, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, cost, latency_ms, recorded_at,
                    project_id, provider_id, model_id, kind, card_id, reasoning_tokens,
                    tool_calls, tool_errors, requests, errors, ttft_ms, parent_session_id, estimated, phase
             FROM usage_records
             WHERE {project} AND (?2 IS NULL OR provider_id = ?2)
               AND (?3 IS NULL OR COALESCE(model_id, model) = ?3)
               AND (?4 IS NULL OR kind = ?4)
               AND (?5 IS NULL OR recorded_at >= ?5) AND recorded_at < ?6
               AND (?7 IS NULL OR phase = ?7)
             ORDER BY recorded_at, id"
    )
}

fn read_stats_row(row: &Row<'_>) -> rusqlite::Result<StatsRecord> {
    Ok(StatsRecord {
        usage: read_record(row)?,
        details: UsageDetails {
            project_id: row.get(12)?,
            provider_id: row.get(13)?,
            model_id: row.get(14)?,
            phase: match row.get::<_, Option<String>>(25)?.as_deref() {
                Some("planner") => Some(crate::model_routing::RunPhase::Planner),
                Some("editor") => Some(crate::model_routing::RunPhase::Editor),
                _ => None,
            },
            kind: match row.get::<_, String>(15)?.as_str() {
                "chat" => UsageKind::Chat,
                "card" => UsageKind::Card,
                "schedule" => UsageKind::Schedule,
                "subagent" => UsageKind::Subagent,
                _ => UsageKind::Other,
            },
            card_id: row.get(16)?,
            parent_session_id: row.get(23)?,
            estimated: row.get(24)?,
            reasoning_tokens: unsigned(row, 17)?,
            tool_calls: unsigned(row, 18)?,
            tool_errors: unsigned(row, 19)?,
            requests: unsigned(row, 20)?,
            errors: unsigned(row, 21)?,
            ttft_ms: match row.get::<_, Option<i64>>(22)? {
                Some(_) => Some(unsigned(row, 22)?),
                None => None,
            },
            tools: BTreeMap::new(),
        },
    })
}

fn read_record(row: &Row<'_>) -> rusqlite::Result<UsageRecord> {
    let timestamp: String = row.get(11)?;
    let recorded_at = timestamp
        .parse()
        .map_err(|err| rusqlite::Error::FromSqlConversionFailure(11, Type::Text, Box::new(err)))?;
    Ok(UsageRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        attempt_id: row.get(2)?,
        agent: row.get(3)?,
        model: row.get(4)?,
        sample: UsageSample::from_row(row, 5)?,
        recorded_at,
    })
}

fn unsigned(row: &Row<'_>, col: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(col)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(col, value))
}

fn ledger_error(err: impl std::fmt::Display) -> String {
    format!("usage ledger: {err}")
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let ledger = SqliteUsageLedger::open_in_memory().unwrap();

        ledger
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = ledger.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        let after = ledger.lock().unwrap();
        after
            .execute("DELETE FROM usage_records WHERE id='absent'", [])
            .unwrap();
        drop(after);
        let rows: i64 = ledger
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}

#[cfg(test)]
mod read_lock_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn project_stats_reads_use_the_project_index() {
        let ledger = SqliteUsageLedger::open_in_memory().unwrap();
        let conn = ledger.lock().unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {}", stats_sql(true));
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows = stmt
            .query_map(
                params![
                    "p",
                    None::<&str>,
                    None::<&str>,
                    None::<&str>,
                    None::<&str>,
                    "z",
                    None::<&str>
                ],
                |row| row.get::<_, String>(3),
            )
            .unwrap();
        let plan: Vec<String> = rows.map(Result::unwrap).collect();
        assert!(
            plan.iter()
                .any(|line| line.contains("usage_records_project")),
            "{plan:?}"
        );
    }

    /// Agents take the write lock before each request. A panel read must not
    /// hold it, and so must not wait for it.
    #[test]
    fn panel_reads_do_not_take_the_write_lock() {
        let dir = crate::types::scratch_root().join(format!("usage-read-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let ledger = Arc::new(SqliteUsageLedger::open(&dir.join("usage.db")).unwrap());
        let held = ledger.lock().unwrap();
        let reader = ledger.clone();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let summary = reader.summary_selected(UsageSelection::All, None);
            let rows = reader.stats_records(
                Some("project"),
                None,
                None,
                None,
                None,
                None,
                Utc::now(),
                false,
            );
            send.send((summary.is_ok(), rows.is_ok())).ok();
        });
        let done = receive.recv_timeout(std::time::Duration::from_secs(60));
        drop(held);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(done, Ok((true, true)));
    }
}
