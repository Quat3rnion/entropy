//! Durable, append-ordered session traces. Opening a store never runs or
//! resumes a session.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use uuid::Uuid;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/traces.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

const DETAIL_LIMIT: usize = 4096;
const REDACTED: &str = "[redacted]";

/// Default page size for the bounded summary list.
pub const TRACE_SUMMARY_PAGE_SIZE: usize = 50;
/// A single summary query never returns more sessions than this.
pub const SUMMARY_LIMIT_MAX: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TraceOutcome {
    Completed,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEvent {
    pub at: DateTime<Utc>,
    pub session_id: String,
    pub attempt_id: String,
    pub agent: String,
    pub kind: String,
    /// A summary, not a raw body. A JSON summary can include numeric token
    /// counts (`input_tokens`, `output_tokens`) for this event.
    pub detail: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSession {
    pub id: String,
    pub agent: String,
    pub goal: String,
    pub status: TraceOutcome,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub events: Vec<TraceEvent>,
    /// Duration in milliseconds and the sum of supplied per-event token
    /// counts. Each value is null when no measurement is available.
    pub metadata: Value,
}

/// One trace session header with its event count. A summary never carries
/// event payloads, so listing can stay bounded while detail stays complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSummary {
    pub id: String,
    pub agent: String,
    pub goal: String,
    pub status: TraceOutcome,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Stored event payloads are never read to build a summary.
    #[serde(default)]
    pub event_count: usize,
}

/// One bounded page of summaries plus the total number of sessions. `limit`
/// and `offset` echo the request after clamping, so a caller can see that a
/// page was bounded instead of complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSummaryPage {
    pub sessions: Vec<TraceSummary>,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

crate::store_facade::store_facade! {
TraceStore(TraceStorage, SqliteTraceStore) -> String;
    [in_memory open_in_memory;]
    pub fn start(&self, agent: &str, goal: &str) -> Result<TraceSession, String>;
    pub(crate) fn finish_with_events(&self, session_id: &str, outcome: TraceOutcome, events: &[TraceEvent]) -> Result<(), String>;
    pub fn get(&self, session_id: &str) -> Result<Option<TraceSession>, String>;
    pub fn list(&self) -> Result<Vec<TraceSession>, String>;
    /// Bounded, event-free page of session headers in start order. `limit` is
    /// clamped to 1..=SUMMARY_LIMIT_MAX; an out-of-range offset is an empty
    /// page with the full total.
    pub fn list_summaries(&self, limit: usize, offset: usize) -> Result<TraceSummaryPage, String>;
    /// Bounded targeted lookup for one session's summary, independent of any
    /// global page. `None` means no trace references that session id.
    pub fn find_summary(&self, session_id: &str) -> Result<Option<TraceSummary>, String>;
    fn write_event(&self, event: &TraceEvent, detail: &str, sensitive: bool) -> Result<(), String>;
}

impl TraceStore {
    pub fn append(&self, event: &TraceEvent) -> Result<(), String> {
        self.write_event(event, &event.detail, false)
    }

    /// Replace the summary with a redacted, bounded body. This is opt-in;
    /// normal append does not receive the raw body.
    pub fn append_sensitive(&self, event: &TraceEvent, raw_body: &str) -> Result<(), String> {
        self.write_event(event, raw_body, true)
    }

    /// Seal a session with an explicit outcome. An explicitly finished
    /// Unknown is distinct from an interrupted session without a finish.
    pub fn finish(&self, session_id: &str, outcome: TraceOutcome) -> Result<(), String> {
        self.finish_with_events(session_id, outcome, &[])
    }

    /// Export one session header, then one event record per line.
    pub fn export_jsonl(&self, session_id: &str) -> Result<String, String> {
        let mut session = self.for_export(session_id)?;
        let events = std::mem::take(&mut session.events);
        let mut header = json!(session);
        header.as_object_mut().unwrap().remove("events");
        header["type"] = json!("session");
        let mut out = header.to_string();
        out.push('\n');
        for event in events {
            let mut record = json!(event);
            record["type"] = json!("event");
            writeln!(out, "{record}").unwrap();
        }
        Ok(out)
    }

    pub fn export_markdown(&self, session_id: &str) -> Result<String, String> {
        let session = self.for_export(session_id)?;
        let mut out = format!(
            "# Session trace\n\nOutcome: {:?}\n\nStarted: {}\n\n",
            session.status,
            session.started_at.to_rfc3339(),
        );
        if let Some(at) = session.finished_at {
            writeln!(out, "Finished: {}\n", at.to_rfc3339()).unwrap();
        }
        markdown_block(
            &mut out,
            &format!(
                "Session: {}\nAgent: {}\nGoal: {}\nMetadata: {}",
                session.id, session.agent, session.goal, session.metadata
            ),
        );
        out.push_str("## Events\n\n");
        for (index, event) in session.events.iter().enumerate() {
            writeln!(out, "### Event {}\n", index + 1).unwrap();
            markdown_block(
                &mut out,
                &format!(
                    "{} {} ({} / {})\nRevision: {}\n{}",
                    event.at.to_rfc3339(),
                    event.kind,
                    event.agent,
                    event.attempt_id,
                    event.revision.as_deref().unwrap_or("-"),
                    event.detail
                ),
            );
        }
        Ok(out)
    }

    /// Mask common credential forms. This is not a general-purpose scrubber
    /// for arbitrary private text or custom credential encodings.
    pub fn redact(raw: &str) -> String {
        let bytes = raw.as_bytes();
        let mut out = String::new();
        let mut cursor = 0;
        let mut copied = 0;
        while cursor < bytes.len() {
            if !word_byte(bytes[cursor]) {
                cursor += 1;
                continue;
            }
            let start = cursor;
            while cursor < bytes.len() && word_byte(bytes[cursor]) {
                cursor += 1;
            }
            let word = &raw[start..cursor];
            let spaced_key = if word.eq_ignore_ascii_case("api") {
                let next = skip_space(bytes, cursor);
                let end = next.saturating_add(3);
                if next > cursor
                    && bytes
                        .get(next..end)
                        .is_some_and(|text| text.eq_ignore_ascii_case(b"key"))
                {
                    Some(end)
                } else {
                    None
                }
            } else {
                None
            };
            let label = word.to_ascii_lowercase();
            let key = matches!(
                label.as_str(),
                "api_key"
                    | "apikey"
                    | "api-key"
                    | "x-api-key"
                    | "token"
                    | "access_token"
                    | "refresh_token"
                    | "secret"
                    | "password"
            ) || label.ends_with("_api_key")
                || label.ends_with("-api-key");
            let value = if credential_prefix(word) {
                Some(start)
            } else if word.eq_ignore_ascii_case("bearer") {
                let next = skip_space(bytes, cursor);
                (next > cursor).then_some(next)
            } else if key || spaced_key.is_some() {
                let key_end = spaced_key.unwrap_or(cursor);
                let after_key = if start > 0
                    && matches!(bytes[start - 1], b'\'' | b'"')
                    && bytes.get(key_end) == Some(&bytes[start - 1])
                {
                    key_end + 1
                } else {
                    key_end
                };
                let separator = skip_space(bytes, after_key);
                if matches!(bytes.get(separator), Some(b'=' | b':')) {
                    Some(skip_space(bytes, separator + 1))
                } else {
                    None
                }
            } else {
                None
            };
            let Some(value) = value else {
                continue;
            };
            let (from, to) = credential_value(bytes, value);
            if from < to {
                out.push_str(&raw[copied..from]);
                out.push_str(REDACTED);
                copied = to;
                cursor = to;
            }
        }
        out.push_str(&raw[copied..]);
        out
    }

    fn for_export(&self, session_id: &str) -> Result<TraceSession, String> {
        self.get(session_id)?
            .ok_or_else(|| "trace session does not exist".into())
    }
}

#[derive(Debug)]
struct SqliteTraceStore {
    conn: Mutex<Connection>,
}

impl SqliteTraceStore {
    fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(db_error)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS trace_sessions (
                 id TEXT PRIMARY KEY, agent TEXT NOT NULL, goal TEXT NOT NULL,
                 status TEXT NOT NULL, started_at TEXT NOT NULL, finished_at TEXT
             );
             CREATE TABLE IF NOT EXISTS trace_events (
                 seq INTEGER PRIMARY KEY,
                 session_id TEXT NOT NULL REFERENCES trace_sessions(id),
                 payload TEXT NOT NULL, sensitive INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS trace_events_by_session
                 ON trace_events(session_id, seq);",
        )
        .map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    fn start(&self, agent: &str, goal: &str) -> Result<TraceSession, String> {
        let session = TraceSession {
            id: format!("trace-{}", Uuid::new_v4()),
            agent: TraceStore::redact(agent),
            goal: TraceStore::redact(goal),
            status: TraceOutcome::Unknown,
            started_at: Utc::now(),
            finished_at: None,
            events: Vec::new(),
            metadata: metadata(None, None, None),
        };
        self.lock()?
            .execute(
                "INSERT INTO trace_sessions (id, agent, goal, status, started_at)
                 VALUES (?1, ?2, ?3, 'Unknown', ?4)",
                params![
                    session.id,
                    session.agent,
                    session.goal,
                    session.started_at.to_rfc3339()
                ],
            )
            .map_err(db_error)?;
        Ok(session)
    }

    fn finish_with_events(
        &self,
        session_id: &str,
        outcome: TraceOutcome,
        events: &[TraceEvent],
    ) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(db_error)?;
        for event in events {
            Self::insert_event(&tx, event, &event.detail, false)?;
        }
        let changed = tx
            .execute(
                "UPDATE trace_sessions SET status = ?2, finished_at = ?3
                 WHERE id = ?1 AND finished_at IS NULL",
                params![session_id, format!("{outcome:?}"), Utc::now().to_rfc3339()],
            )
            .map_err(db_error)?;
        Self::require_open_session(changed)?;
        tx.commit().map_err(db_error)
    }

    fn get(&self, session_id: &str) -> Result<Option<TraceSession>, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(db_error)?;
        let mut session = tx
            .query_row(
                "SELECT id, agent, goal, status, started_at, finished_at
                 FROM trace_sessions WHERE id = ?1",
                [session_id],
                read_session,
            )
            .optional()
            .map_err(db_error)?;
        if let Some(session) = &mut session {
            read_events(&tx, session)?;
        }
        tx.commit().map_err(db_error)?;
        Ok(session)
    }

    fn list(&self) -> Result<Vec<TraceSession>, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(db_error)?;
        let mut sessions = {
            let mut stmt = tx
                .prepare(
                    "SELECT id, agent, goal, status, started_at, finished_at
                     FROM trace_sessions ORDER BY rowid",
                )
                .map_err(db_error)?;
            let rows = stmt.query_map([], read_session).map_err(db_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(db_error)?
        };
        for session in &mut sessions {
            read_events(&tx, session)?;
        }
        tx.commit().map_err(db_error)?;
        Ok(sessions)
    }

    fn list_summaries(&self, limit: usize, offset: usize) -> Result<TraceSummaryPage, String> {
        let conn = self.lock()?;
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM trace_sessions", [], |row| row.get(0))
            .map_err(db_error)?;
        let limit = limit.clamp(1, SUMMARY_LIMIT_MAX);
        // Headers only: the payload column stays unread, so the page cost
        // does not grow with stored event bodies.
        let mut stmt = conn
            .prepare(
                "SELECT id, agent, goal, status, started_at, finished_at
                 FROM trace_sessions ORDER BY rowid LIMIT ?1 OFFSET ?2",
            )
            .map_err(db_error)?;
        let rows = stmt
            .query_map(
                params![
                    i64::try_from(limit).unwrap_or(0),
                    i64::try_from(offset).unwrap_or(0)
                ],
                read_summary,
            )
            .map_err(db_error)?;
        let mut sessions: Vec<TraceSummary> =
            rows.collect::<Result<Vec<_>, _>>().map_err(db_error)?;
        if !sessions.is_empty() {
            // One grouped count query for the whole page, never a payload read.
            let ids: Vec<&str> = sessions.iter().map(|summary| summary.id.as_str()).collect();
            let marks = vec!["?"; ids.len()].join(",");
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT session_id, COUNT(*) FROM trace_events
                     WHERE session_id IN ({marks}) GROUP BY session_id"
                ))
                .map_err(db_error)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(ids), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(db_error)?;
            let counts: std::collections::HashMap<String, i64> = rows
                .collect::<Result<Vec<_>, _>>()
                .map_err(db_error)?
                .into_iter()
                .collect();
            for summary in &mut sessions {
                summary.event_count = counts.get(&summary.id).copied().unwrap_or(0).max(0) as usize;
            }
        }
        Ok(TraceSummaryPage {
            sessions,
            total: total.max(0) as usize,
            limit,
            offset,
        })
    }

    fn find_summary(&self, session_id: &str) -> Result<Option<TraceSummary>, String> {
        let conn = self.lock()?;
        // One indexed header row plus one grouped count; no payload reads.
        let mut stmt = conn
            .prepare(
                "SELECT id, agent, goal, status, started_at, finished_at
                 FROM trace_sessions WHERE id = ?1",
            )
            .map_err(db_error)?;
        let mut summary: Option<TraceSummary> = stmt
            .query_map([session_id], read_summary)
            .map_err(db_error)?
            .next()
            .transpose()
            .map_err(db_error)?;
        if let Some(summary) = &mut summary {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM trace_events WHERE session_id = ?1",
                    [session_id],
                    |row| row.get(0),
                )
                .map_err(db_error)?;
            summary.event_count = count.max(0) as usize;
        }
        Ok(summary)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "trace store lock poisoned".into())
    }

    fn write_event(&self, event: &TraceEvent, detail: &str, sensitive: bool) -> Result<(), String> {
        let conn = self.lock()?;
        Self::insert_event(&conn, event, detail, sensitive)
    }

    fn insert_event(
        conn: &Connection,
        event: &TraceEvent,
        detail: &str,
        sensitive: bool,
    ) -> Result<(), String> {
        let stored = sanitize(event, detail);
        let payload = serde_json::to_string(&stored).map_err(|e| e.to_string())?;
        let changed = conn
            .execute(
                "INSERT INTO trace_events (session_id, payload, sensitive)
                 SELECT id, ?2, ?3 FROM trace_sessions WHERE id = ?1 AND finished_at IS NULL",
                params![event.session_id, payload, sensitive],
            )
            .map_err(db_error)?;
        Self::require_open_session(changed)
    }

    fn require_open_session(changed: usize) -> Result<(), String> {
        if changed == 0 {
            return Err("trace session does not exist or is already finished".into());
        }
        Ok(())
    }
}

fn sanitize(event: &TraceEvent, detail: &str) -> TraceEvent {
    let detail = TraceStore::redact(detail);
    let mut end = detail.len().min(DETAIL_LIMIT);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    TraceEvent {
        detail: detail[..end].to_owned(),
        agent: TraceStore::redact(&event.agent),
        kind: TraceStore::redact(&event.kind),
        attempt_id: TraceStore::redact(&event.attempt_id),
        revision: event.revision.as_deref().map(TraceStore::redact),
        session_id: event.session_id.clone(),
        at: event.at,
    }
}

fn db_error(error: rusqlite::Error) -> String {
    format!("trace store: {error}")
}

fn timestamp(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<DateTime<Utc>>> {
    row.get::<_, Option<String>>(index)?
        .map(|text| {
            text.parse().map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()
}

fn read_session(row: &Row<'_>) -> rusqlite::Result<TraceSession> {
    let status = match row.get::<_, String>(3)?.as_str() {
        "Completed" => TraceOutcome::Completed,
        "Failed" => TraceOutcome::Failed,
        "Unknown" => TraceOutcome::Unknown,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(TraceSession {
        id: row.get(0)?,
        agent: row.get(1)?,
        goal: row.get(2)?,
        status,
        started_at: timestamp(row, 4)?.ok_or(rusqlite::Error::InvalidQuery)?,
        finished_at: timestamp(row, 5)?,
        events: Vec::new(),
        metadata: Value::Null,
    })
}

fn read_summary(row: &Row<'_>) -> rusqlite::Result<TraceSummary> {
    let status = match row.get::<_, String>(3)?.as_str() {
        "Completed" => TraceOutcome::Completed,
        "Failed" => TraceOutcome::Failed,
        "Unknown" => TraceOutcome::Unknown,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(TraceSummary {
        id: row.get(0)?,
        agent: row.get(1)?,
        goal: row.get(2)?,
        status,
        started_at: timestamp(row, 4)?.ok_or(rusqlite::Error::InvalidQuery)?,
        finished_at: timestamp(row, 5)?,
        event_count: 0,
    })
}

fn read_events(tx: &Transaction<'_>, session: &mut TraceSession) -> Result<(), String> {
    let mut stmt = tx
        .prepare("SELECT payload, sensitive FROM trace_events WHERE session_id = ?1 ORDER BY seq")
        .map_err(db_error)?;
    let mut rows = stmt.query([&session.id]).map_err(db_error)?;
    let mut events = Vec::new();
    while let Some(row) = rows.next().map_err(db_error)? {
        let payload: String = row.get(0).map_err(db_error)?;
        let event: TraceEvent = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
        let sensitive: bool = row.get(1).map_err(db_error)?;
        events.push((event, sensitive));
    }
    materialize_events(session, events);
    Ok(())
}

fn materialize_events(
    session: &mut TraceSession,
    events: impl IntoIterator<Item = (TraceEvent, bool)>,
) {
    let mut input = None;
    let mut output = None;
    for (event, sensitive) in events {
        if !sensitive {
            if let Ok(detail) = serde_json::from_str::<Value>(&event.detail) {
                add_tokens(&mut input, detail["input_tokens"].as_u64());
                add_tokens(&mut output, detail["output_tokens"].as_u64());
            }
        }
        session.events.push(event);
    }
    let latency = session
        .finished_at
        .map(|end| (end - session.started_at).num_milliseconds().max(0) as u64);
    session.metadata = metadata(latency, input, output);
}

fn add_tokens(total: &mut Option<u64>, count: Option<u64>) {
    if let Some(count) = count {
        *total = Some(total.unwrap_or_default().saturating_add(count));
    }
}

fn metadata(latency: Option<u64>, input: Option<u64>, output: Option<u64>) -> Value {
    json!({ "latency_ms": latency, "input_tokens": input, "output_tokens": output })
}

fn markdown_block(out: &mut String, text: &str) {
    // Indent every line so captured markup or HTML displays as literal text.
    for line in text.split('\n') {
        for line in line.trim_end_matches('\r').split('\r') {
            writeln!(out, "    {line}").unwrap();
        }
    }
    out.push('\n');
}

fn word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

fn credential_prefix(word: &str) -> bool {
    [
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "hf_",
        "xoxb-",
        "xoxp-",
    ]
    .iter()
    .any(|prefix| word.len() > prefix.len() && word.starts_with(prefix))
}

fn credential_value(bytes: &[u8], at: usize) -> (usize, usize) {
    let Some(&first) = bytes.get(at) else {
        return (at, at);
    };
    if matches!(first, b'\'' | b'"') {
        let mut end = at + 1;
        while end < bytes.len() && bytes[end] != first {
            if bytes[end] == b'\\' && end + 1 < bytes.len() {
                end += 1;
            }
            end += 1;
        }
        if end < bytes.len() {
            return (at + 1, end);
        }
        // No closing quote: mask one line, not the rest of the text. A key
        // block that was cut has many lines, so mask all of it.
        let from = skip_space(bytes, at + 1);
        if bytes[from..].starts_with(b"-----BEGIN") {
            return (from, bytes.len());
        }
        let to = bytes[from..]
            .iter()
            .position(|byte| matches!(byte, b'\n' | b'\r'))
            .map_or(bytes.len(), |len| from + len);
        return (from, to);
    }
    let len = bytes[at..]
        .iter()
        .position(|byte| {
            byte.is_ascii_whitespace()
                || matches!(
                    byte,
                    b'&' | b',' | b';' | b'"' | b'\'' | b')' | b'}' | b'<' | b'>'
                )
        })
        .unwrap_or(bytes.len() - at);
    (at, at + len)
}
