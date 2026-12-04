use super::{error, EventLog};
use rusqlite::{
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
    params,
    types::ValueRef,
    Connection, MAIN_DB,
};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const ROWS: usize = 100;
const OUTPUT: usize = 128 * 1024;
const SNAPSHOT_ROWS: u32 = 4_000;
const SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
const TIME: Duration = Duration::from_millis(250);

/// Created only from trusted controller authority, never from tool arguments.
#[derive(Clone, Debug)]
pub struct View {
    pub(super) log: Arc<EventLog>,
    pub(super) project: String,
    pub(super) profile: String,
}

impl View {
    pub(super) fn new(log: Arc<EventLog>, project: &str, profile: &str) -> Self {
        Self {
            log,
            project: project.into(),
            profile: profile.into(),
        }
    }

    pub(crate) fn describe(&self) -> Value {
        json!({
            "recording":self.log.health(),
            "scope":"This run's project and profile.",
            "tables":{
                "events":["seq","session","card","at","kind","body"],
                "facts":["id","text","citations"],
                "episodes":["id","session","card","from_seq","to_seq","summary","cost"]
            },
            "limits":{"rows":ROWS,"sql_snapshot_events":SNAPSHOT_ROWS,"sql_snapshot_bytes":SNAPSHOT_BYTES,"time_ms":TIME.as_millis()},
            "search":"Search for a literal term or phrase. Results are ranked by recency within your scope.",
            "query":"Use one read-only SELECT. Results report whether output or the scoped snapshot is truncated. Search and read can reach older events."
        })
    }

    pub(crate) fn search(&self, query: &str, limit: u32) -> Result<Value, String> {
        let query = query.trim();
        if query.is_empty() || query.len() > 500 {
            return Err("Search needs 1 to 500 bytes.".into());
        }
        let mut db = self.log.reader()?;
        deadline(&mut db)?;
        let mut stmt = db
            .prepare(
                "SELECT e.seq AS seq,e.session,e.card,e.at,e.kind,snippet(log_fts,1,'[',']',' … ',24)
              FROM log_fts JOIN log_events e ON e.ordinal=log_fts.rowid
              WHERE log_fts MATCH ?1 AND e.project=?2 AND e.profile=?3 AND e.kind!='purged'
              UNION ALL
              SELECT e.from_seq,e.session,e.card,NULL,'episode',snippet(episode_fts,1,'[',']',' … ',24)
              FROM episode_fts JOIN log_episodes e ON e.rowid=episode_fts.rowid
              WHERE episode_fts MATCH ?5 AND e.project=?2 AND e.profile=?3
              ORDER BY seq DESC,kind LIMIT ?4",
            )
            .map_err(error)?;
        // Phrase syntax only. Do not expose global rank, global ordinals or
        // shadow tables. Snippet uses only the matching document's tokens.
        let term: String = db
            .query_row(
                "SELECT 'p'||hex(?1)||'s'||hex(?2)",
                params![self.project, self.profile],
                |r| r.get(0),
            )
            .map_err(error)?;
        let phrase = format!("\"{}\"", query.replace('"', "\"\""));
        let rows = stmt
            .query_map(
                params![
                    format!("scope_term:{term} AND body:{phrase}"),
                    self.project,
                    self.profile,
                    limit.clamp(1, ROWS as u32),
                    format!("scope_term:{term} AND summary:{phrase}")
                ],
                |r| {
                    Ok(json!({
                        "seq":r.get::<_,i64>(0)?,"session":r.get::<_,Option<String>>(1)?,
                        "card":r.get::<_,Option<String>>(2)?,"at":r.get::<_,Option<String>>(3)?,
                        "kind":r.get::<_,String>(4)?,"snippet":r.get::<_,String>(5)?
                    }))
                },
            )
            .map_err(error)?;
        bounded(rows.map(|r| r.map_err(error)))
    }

    pub(crate) fn read(&self, from: i64, to: i64, limit: u32) -> Result<Value, String> {
        if from < 1 || to < from {
            return Err("Select a valid sequence range.".into());
        }
        bounded(
            self.log
                .read(&self.project, &self.profile, from, to, limit)?
                .into_iter()
                .map(|event| serde_json::to_value(event).map_err(error)),
        )
    }

    pub(crate) fn recent(&self, to: i64, limit: u32) -> Result<Value, String> {
        let db = self.log.reader()?;
        let mut stmt = db
            .prepare(
                "SELECT seq,session,card,at,kind,body FROM log_events
             WHERE project=?1 AND profile=?2 AND seq<=?3 ORDER BY seq DESC LIMIT ?4",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map(
                params![self.project, self.profile, to, limit.clamp(1, 100)],
                super::read_event,
            )
            .map_err(error)?;
        bounded(rows.map(|r| serde_json::to_value(r.map_err(error)?).map_err(error)))
    }

    pub(crate) fn query(&self, sql: &str) -> Result<Value, String> {
        if sql.is_empty() || sql.len() > 4096 {
            return Err("Use one SELECT statement of at most 4096 bytes.".into());
        }
        let (mut db, snapshot_truncated) = self.snapshot()?;
        deadline(&mut db)?;
        for (limit, value) in [
            (Limit::SQLITE_LIMIT_LENGTH, OUTPUT as i32),
            (Limit::SQLITE_LIMIT_SQL_LENGTH, 4096),
            (Limit::SQLITE_LIMIT_COLUMN, 32),
            (Limit::SQLITE_LIMIT_EXPR_DEPTH, 32),
            (Limit::SQLITE_LIMIT_COMPOUND_SELECT, 16),
            (Limit::SQLITE_LIMIT_VDBE_OP, 10_000),
            (Limit::SQLITE_LIMIT_ATTACHED, 0),
            (Limit::SQLITE_LIMIT_WORKER_THREADS, 0),
        ] {
            db.set_limit(limit, value).map_err(error)?;
        }
        db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Select | AuthAction::Recursive => Authorization::Allow,
            AuthAction::Read {
                table_name: "events" | "facts" | "episodes",
                column_name,
            } if ctx.database_name == Some("main")
                // SQLite reports table-level reads (e.g. count(*)) with
                // no database name and an empty column.
                || (ctx.database_name.is_none() && column_name.is_empty()) =>
            {
                Authorization::Allow
            }
            AuthAction::Function { function_name }
                if matches!(
                    function_name,
                    "abs"
                        | "avg"
                        | "coalesce"
                        | "count"
                        | "date"
                        | "datetime"
                        | "group_concat"
                        | "ifnull"
                        | "instr"
                        | "json_extract"
                        | "json_type"
                        | "length"
                        | "like"
                        | "glob"
                        | "lower"
                        | "max"
                        | "min"
                        | "nullif"
                        | "replace"
                        | "round"
                        | "strftime"
                        | "substr"
                        | "substring"
                        | "sum"
                        | "total"
                        | "trim"
                        | "upper"
                ) =>
            {
                Authorization::Allow
            }
            _ => Authorization::Deny,
        }))
        .map_err(error)?;
        let mut stmt = db.prepare(sql).map_err(query_error)?;
        if !stmt.readonly() || stmt.column_count() == 0 {
            return Err("Only SELECT statements are allowed.".into());
        }
        let columns: Vec<_> = stmt.column_names().map(ToString::to_string).collect();
        let mut rows = stmt.query([]).map_err(query_error)?;
        let mut output = Vec::new();
        let mut bytes = 0;
        let mut truncated = false;
        while let Some(row) = rows.next().map_err(query_error)? {
            if output.len() == ROWS {
                truncated = true;
                break;
            }
            let result: Vec<Value> = (0..columns.len())
                .map(|i| {
                    Ok(match row.get_ref(i).map_err(query_error)? {
                        ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                        ValueRef::Integer(n) => json!(n),
                        ValueRef::Real(n) => json!(n),
                        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                    })
                })
                .collect::<Result<_, String>>()?;
            bytes += serde_json::to_vec(&result).map_err(error)?.len();
            if bytes > OUTPUT {
                truncated = true;
                break;
            }
            output.push(result);
        }
        Ok(
            json!({"columns":columns,"rows":output,"truncated":truncated,"snapshot_truncated":snapshot_truncated}),
        )
    }

    /// Do not authorize backing-table reads based on a view name: a CTE
    /// under user control can supply the same SQLite authorizer accessor.
    /// This database contains no other scopes, indexes, or internal ids.
    fn snapshot(&self) -> Result<(Connection, bool), String> {
        let mut src = self.log.reader()?;
        deadline(&mut src)?;
        let mut dst = Connection::open_in_memory().map_err(error)?;
        dst.execute_batch(
            "CREATE TABLE events(seq INTEGER PRIMARY KEY,session TEXT,card TEXT,at TEXT,kind TEXT,body TEXT);
             CREATE TABLE facts(id TEXT,text TEXT,citations TEXT);
             CREATE TABLE episodes(id TEXT,session TEXT,card TEXT,from_seq INTEGER,to_seq INTEGER,summary TEXT,cost REAL);"
        ).map_err(error)?;
        let mut stmt = src
            .prepare(
                "SELECT seq,session,card,at,kind,length(CAST(body AS BLOB)),body FROM log_events
             WHERE project=?1 AND profile=?2 ORDER BY seq DESC LIMIT ?3",
            )
            .map_err(error)?;
        let mut rows = stmt
            .query(params![self.project, self.profile, SNAPSHOT_ROWS + 1])
            .map_err(error)?;
        let tx = dst.transaction().map_err(error)?;
        let mut insert = tx
            .prepare("INSERT INTO events VALUES(?,?,?,?,?,?)")
            .map_err(error)?;
        let (mut bytes, mut count, mut truncated) = (0, 0, false);
        while let Some(row) = rows.next().map_err(query_error)? {
            bytes += row.get::<_, u32>(5).map_err(error)? as usize;
            if bytes > SNAPSHOT_BYTES || count >= SNAPSHOT_ROWS {
                truncated = true;
                break;
            }
            let values = [0, 1, 2, 3, 4, 6].map(|i| {
                row.get_ref(i)
                    .map(rusqlite::types::ToSqlOutput::Borrowed)
                    .map_err(error)
            });
            let values = values.into_iter().collect::<Result<Vec<_>, _>>()?;
            insert
                .execute(rusqlite::params_from_iter(values))
                .map_err(error)?;
            count += 1;
        }
        drop(insert);
        for fact in self.facts(true)? {
            tx.execute(
                "INSERT INTO facts VALUES(?1,?2,?3)",
                params![
                    fact.id,
                    fact.text,
                    serde_json::to_string(&fact.citations).map_err(error)?
                ],
            )
            .map_err(error)?;
        }
        for episode in self.episodes()? {
            tx.execute(
                "INSERT INTO episodes VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    episode.id,
                    episode.session,
                    episode.card,
                    episode.from_seq,
                    episode.to_seq,
                    episode.summary,
                    episode.cost
                ],
            )
            .map_err(error)?;
        }
        tx.commit().map_err(error)?;
        let data = dst.serialize(MAIN_DB).map_err(error)?;
        let mut ro = Connection::open_in_memory().map_err(error)?;
        ro.deserialize_read_exact(MAIN_DB, &data[..], data.len(), true)
            .map_err(error)?;
        ro.execute_batch(
            "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;",
        )
        .map_err(error)?;
        Ok((ro, truncated))
    }
}

fn deadline(db: &mut Connection) -> Result<(), String> {
    let passed = Instant::now() + TIME;
    db.progress_handler(1000, Some(move || Instant::now() >= passed))
        .map_err(error)
}

fn query_error(err: rusqlite::Error) -> String {
    if err.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
        "Memory query exceeded its time limit.".into()
    } else {
        "Memory query rejected. Use one read-only SELECT on a described table and supported SQL functions.".into()
    }
}

fn bounded(rows: impl Iterator<Item = Result<Value, String>>) -> Result<Value, String> {
    let mut hits = Vec::new();
    let mut bytes = 0;
    let mut truncated = false;
    for row in rows {
        let row = row?;
        bytes += serde_json::to_vec(&row).map_err(error)?.len();
        if bytes > OUTPUT {
            truncated = true;
            break;
        }
        hits.push(row);
    }
    Ok(json!({"hits":hits,"truncated":truncated}))
}
