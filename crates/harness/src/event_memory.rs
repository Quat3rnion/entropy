//! The controller's redacted copy of committed work. It never drives work.

use crate::{board::Board, provider_config::ProviderStore, secret_store::SecretStore};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

mod derived;
mod read;
pub use read::View;

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "event_memory_describe"
            | "event_memory_search"
            | "event_memory_read"
            | "event_memory_query"
    )
}

const MASK: &str = "[redacted]";
const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
PRAGMA secure_delete=ON;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS log_events (
    ordinal INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL, profile TEXT NOT NULL, seq INTEGER NOT NULL,
    session TEXT, card TEXT, at TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL,
    scope_term TEXT GENERATED ALWAYS AS ('p' || hex(project) || 's' || hex(profile)),
    source TEXT UNIQUE,
    UNIQUE(project, profile, seq)
);
CREATE INDEX IF NOT EXISTS log_session ON log_events(project, profile, session, seq);
CREATE TABLE IF NOT EXISTS log_sequences (
    project TEXT NOT NULL, profile TEXT NOT NULL, seq INTEGER NOT NULL,
    PRIMARY KEY(project, profile)
);
CREATE TABLE IF NOT EXISTS log_cursors (stream TEXT PRIMARY KEY, seq INTEGER NOT NULL);
CREATE VIRTUAL TABLE IF NOT EXISTS log_fts USING fts5(
    scope_term, body, content='log_events', content_rowid='ordinal'
);
INSERT INTO log_fts(log_fts,rank) VALUES('secure-delete',1);
CREATE TRIGGER IF NOT EXISTS log_added AFTER INSERT ON log_events BEGIN
    INSERT INTO log_fts(rowid,scope_term,body) VALUES(new.ordinal,new.scope_term,new.body);
END;
CREATE TRIGGER IF NOT EXISTS log_removed AFTER DELETE ON log_events BEGIN
    INSERT INTO log_fts(log_fts,rowid,scope_term,body) VALUES('delete',old.ordinal,old.scope_term,old.body);
END;";

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    pub project: &'a str,
    pub profile: &'a str,
    pub session: Option<&'a str>,
    pub card: Option<&'a str>,
}

impl<'a> From<&'a crate::sessions::Session> for Scope<'a> {
    fn from(s: &'a crate::sessions::Session) -> Self {
        Self {
            project: &s.project,
            profile: &s.profile_id,
            session: Some(&s.id),
            card: s.card_id.as_deref(),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Event {
    seq: i64,
    session: Option<String>,
    card: Option<String>,
    at: String,
    kind: String,
    body: Value,
}

pub(crate) struct EventLog {
    path: PathBuf,
    board_path: PathBuf,
    recording: bool,
    db: Option<Mutex<Connection>>,
    error: Mutex<Option<&'static str>>,
    secrets: Arc<SecretStore>,
    providers: Arc<ProviderStore>,
}

impl std::fmt::Debug for EventLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventLog")
            .field("recording", &self.recording)
            .finish_non_exhaustive()
    }
}

impl EventLog {
    pub(crate) fn view(self: &Arc<Self>, project: &str, profile: &str) -> View {
        View::new(self.clone(), project, profile)
    }

    pub(crate) fn open(
        dir: &Path,
        board: &Board,
        enabled: bool,
        secrets: Arc<SecretStore>,
        providers: Arc<ProviderStore>,
    ) -> Self {
        let path = dir.join("event-memory.db");
        let mut log = Self {
            path,
            board_path: dir.join("board.db"),
            db: None,
            recording: enabled,
            error: Mutex::new(None),
            secrets,
            providers,
        };
        if !enabled && !log.has_history() {
            return log;
        }
        match log.open_writer(board) {
            Ok(db) => log.db = Some(Mutex::new(db)),
            Err(_) => log.degraded("Cannot open the event log for recording."),
        }
        log
    }

    fn open_writer(&self, board: &Board) -> Result<Connection, String> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        crate::owner_only::open_private(&self.path, &mut options).map_err(error)?;
        let db = Connection::open(&self.path).map_err(error)?;
        db.busy_timeout(Duration::from_secs(1)).map_err(error)?;
        db.execute_batch(SCHEMA).map_err(error)?;
        db.execute_batch(derived::SCHEMA).map_err(error)?;
        let head: i64 = board
            .conn_for_events()
            .map_err(error)?
            .query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))
            .map_err(error)?;
        db.execute(
            "INSERT INTO log_cursors(stream,seq) VALUES('board',?1)
             ON CONFLICT(stream) DO UPDATE SET seq=excluded.seq
             WHERE (SELECT seq FROM log_cursors WHERE stream='paused')=1",
            [head],
        )
        .map_err(error)?;
        db.execute(
            "INSERT INTO log_cursors(stream,seq) VALUES('paused',?1)
             ON CONFLICT(stream) DO UPDATE SET seq=excluded.seq",
            [!self.recording],
        )
        .map_err(error)?;
        Ok(db)
    }

    pub(crate) fn enabled(&self) -> bool {
        self.recording && self.db.is_some()
    }

    pub(crate) fn has_history(&self) -> bool {
        self.path.is_file()
    }

    pub(crate) fn health(&self) -> Value {
        let last = self.error.lock().ok().and_then(|error| *error);
        match (self.recording, last) {
            (false, _) => json!({"state":"off"}),
            (true, Some(error)) => json!({"state":"degraded", "error":error}),
            (true, None) => json!({"state":"on"}),
        }
    }

    pub(crate) fn degraded(&self, message: &'static str) {
        if let Ok(mut error) = self.error.lock() {
            *error = Some(message);
        }
    }

    fn writer(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.db
            .as_ref()
            .ok_or("Event log recording is not available.")?
            .lock()
            .map_err(error)
    }

    fn reader(&self) -> Result<Connection, String> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| "The event log is not available.")?;
        db.busy_timeout(Duration::from_millis(250)).map_err(error)?;
        Ok(db)
    }

    pub(crate) fn record(&self, scope: Scope<'_>, kind: &str, body: Value, source: Option<&str>) {
        self.record_batch(scope, [(kind, body, source)]);
    }

    pub(crate) fn record_batch<'a>(
        &self,
        scope: Scope<'_>,
        events: impl IntoIterator<Item = (&'a str, Value, Option<&'a str>)>,
    ) {
        if !self.enabled() {
            return;
        }
        let result = (|| {
            let redact = self.redactor()?;
            let at = chrono::Utc::now().to_rfc3339();
            let mut db = self.writer()?;
            let tx = db.transaction().map_err(error)?;
            for (kind, body, source) in events {
                append(&tx, scope, kind, &redact.value(body), source, &at)?;
            }
            tx.commit().map_err(error)
        })();
        if result.is_err() {
            self.degraded("A committed event could not be recorded safely.");
        }
    }

    /// Pull only committed rows, including writes on other connections. The
    /// cursor and copies commit together. A board row is never agent-visible.
    pub(crate) fn drain_board(&self) {
        if self.enabled() && self.copy_board().is_err() {
            self.degraded("The board event stream could not be recorded safely.");
        }
    }

    fn copy_board(&self) -> Result<(), String> {
        let mut writer = self.writer()?;
        let tx = writer.transaction().map_err(error)?;
        let cursor: i64 = tx
            .query_row(
                "SELECT seq FROM log_cursors WHERE stream='board'",
                [],
                |row| row.get(0),
            )
            .map_err(error)?;
        let board = Connection::open_with_flags(&self.board_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(error)?;
        board
            .busy_timeout(Duration::from_millis(250))
            .map_err(error)?;
        let mut query = board
            .prepare(
                "SELECT e.seq,e.at,e.card_id,e.kind,e.detail,
                    coalesce(c.project_id,p.id,'')
             FROM events e LEFT JOIN cards c ON c.id=e.card_id
             LEFT JOIN projects p ON p.id=e.card_id
             WHERE e.seq>?1 ORDER BY e.seq LIMIT 256",
            )
            .map_err(error)?;
        let mut rows = query.query([cursor]).map_err(error)?;
        let mut next = rows.next().map_err(error)?;
        if next.is_none() {
            return Ok(());
        }
        let mut head = cursor;
        let redact = self.redactor()?;
        while let Some(row) = next {
            head = row.get(0).map_err(error)?;
            let at: String = row.get(1).map_err(error)?;
            let card: String = row.get(2).map_err(error)?;
            let kind: String = row.get(3).map_err(error)?;
            let detail: String = row.get(4).map_err(error)?;
            let project: String = row.get(5).map_err(error)?;
            let scope = Scope {
                project: &project,
                profile: "",
                session: None,
                card: Some(&card),
            };
            let body = redact.value(parse_body(&detail));
            append(
                &tx,
                scope,
                &kind,
                &body,
                Some(&format!("board:{head}")),
                &at,
            )?;
            next = rows.next().map_err(error)?;
        }
        if head != cursor {
            tx.execute("UPDATE log_cursors SET seq=?1 WHERE stream='board'", [head])
                .map_err(error)?;
        }
        tx.commit().map_err(error)
    }

    fn redact(&self, value: Value) -> Result<Value, String> {
        Ok(self.redactor()?.value(value))
    }

    /// Check an exact operator preview without changing what it would show.
    pub(crate) fn preview_has_credentials(&self, value: &Value) -> Result<bool, String> {
        Ok(self.redact(value.clone())? != *value)
    }

    pub(crate) fn record_decision(
        &self,
        source: &str,
        project: Option<&str>,
        card: Option<&str>,
        kind: &str,
        body: Value,
    ) {
        if !self.enabled() {
            return;
        }
        let result = (|| {
            let body = self.redact(body)?;
            let mut db = self.writer()?;
            let tx = db.transaction().map_err(error)?;
            // A later profile switch must not relabel a decision. If the
            // request predates recording or was purged, keep it operator-only.
            type Attribution = (String, String, Option<String>, Option<String>);
            let stored: Option<Attribution> = tx
                .query_row(
                "SELECT project,profile,session,card FROM log_events WHERE source=?1 AND kind!='purged'",
                [source_key(source)],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(error)?;
            let scope = match &stored {
                Some((p, f, s, c)) => Scope {
                    project: p,
                    profile: f,
                    session: s.as_deref(),
                    card: c.as_deref(),
                },
                None => Scope {
                    project: project.unwrap_or_default(),
                    profile: "",
                    session: None,
                    card,
                },
            };
            let key = format!("{source}:{kind}");
            append(
                &tx,
                scope,
                kind,
                &body,
                Some(&key),
                &chrono::Utc::now().to_rfc3339(),
            )?;
            tx.commit().map_err(error)
        })();
        if result.is_err() {
            self.degraded("An approval decision could not be recorded safely.");
        }
    }

    /// Build a fresh redaction snapshot for one batch scope. Every batch
    /// reads current credentials, so a rotation through any store handle is
    /// visible at once; plaintext lives only for the batch. A failed build is
    /// never worked around: recording fails closed and stays degraded.
    fn redactor(&self) -> Result<Redactor, String> {
        use crate::provider_config::AuthSource;
        let mut values = self.secrets.redaction_values()?;
        for (id, auth) in self.providers.auth_sources().map_err(error)? {
            match auth {
                AuthSource::None => {}
                AuthSource::Env { var } => values.extend(std::env::var(var).ok()),
                AuthSource::File { path } => {
                    values.extend(std::fs::read_to_string(path).ok().map(|v| v.trim().into()));
                }
                AuthSource::Inline { secret } => values.push(self.secrets.decrypt(&secret)?),
                AuthSource::Antigravity { refresh_pair } => {
                    let pair = self.secrets.decrypt(&refresh_pair)?;
                    values.push(pair.split('|').next().unwrap_or(&pair).into());
                    values.push(pair);
                }
                AuthSource::OAuth { .. } => {
                    if let Some(tokens) = self.providers.oauth_tokens(&id).map_err(error)? {
                        values.push(tokens.access);
                        values.extend(tokens.refresh);
                    }
                }
            }
        }
        values.retain(|s| !s.is_empty());
        values.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        values.dedup();
        Ok(Redactor(values))
    }

    pub(crate) fn read(
        &self,
        project: &str,
        profile: &str,
        from: i64,
        to: i64,
        limit: u32,
    ) -> Result<Vec<Event>, String> {
        let db = self.reader()?;
        let mut query = db
            .prepare(
                "SELECT seq,session,card,at,kind,body FROM log_events
             WHERE project=?1 AND profile=?2 AND seq BETWEEN ?3 AND ?4
             ORDER BY seq LIMIT ?5",
            )
            .map_err(error)?;
        let rows = query
            .query_map(
                params![project, profile, from, to, limit.clamp(1, 100)],
                read_event,
            )
            .map_err(error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(error)
    }
}

fn append(
    tx: &Transaction<'_>,
    scope: Scope<'_>,
    kind: &str,
    body: &Value,
    source: Option<&str>,
    at: &str,
) -> Result<(), String> {
    let source = source.map(source_key);
    if let Some(key) = source.as_ref() {
        if tx
            .query_row(
                "SELECT 1 FROM log_events WHERE source=?1",
                [key],
                |_| Ok(()),
            )
            .optional()
            .map_err(error)?
            .is_some()
        {
            return Ok(());
        }
    }
    // The internal ordinal orders the shared log. Public sequence numbers
    // are local to a scope so gaps cannot disclose another run's writes.
    let seq: i64 = tx
        .query_row(
            "INSERT INTO log_sequences(project,profile,seq) VALUES(?1,?2,1)
         ON CONFLICT(project,profile) DO UPDATE SET seq=seq+1 RETURNING seq",
            params![scope.project, scope.profile],
            |r| r.get(0),
        )
        .map_err(error)?;
    tx.execute(
        "INSERT INTO log_events(project,profile,seq,session,card,at,kind,body,source)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            scope.project,
            scope.profile,
            seq,
            scope.session,
            scope.card,
            at,
            kind,
            body.to_string(),
            source
        ],
    )
    .map_err(error)?;
    if !scope.profile.is_empty()
        && scope.session.is_some()
        && matches!(kind, "session.ended" | "card_run.ended")
    {
        derived::queue(tx, scope, seq)?;
    }
    Ok(())
}

fn source_key(source: &str) -> String {
    crate::types::revision_of(source.as_bytes())
}

fn read_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
    let body: String = r.get(5)?;
    Ok(Event {
        seq: r.get(0)?,
        session: r.get(1)?,
        card: r.get(2)?,
        at: r.get(3)?,
        kind: r.get(4)?,
        body: parse_body(&body),
    })
}

pub(crate) fn parse_body(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

struct Redactor(Vec<String>);

impl Redactor {
    fn text(&self, raw: &str) -> String {
        // A key block can contain an unrecognized credential encoding.
        if raw.contains("-----BEGIN ") && raw.contains("PRIVATE KEY-----") {
            return MASK.into();
        }
        let mut safe = raw.to_owned();
        for value in &self.0 {
            safe = safe.replace(value, MASK);
            if let Ok(encoded) = serde_json::to_string(value) {
                let escaped = &encoded[1..encoded.len() - 1];
                if escaped != value {
                    safe = safe.replace(escaped, MASK);
                }
            }
        }
        scrub_credential_patterns(&safe)
    }

    fn value(&self, value: Value) -> Value {
        match value {
            Value::String(raw) => Value::String(self.text(&raw)),
            Value::Array(items) => Value::Array(items.into_iter().map(|v| self.value(v)).collect()),
            Value::Object(fields) => Value::Object(
                fields
                    .into_iter()
                    .map(|(key, val)| {
                        let val = if credential_field(&key) {
                            json!(MASK)
                        } else {
                            self.value(val)
                        };
                        (self.text(&key), val)
                    })
                    .collect(),
            ),
            value => value,
        }
    }
}

pub(crate) fn credential_field(key: &str) -> bool {
    static CREDENTIAL: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(
            r"(?i)(?:^|[_-])(?:token|password|passwd|secret|secret_env|api[_-]?key|authorization|cookie|credential|private[_-]?key)s?$"
        ).expect("constant credential pattern")
    });
    CREDENTIAL.is_match(key)
}

/// Scrub recognized credential patterns without inspecting an event store.
pub(crate) fn scrub_credential_patterns(raw: &str) -> String {
    if raw.contains("-----BEGIN ") && raw.contains("PRIVATE KEY-----") {
        return MASK.into();
    }
    static TOKEN: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(
            r"(?i)\b(?:gh[pousr]_|github_pat_|glpat-|xox[baprs]-|AKIA|eyJ)[a-z0-9._/+~-]{8,}",
        )
        .expect("constant token pattern")
    });
    static HEADER: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(
                r"(?im)\b(?:proxy-authorization|authorization|cookie|set-cookie|aws_secret_access_key|client_secret|private_key|passwd)\s*[:=]\s*[^\r\n]+",
            ).expect("constant credential header pattern")
    });
    static URL_USERINFO: std::sync::LazyLock<regex_lite::Regex> = std::sync::LazyLock::new(|| {
        regex_lite::Regex::new(r"(?i)(https?://)[^/\s@]+@")
            .expect("constant URL credential pattern")
    });
    let safe = URL_USERINFO.replace_all(raw, "$1[redacted]@");
    let safe = HEADER.replace_all(&safe, MASK);
    let safe = TOKEN.replace_all(&safe, MASK);
    crate::traces::TraceStore::redact(&safe)
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::derived::{FactEdit, FactInput};
    use super::*;
    use crate::{
        controller::Controller,
        sessions::{SessionRegistry, SessionStatus},
    };

    fn event_memory_fixture() -> (PathBuf, Board, Arc<EventLog>, Arc<SecretStore>) {
        let dir = Controller::scratch("event-log");
        std::fs::create_dir_all(&dir).unwrap();
        let board = Board::open(&dir.join("board.db")).unwrap();
        let secrets = Arc::new(SecretStore::open(&dir).unwrap());
        let providers = Arc::new(ProviderStore::open(&dir.join("providers.db")).unwrap());
        let log = Arc::new(EventLog::open(
            &dir,
            &board,
            true,
            secrets.clone(),
            providers,
        ));
        assert_eq!(log.health(), json!({"state":"on"}));
        (dir, board, log, secrets)
    }

    #[test]
    fn event_memory_records_committed_transcript_and_redacts_before_fts() {
        let (dir, board, log, secrets) = event_memory_fixture();
        let p = board.create_project("one").unwrap();
        secrets
            .save_named(&p.id, "fixture", "invisiblecanary")
            .unwrap();
        let registry = SessionRegistry::open(&dir.join("sessions.db"))
            .unwrap()
            .with_event_log(log.clone());
        let session = registry.create("a", &p.id, "goal").unwrap();
        registry
            .append_chat_user(&session.id, "skyrockets invisiblecanary", &[])
            .unwrap();
        registry
            .append(
                &session.id,
                "tool",
                &json!({
                    "name":"read", "arguments":{"password":"structuredcanary"},
                    "output":"Authorization: Bearer fulloftokens"
                })
                .to_string(),
            )
            .unwrap();
        registry
            .set_status(&session.id, SessionStatus::Completed)
            .unwrap();
        let events = log.read(&p.id, "general", 1, i64::MAX, 100).unwrap();
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            vec!["message", "tool.call", "tool.result", "session.ended"]
        );
        assert_eq!(events[0].body["text"], "skyrockets [redacted]");
        let db = log.reader().unwrap();
        for (term, expectation) in [
            ("skyrockets", 1),
            ("invisiblecanary", 0),
            ("structuredcanary", 0),
            ("fulloftokens", 0),
        ] {
            let count: i64 = db
                .query_row(
                    "SELECT count(*) FROM log_fts WHERE log_fts MATCH ?1",
                    [term],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, expectation, "{term}");
        }
    }

    #[test]
    fn event_memory_copies_committed_board_events_from_other_connections_once() {
        let (dir, board, log, _) = event_memory_fixture();
        let p = board.create_project("one").unwrap();
        let second = Board::open(&dir.join("board.db")).unwrap();
        second
            .create_card(&p.id, "external writer", "", 1, &[])
            .unwrap();
        log.drain_board();
        log.drain_board();
        let rows = log.read(&p.id, "", 1, i64::MAX, 100).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].body, "external writer");
        assert!(log
            .read(&p.id, "general", 1, i64::MAX, 100)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn event_memory_tools_use_only_the_run_scope_and_bound_sql() {
        let (_, board, log, _) = event_memory_fixture();
        let p = board.create_project("project one").unwrap();
        let other = board.create_project("project two").unwrap();
        let put = |project: &str, profile: &str, text: &str| {
            log.record(
                Scope {
                    project,
                    profile,
                    session: None,
                    card: None,
                },
                "message",
                json!({"text":text}),
                None,
            );
        };
        put(&p.id, "general", "searchme scopedgold");
        let view = log.view(&p.id, "general");
        let before = view.search("searchme", 100).unwrap();
        put(&other.id, "general", "searchme otherproject");
        put(&p.id, "other", "searchme otherprofile");
        put(&p.id, "general", "own second event");
        assert_eq!(before, view.search("searchme", 100).unwrap());
        assert!(before.to_string().contains("scopedgold"));
        assert_eq!(
            view.query("SELECT count(*), max(seq) FROM events").unwrap()["rows"],
            json!([[2, 2]])
        );
        assert_eq!(
            view.query("SELECT body FROM events LIMIT 100").unwrap()["rows"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        for sql in [
            "UPDATE events SET body='write'",
            "ATTACH ':memory:' AS x",
            "PRAGMA user_version=7",
            "SELECT readfile('/does-not-exist')",
            "SELECT load_extension('not-an-extension')",
            "SELECT * FROM log_events",
            "SELECT * FROM sqlite_master",
            "SELECT 1; SELECT 2",
            "SELECT randomblob(1000000000)",
        ] {
            assert!(view.query(sql).is_err(), "{sql}");
        }
        let lots = view
            .query("WITH RECURSIVE x(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM x) SELECT n FROM x")
            .unwrap();
        assert_eq!(lots["rows"].as_array().unwrap().len(), 100);
        assert_eq!(lots["truncated"], true);
        let start = std::time::Instant::now();
        let heavy = view.query(
            "WITH RECURSIVE x(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM x) SELECT max(n) FROM x",
        );
        assert!(heavy.is_err());
        // The query has no end of its own, so any limit proves that it was stopped.
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn event_memory_policy_advertises_and_dispatches_only_in_event_mode_even_in_plan() {
        use crate::{
            profiles::{MemoryMode, Profile, ProfileConfig},
            run_context::{RunContext, RunIdentity},
            tool_call_policy::{decide, visible_tools, Call, Decision, Dispatch},
            tools::{self, NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices},
            workspace::Workspace,
        };
        let (path, board, log, _) = event_memory_fixture();
        let p = board.create_project("p").unwrap();
        let profile = |mode| {
            Arc::new(Profile {
                id: "general".into(),
                project_id: p.id.clone(),
                archived: false,
                config: ProfileConfig {
                    memory_mode: mode,
                    ..Default::default()
                },
            })
        };
        let run = |mode| {
            RunContext::chat(
                RunIdentity {
                    project: Some(p.id.clone()),
                    profile: Some(profile(mode)),
                    ..Default::default()
                },
                None,
                true,
                &[],
                &[],
            )
        };
        let ctx = |mode| ToolContext {
            workspace: Arc::new(Workspace::new(path.clone())),
            root: path.clone(),
            card_id: String::new(),
            owner: String::new(),
            board: None,
            journal: None,
            services: ToolServices {
                project: Some(p.id.clone()),
                profile: Some(profile(mode)),
                event_memory: Some(log.view(&p.id, "general")),
                ..Default::default()
            },
        };
        let args = json!({});
        for mode in [MemoryMode::Classic, MemoryMode::EventLog] {
            let allowed = mode == MemoryMode::EventLog;
            let ctx = ctx(mode);
            let run = run(mode);
            let names = visible_tools(&run, tools::schemas(), None, true, true).unwrap();
            assert_eq!(
                names
                    .iter()
                    .filter(|s| is_tool(s["name"].as_str().unwrap()))
                    .count(),
                if allowed { 4 } else { 0 }
            );
            assert_eq!(
                matches!(
                    decide(
                        &run,
                        &ctx,
                        Call {
                            id: "call",
                            tool: "event_memory_describe",
                            args: &args
                        },
                        &Dispatch::Inline,
                        None
                    ),
                    Decision::Allow(_)
                ),
                allowed
            );
            assert_eq!(
                ToolRegistry::builtins()
                    .call(
                        "event_memory_describe",
                        &args,
                        &ctx,
                        &ToolEgress {
                            policy: NetworkPolicy::Offline
                        }
                    )
                    .is_ok(),
                allowed
            );
        }
    }

    #[test]
    fn event_memory_episode_uses_profile_summary_model_and_reports_unknown_price() {
        use crate::{
            model_routing::PhaseTarget,
            profiles::{MemoryMode, ProfileConfig},
            provider_config::{AuthSource, ProviderKind},
        };
        let dir = Controller::scratch("event-memory-summary");
        let c = Controller::open_event_memory_fixture(&dir, 1).unwrap();
        let p = c.board.create_project("p").unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut provider = c
            .providers
            .create(
                "fixture",
                ProviderKind::Local,
                "chat-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
            )
            .unwrap();
        provider.models.push("summary-model".into());
        c.providers.upsert(&provider).unwrap();
        let profile = c
            .save_profile(
                &p.id,
                None,
                ProfileConfig {
                    name: "summary".into(),
                    memory_mode: MemoryMode::EventLog,
                    summary_model: Some(PhaseTarget::Direct {
                        provider_id: provider.id.clone(),
                        model: "summary-model".into(),
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let session = c
            .sessions
            .create_profile("a", &p.id, "work", &profile.id)
            .unwrap();
        c.sessions
            .append_chat_user(&session.id, "Runbook heading is recovery-plan", &[])
            .unwrap();
        c.sessions
            .set_status(&session.id, SessionStatus::Completed)
            .unwrap();
        let mock = std::thread::spawn(move || {
            let mut request = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
                .expect("summary request");
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            assert_eq!(body["model"], "summary-model");
            assert!(body["messages"].to_string().contains("recovery-plan"));
            request.respond(tiny_http::Response::from_string(json!({
                "choices":[{"message":{"content":json!({
                    "summary":"Recorded runbook heading.","facts":[{"text":"Use recovery-plan for runbooks.","citations":[1]}]
                }).to_string()}}],
                "usage":{"prompt_tokens":10,"completion_tokens":10}
            }).to_string())).unwrap();
        });
        c.sweep_event_memory().unwrap();
        mock.join().unwrap();
        let view = c.event_log.view(&p.id, &profile.id);
        assert_eq!(view.episodes().unwrap()[0].cost, None);
        let facts = view.facts(false).unwrap();
        assert_eq!(facts[0].citations, vec![1]);
        assert_eq!(facts[0].status, "proposed");
        assert!(view.fact_context().unwrap().is_empty());
    }

    #[test]
    fn event_memory_invalidates_cited_facts_and_purges_all_physical_copies() {
        let (dir, board, log, _) = event_memory_fixture();
        let p = board.create_project("one").unwrap();
        let scope = Scope {
            project: &p.id,
            profile: "general",
            session: Some("chat"),
            card: None,
        };
        let view = log.view(&p.id, "general");
        log.record(
            scope,
            "message",
            json!({"role":"user","text":"Use purgemarkeralpha for previews"}),
            None,
        );
        let fact = view
            .create_fact(FactInput {
                text: "Use purgemarkeralpha for previews".into(),
                citations: vec![1],
            })
            .unwrap();
        view.edit_fact(
            &fact.id,
            FactEdit {
                text: None,
                citations: None,
                accept: true,
            },
        )
        .unwrap();
        assert!(view.fact_context().unwrap().contains("purgemarkeralpha"));
        log.record(
            scope,
            "message",
            json!({"role":"user","text":"Correction: use amber instead for previews"}),
            None,
        );
        log.record(scope, "session.ended", json!({"status":"completed"}), None);
        log.process_one(|e| {
            assert_eq!(e.from_seq, 1);
            assert_eq!(e.to_seq, 3);
            Ok(Some(derived::Completion {
                summary: "Preview preference was purgemarkeralpha, now amber.".into(),
                facts: vec![],
                contradictions: vec![derived::Contradiction {
                    id: fact.id.clone(),
                    seq: 2,
                }],
                cost: None,
                fact_sources: vec![1],
            }))
        })
        .unwrap();
        assert!(!view.fact_context().unwrap().contains("purgemarkeralpha"));
        assert_eq!(view.facts(false).unwrap()[0].status, "stale");
        assert_eq!(view.episodes().unwrap()[0].cost, None);
        assert!(view
            .search("purgemarkeralpha", 10)
            .unwrap()
            .to_string()
            .contains("episode"));
        view.purge(1).unwrap();
        assert!(view.facts(false).unwrap().is_empty());
        assert!(view.episodes().unwrap().is_empty());
        assert_eq!(
            view.search("purgemarkeralpha", 10).unwrap()["hits"],
            json!([])
        );
        assert_eq!(view.read(1, 1, 10).unwrap()["hits"][0]["kind"], "purged");
        for file in ["event-memory.db", "event-memory.db-wal"] {
            let bytes = std::fs::read(dir.join(file)).unwrap_or_default();
            assert!(
                !bytes
                    .windows(b"purgemarkeralpha".len())
                    .any(|p| p == b"purgemarkeralpha"),
                "{file}"
            );
        }
        let db = log.reader().unwrap();
        let shadows: i64 = db.query_row(
            "SELECT (SELECT count(*) FROM log_fts_data WHERE instr(block,CAST('purgemarkeralpha' AS BLOB))>0) +
                    (SELECT count(*) FROM episode_fts_data WHERE instr(block,CAST('purgemarkeralpha' AS BLOB))>0)",
            [], |r| r.get(0)
        ).unwrap();
        assert_eq!(shadows, 0);
    }
}

/// 6.12 (t_28791728): provider lookup and event redaction under a fixed
/// synthetic fixture. The measurement test prints timings for before/after
/// evidence; the regression tests guard rotation immediacy, fail-closed
/// behavior and explicit health. Fixtures are synthetic only: no network,
/// no production data.
#[cfg(test)]
mod t612 {
    use super::*;
    use crate::controller::Controller;
    use crate::provider_config::{AuthSource, ProviderKind};
    use std::time::Instant;

    const PROVIDERS: usize = 200;
    const INLINE_EVERY: usize = 2;
    const SECRETS: usize = 50;
    const BATCHES: usize = 60;

    struct Fixture {
        dir: PathBuf,
        log: Arc<EventLog>,
        secrets: Arc<SecretStore>,
        providers: Arc<ProviderStore>,
        ids: Vec<String>,
        inline_keys: Vec<String>,
        named_values: Vec<String>,
    }

    fn fixture() -> Fixture {
        let dir = Controller::scratch("t612-redaction");
        std::fs::create_dir_all(&dir).unwrap();
        let board = Board::open(&dir.join("board.db")).unwrap();
        let secrets = Arc::new(SecretStore::open(&dir).unwrap());
        let providers = Arc::new(
            ProviderStore::open(&dir.join("providers.db"))
                .unwrap()
                .with_secrets(secrets.clone()),
        );
        let mut ids = Vec::new();
        let mut inline_keys = Vec::new();
        for i in 0..PROVIDERS {
            let auth = if i % INLINE_EVERY == 0 {
                let key = format!("key-{i:04}-{}", "x".repeat(24));
                inline_keys.push(key.clone());
                AuthSource::Inline {
                    secret: secrets.encrypt(&key).unwrap(),
                }
            } else {
                AuthSource::None
            };
            let config = providers
                .create(
                    &format!("p{i:04}"),
                    ProviderKind::Local,
                    "model",
                    None,
                    auth,
                )
                .unwrap();
            ids.push(config.id);
        }
        let mut named_values = Vec::new();
        for i in 0..SECRETS {
            let value = format!("secret-{i:04}-{}", "y".repeat(24));
            named_values.push(value.clone());
            secrets
                .save_named(&format!("proj{i:03}"), "fixture", &value)
                .unwrap();
        }
        let log = Arc::new(EventLog::open(
            &dir,
            &board,
            true,
            secrets.clone(),
            providers.clone(),
        ));
        assert_eq!(log.health(), json!({"state": "on"}));
        Fixture {
            dir,
            log,
            secrets,
            providers,
            ids,
            inline_keys,
            named_values,
        }
    }

    fn scope() -> Scope<'static> {
        Scope {
            project: "p",
            profile: "general",
            session: None,
            card: None,
        }
    }

    #[test]
    fn t612_measure_provider_lookup_and_redaction() {
        let f = fixture();
        let start = Instant::now();
        let mut found = 0usize;
        for _ in 0..5 {
            for id in &f.ids {
                if f.providers.get(id).unwrap().is_some() {
                    found += 1;
                }
            }
        }
        let hits = start.elapsed();
        assert_eq!(found, PROVIDERS * 5);
        let start = Instant::now();
        for _ in 0..500 {
            assert!(f.providers.get("prv-missing").unwrap().is_none());
        }
        let misses = start.elapsed();
        let start = Instant::now();
        for _ in 0..BATCHES {
            drop(f.log.redactor().unwrap());
        }
        let builds = start.elapsed();
        let start = Instant::now();
        for i in 0..BATCHES {
            f.log.record(
                scope(),
                "message",
                json!({"text": format!("contains {} event {i}", f.inline_keys[0])}),
                None,
            );
        }
        let batches = start.elapsed();
        let events = f.log.read("p", "general", 1, i64::MAX, 100).unwrap();
        assert_eq!(events.len(), BATCHES);
        assert_eq!(
            events[0].body["text"], "contains [redacted] event 0",
            "the recorded event was not redacted"
        );
        assert_eq!(f.log.health(), json!({"state": "on"}));
        eprintln!(
            "MEASURE t612 providers={PROVIDERS} secrets={SECRETS} batches={BATCHES} \
             get_hits_1000={hits:?} get_misses_500={misses:?} \
             redactor_builds_60={builds:?} redact_batches={batches:?}"
        );
    }

    #[test]
    fn t612_rotated_credential_changes_redaction_immediately() {
        let f = fixture();
        let old = f.inline_keys[0].clone();
        f.log.record(
            scope(),
            "message",
            json!({"text": format!("leak {old}")}),
            None,
        );
        let mut config = f.providers.get(&f.ids[0]).unwrap().unwrap();
        let rotated = format!("rotated-key-two-{}", "z".repeat(24));
        config.auth = AuthSource::Inline {
            secret: f.secrets.encrypt(&rotated).unwrap(),
        };
        f.providers.upsert(&config).unwrap();
        f.log.record(
            scope(),
            "message",
            json!({"text": format!("leak {old} and {rotated}")}),
            None,
        );
        let events = f.log.read("p", "general", 1, i64::MAX, 100).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].body["text"], "leak [redacted]");
        // The rotated credential is redacted at once; the retired one is no
        // longer a secret, so it stays visible. A stale snapshot would fail
        // either half of this assertion.
        assert_eq!(
            events[1].body["text"],
            format!("leak {old} and [redacted]"),
            "rotation did not take effect immediately"
        );
        assert_eq!(f.log.health(), json!({"state": "on"}));
    }

    #[test]
    fn t612_rotation_through_a_second_store_handle_is_seen_at_once() {
        let f = fixture();
        let old = f.inline_keys[0].clone();
        f.log.record(
            scope(),
            "message",
            json!({"text": format!("leak {old}")}),
            None,
        );
        // Rotate through an independent pair of store handles on the same
        // files: a snapshot cached against the log's own handles could never
        // see this rotation.
        let secrets2 = Arc::new(SecretStore::open(&f.dir).unwrap());
        let providers2 = Arc::new(
            ProviderStore::open(&f.dir.join("providers.db"))
                .unwrap()
                .with_secrets(secrets2.clone()),
        );
        let mut config = providers2.get(&f.ids[0]).unwrap().unwrap();
        let rotated = format!("rotated-handle-two-{}", "z".repeat(24));
        config.auth = AuthSource::Inline {
            secret: secrets2.encrypt(&rotated).unwrap(),
        };
        providers2.upsert(&config).unwrap();
        f.log.record(
            scope(),
            "message",
            json!({"text": format!("leak {old} and {rotated}")}),
            None,
        );
        let events = f.log.read("p", "general", 1, i64::MAX, 100).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].body["text"], "leak [redacted]");
        assert_eq!(
            events[1].body["text"],
            format!("leak {old} and [redacted]"),
            "a rotation through another handle was not picked up"
        );
        assert_eq!(f.log.health(), json!({"state": "on"}));
    }

    #[test]
    fn t612_redaction_failure_is_fail_closed_and_visible() {
        let f = fixture();
        {
            let db = rusqlite::Connection::open(f.dir.join("secrets.db")).unwrap();
            db.execute("UPDATE secrets SET encrypted='not-json' WHERE rowid=1", [])
                .unwrap();
        }
        f.log.record(
            scope(),
            "message",
            json!({"text": format!("leak {}", f.named_values[0])}),
            None,
        );
        assert!(
            f.log
                .read("p", "general", 1, i64::MAX, 100)
                .unwrap()
                .is_empty(),
            "a failed redaction still stored the event"
        );
        let health = f.log.health();
        assert_eq!(health["state"], "degraded", "{health}");
    }

    #[test]
    fn t612_indexed_lookup_matches_row_semantics() {
        let f = fixture();
        let record = f.providers.get(&f.ids[7]).unwrap().expect("record gone");
        assert_eq!(record.id, f.ids[7]);
        assert!(f.providers.get("prv-missing").unwrap().is_none());
        f.providers.delete(&f.ids[7]).unwrap();
        assert!(f.providers.get(&f.ids[7]).unwrap().is_none());
        assert_eq!(f.providers.list().unwrap().len(), PROVIDERS - 1);
    }
}
