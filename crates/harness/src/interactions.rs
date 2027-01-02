//! Durable operator interactions. Never accept a credential as a normal answer.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Condvar, MutexGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/interactions.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Question,
    Render,
    Secret,
    /// A request to run one exact script as root. See `root_access`.
    Root,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Answered,
    Declined,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Interaction {
    pub id: String,
    pub kind: Kind,
    pub project_id: String,
    pub card_id: Option<String>,
    pub session_id: Option<String>,
    pub agent: String,
    pub payload: Value,
    pub state: State,
    pub answer: Option<Value>,
    pub summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub answered_at: Option<DateTime<Utc>>,
}

impl Interaction {
    /// A root request is named after its signed target, not a stored label.
    pub fn title(&self) -> std::borrow::Cow<'_, str> {
        if self.kind == Kind::Root {
            return format!("root on {}", crate::root_access::signed_host(&self.payload)).into();
        }
        title(self.kind, &self.payload).into()
    }

    pub fn block_reason(&self) -> String {
        if self.kind == Kind::Root {
            return format!("Waiting for you: {} ({})", self.title(), self.id);
        }
        format!("waiting for the operator: {} ({})", self.title(), self.id)
    }

    /// An approved root request whose one run is in progress.
    pub fn executing(&self) -> bool {
        self.kind == Kind::Root
            && self.state == State::Pending
            && self.answer.as_ref().is_some_and(|a| a["run"] == "running")
    }

    fn root_output(&self) -> String {
        let machine = crate::root_access::signed_host(&self.payload);
        let answer = self.answer.clone().unwrap_or_default();
        if self.state == State::Declined {
            let note = answer["note"]
                .as_str()
                .map(|note| format!(" Note: {note}"))
                .unwrap_or_default();
            return format!("The operator declined the root request for {machine}.{note}\nDo not try another way to do this as root. Report that this step was not done.");
        }
        let mut text = format!(
            "Root request for {machine}: {}.",
            match answer["run"].as_str() {
                Some("done") => "the script ran",
                Some("failed") => "the script did not run",
                _ => "the result is unknown",
            }
        );
        if let Some(message) = answer["message"].as_str() {
            text.push_str(&format!(" {message}"));
        }
        if let Some(code) = answer["exit_code"].as_i64() {
            text.push_str(&format!("\nExit code: {code}"));
        }
        if let Some(digest) = answer["digest"].as_str() {
            text.push_str(&format!("\nDigest: {digest}"));
        }
        for stream in ["stdout", "stderr"] {
            if let Some(output) = answer[stream].as_str().filter(|s| !s.is_empty()) {
                text.push_str(&format!("\n{stream}:\n{output}"));
            }
        }
        text
    }

    pub fn output(&self) -> String {
        if self.kind == Kind::Root {
            return self.root_output();
        }
        if self.state == State::Declined {
            return "the operator declined to answer".into();
        }
        match self.kind {
            Kind::Root => self.root_output(),
            Kind::Secret => format!(
                "secret stored as {}",
                self.answer
                    .as_ref()
                    .and_then(|a| a["name"].as_str())
                    .unwrap_or("")
            ),
            Kind::Render => json!({"answer": self.answer, "summary": self.summary}).to_string(),
            Kind::Question => {
                let Some(answer) = &self.answer else {
                    return String::new();
                };
                let mut result = String::new();
                if let (Some(questions), Some(answers)) = (
                    self.payload["questions"].as_array(),
                    answer["answers"].as_array(),
                ) {
                    for (question, value) in questions.iter().zip(answers) {
                        let prompt = question["question"].as_str().unwrap_or("");
                        let rendered = match value {
                            Value::Array(labels) => labels
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", "),
                            _ => value.as_str().unwrap_or("").to_string(),
                        };
                        result.push_str(&format!("{prompt} {rendered}\n"));
                    }
                }
                if let Some(note) = answer["note"].as_str() {
                    result.push_str(&format!("Note: {note}\n"));
                }
                result.trim_end().to_string()
            }
        }
    }
}

pub(crate) fn title(kind: Kind, payload: &Value) -> &str {
    match kind {
        Kind::Question => payload["questions"][0]["header"]
            .as_str()
            .unwrap_or("Question"),
        Kind::Render => payload["title"].as_str().unwrap_or("Render"),
        Kind::Secret => payload["label"].as_str().unwrap_or("Secret"),
        Kind::Root => payload["title"].as_str().unwrap_or("root"),
    }
}

#[derive(Debug, Default)]
pub struct Filter<'a> {
    pub project: Option<&'a str>,
    pub card: Option<&'a str>,
    pub session: Option<&'a str>,
    pub state: Option<State>,
}

pub(crate) type PrepareAnswer<'a> =
    Box<dyn FnOnce(&Interaction) -> Result<Option<Value>, String> + 'a>;

pub(crate) const WAIT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

crate::store_facade::store_facade! {
InteractionStore(InteractionStorage, SqliteInteractionStore) -> String;
    [field event_sink: Option<(std::sync::Arc<crate::event_memory::EventLog>, std::sync::Weak<crate::sessions::SessionRegistry>)>;]
    @storage [
        fn create(&self, kind: Kind, project: &str, card: Option<&str>, session: Option<&str>, agent: &str, payload: Value) -> Result<Interaction, String>;
        fn resolve(&self, id: &str, state: State, summary: Option<&str>, prepare: PrepareAnswer<'_>) -> Result<Interaction, String>;
    ]
    pub fn get(&self, id: &str) -> Result<Option<Interaction>, String>;
    pub fn list(&self, filter: Filter<'_>) -> Result<Vec<Interaction>, String>;
    pub(crate) fn wait_in_run(&self, id: &str, timeout: Duration, cancel: Option<&crate::subagents::Cancellation>, on_heartbeat: Option<&dyn Fn()>) -> Result<Interaction, String>;
    pub(crate) fn deferred_answers(&self, project: &str, card: Option<&str>, session: Option<&str>) -> Result<Vec<Interaction>, String>;
    pub(crate) fn mark_delivered(&self, items: &[Interaction]) -> Result<(), String>;
    pub(crate) fn defer(&self, id: &str) -> Result<(), String>;
}

#[derive(Debug)]
struct SqliteInteractionStore {
    db: crate::sqlite::SqliteDb,
    changed: Condvar,
}

const FIELDS: &str = "id,kind,project_id,card_id,session_id,agent,payload,state,answer,summary,created_at,answered_at";

fn encode_enum<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> rusqlite::Result<T> {
    serde_json::from_value(value).map_err(|_| rusqlite::Error::InvalidQuery)
}

fn row_value(row: &Row<'_>, column: usize) -> rusqlite::Result<Value> {
    serde_json::from_str(&row.get::<_, String>(column)?).map_err(|_| rusqlite::Error::InvalidQuery)
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<Interaction> {
    Ok(Interaction {
        id: row.get(0)?,
        kind: decode(Value::String(row.get(1)?))?,
        project_id: row.get(2)?,
        card_id: row.get(3)?,
        session_id: row.get(4)?,
        agent: row.get(5)?,
        payload: row_value(row, 6)?,
        state: decode(Value::String(row.get(7)?))?,
        answer: if row.get::<_, Option<String>>(8)?.is_some() {
            Some(row_value(row, 8)?)
        } else {
            None
        },
        summary: row.get(9)?,
        created_at: decode(Value::String(row.get(10)?))?,
        answered_at: row
            .get::<_, Option<String>>(11)?
            .map(|at| decode(Value::String(at)))
            .transpose()?,
    })
}

fn db_error(error: rusqlite::Error) -> String {
    error.to_string()
}

impl SqliteInteractionStore {
    fn open(path: &Path) -> Result<Self, String> {
        let db = crate::sqlite::SqliteDb::open(
            path,
            "CREATE TABLE IF NOT EXISTS interactions (
                 id TEXT PRIMARY KEY, kind TEXT NOT NULL, project_id TEXT NOT NULL,
                 card_id TEXT, session_id TEXT, agent TEXT NOT NULL, payload TEXT NOT NULL,
                 state TEXT NOT NULL, answer TEXT, summary TEXT, created_at TEXT NOT NULL,
                 answered_at TEXT, deferred INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS interactions_project ON interactions(project_id, state);
             CREATE INDEX IF NOT EXISTS interactions_card ON interactions(card_id);
             CREATE INDEX IF NOT EXISTS interactions_session ON interactions(session_id);",
        )
        .map_err(db_error)?;
        Ok(Self {
            db,
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.db.lock()
    }

    fn create(
        &self,
        kind: Kind,
        project: &str,
        card: Option<&str>,
        session: Option<&str>,
        agent: &str,
        payload: Value,
    ) -> Result<Interaction, String> {
        let display_only = kind == Kind::Render && payload["await"] == "none";
        let deferred = kind == Kind::Render && payload["await"] == "later";
        let at = Utc::now();
        let item = Interaction {
            id: format!("intr-{}", Uuid::new_v4()),
            kind,
            project_id: project.into(),
            card_id: card.map(str::to_string),
            session_id: session.map(str::to_string),
            agent: agent.into(),
            payload,
            state: if display_only {
                State::Answered
            } else {
                State::Pending
            },
            answer: None,
            summary: None,
            created_at: at,
            answered_at: display_only.then_some(at),
        };
        self.lock()?.execute(
            "INSERT INTO interactions
                (id,kind,project_id,card_id,session_id,agent,payload,state,created_at,answered_at,deferred)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![item.id, encode_enum(kind), project, card, session, agent,
                item.payload.to_string(), encode_enum(item.state), at.to_rfc3339(),
                item.answered_at.map(|at| at.to_rfc3339()), deferred],
        ).map_err(db_error)?;
        Ok(item)
    }

    fn get_in(conn: &Connection, id: &str) -> Result<Option<Interaction>, String> {
        conn.query_row(
            &format!("SELECT {FIELDS} FROM interactions WHERE id=?1"),
            [id],
            from_row,
        )
        .optional()
        .map_err(db_error)
    }

    fn get(&self, id: &str) -> Result<Option<Interaction>, String> {
        Self::get_in(&*self.lock()?, id)
    }

    fn list(&self, filter: Filter<'_>) -> Result<Vec<Interaction>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {FIELDS} FROM interactions
             WHERE (?1 IS NULL OR project_id=?1) AND (?2 IS NULL OR card_id=?2)
               AND (?3 IS NULL OR session_id=?3) AND (?4 IS NULL OR state=?4)
             ORDER BY created_at, id",
            ))
            .map_err(db_error)?;
        let rows = stmt
            .query_map(
                params![
                    filter.project,
                    filter.card,
                    filter.session,
                    filter.state.map(encode_enum)
                ],
                from_row,
            )
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    fn resolve(
        &self,
        id: &str,
        state: State,
        summary: Option<&str>,
        prepare: PrepareAnswer<'_>,
    ) -> Result<Interaction, String> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        let mut item = Self::get_in(&tx, id)?.ok_or("interaction not found")?;
        if item.state != State::Pending {
            return Err("interaction is not pending".into());
        }
        let answer = prepare(&item)?;
        let at = Utc::now();
        tx.execute(
            "UPDATE interactions SET state=?2, answer=?3, summary=?4, answered_at=?5
             WHERE id=?1 AND state='pending'",
            params![
                id,
                encode_enum(state),
                answer.as_ref().map(Value::to_string),
                summary,
                at.to_rfc3339()
            ],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        item.state = state;
        item.answer = answer;
        item.summary = summary.map(str::to_string);
        item.answered_at = Some(at);
        self.changed.notify_all();
        Ok(item)
    }

    fn wait_in_run(
        &self,
        id: &str,
        timeout: Duration,
        cancel: Option<&crate::subagents::Cancellation>,
        on_heartbeat: Option<&dyn Fn()>,
    ) -> Result<Interaction, String> {
        let mut started = Instant::now();
        let mut last_heartbeat = Instant::now();
        let mut conn = self.lock()?;
        loop {
            let item = Self::get_in(&conn, id)?.ok_or("interaction not found")?;
            if item.state != State::Pending {
                return Ok(item);
            }
            if let Some(heartbeat) = on_heartbeat {
                if last_heartbeat.elapsed() >= WAIT_HEARTBEAT_INTERVAL {
                    drop(conn);
                    heartbeat();
                    last_heartbeat = Instant::now();
                    conn = self.lock()?;
                    continue;
                }
            }
            // An approved script runs: its end, not this wait, decides. A stop
            // reaches the run through the root service.
            if item.executing() {
                started = Instant::now();
                let wait_for = if on_heartbeat.is_some() {
                    Duration::from_millis(100)
                        .min(WAIT_HEARTBEAT_INTERVAL.saturating_sub(last_heartbeat.elapsed()))
                } else {
                    Duration::from_millis(100)
                };
                if !wait_for.is_zero() {
                    (conn, _) = self
                        .changed
                        .wait_timeout(conn, wait_for)
                        .map_err(|e| e.to_string())?;
                }
                continue;
            }
            if let Some(reason) = cancel.and_then(|token| token.reason()) {
                conn.execute(
                    "UPDATE interactions SET state = 'expired' WHERE id = ?1 AND state = 'pending'",
                    [id],
                )
                .map_err(db_error)?;
                self.changed.notify_all();
                return Err(reason.into());
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                conn.execute("UPDATE interactions SET deferred=1 WHERE id=?1", [id])
                    .map_err(db_error)?;
                return Ok(item);
            }
            // Check periodically for a second controller opened on this DB.
            let interval = if cancel.is_some() {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(1)
            };
            let interval = if on_heartbeat.is_some() {
                interval.min(WAIT_HEARTBEAT_INTERVAL.saturating_sub(last_heartbeat.elapsed()))
            } else {
                interval
            };
            (conn, _) = self
                .changed
                .wait_timeout(conn, remaining.min(interval))
                .map_err(|e| e.to_string())?;
        }
    }

    fn deferred_answers(
        &self,
        project: &str,
        card: Option<&str>,
        session: Option<&str>,
    ) -> Result<Vec<Interaction>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {FIELDS} FROM interactions
             WHERE deferred AND state IN ('answered','declined') AND project_id=?1
               AND card_id IS ?2 AND (?2 IS NOT NULL OR session_id IS ?3)
             ORDER BY answered_at, id",
            ))
            .map_err(db_error)?;
        let rows = stmt
            .query_map(params![project, card, session], from_row)
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    fn mark_delivered(&self, items: &[Interaction]) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(db_error)?;
        for item in items {
            tx.execute("UPDATE interactions SET deferred=0 WHERE id=?1", [&item.id])
                .map_err(db_error)?;
        }
        tx.commit().map_err(db_error)
    }

    fn defer(&self, id: &str) -> Result<(), String> {
        self.lock()?
            .execute("UPDATE interactions SET deferred=1 WHERE id=?1", [id])
            .map_err(db_error)?;
        Ok(())
    }
}

impl InteractionStore {
    pub(crate) fn with_event_log(
        mut self,
        log: std::sync::Arc<crate::event_memory::EventLog>,
        sessions: &std::sync::Arc<crate::sessions::SessionRegistry>,
    ) -> Self {
        if log.enabled() {
            self.event_sink = Some((log, std::sync::Arc::downgrade(sessions)));
        }
        self
    }

    pub(crate) fn create(
        &self,
        kind: Kind,
        project: &str,
        card: Option<&str>,
        session: Option<&str>,
        agent: &str,
        payload: Value,
    ) -> Result<Interaction, String> {
        let item = self
            .storage
            .create(kind, project, card, session, agent, payload)?;
        if let Some((log, sessions)) = &self.event_sink {
            let persisted = session
                .and_then(|id| sessions.upgrade()?.get(id).ok().flatten())
                .filter(|s| s.project == project);
            let scope = persisted.as_ref().map_or(
                crate::event_memory::Scope {
                    project,
                    profile: "",
                    session: None,
                    card,
                },
                crate::event_memory::Scope::from,
            );
            log.record(
                scope, "interaction.request",
                json!({"id":item.id,"kind":item.kind,"payload": if kind == Kind::Secret { Value::Null } else { item.payload.clone() }}),
                Some(&format!("interaction:{}", item.id)),
            );
        }
        Ok(item)
    }

    /// `State::Pending` updates the answer of an open item.
    pub(crate) fn resolve(
        &self,
        id: &str,
        state: State,
        summary: Option<&str>,
        prepare: PrepareAnswer<'_>,
    ) -> Result<Interaction, String> {
        let item = self.storage.resolve(id, state, summary, prepare)?;
        if let Some((log, _)) = self.event_sink.as_ref().filter(|_| state != State::Pending) {
            // The event log keeps the exit code, not the output of a root script.
            let mut answer = item.answer.clone();
            if item.kind == Kind::Root {
                if let Some(answer) = answer.as_mut().and_then(Value::as_object_mut) {
                    answer.remove("stdout");
                    answer.remove("stderr");
                }
            }
            log.record_decision(
                &format!("interaction:{id}"),
                Some(&item.project_id),
                item.card_id.as_deref(),
                "interaction.decision",
                json!({"id":item.id,"kind":item.kind,"state":item.state,
                    "answer": if item.kind == Kind::Secret { None } else {answer},
                    "summary": if item.kind == Kind::Secret { None } else {item.summary.clone()},
                }),
            );
        }
        Ok(item)
    }

    pub fn answer(
        &self,
        id: &str,
        answer: Value,
        summary: Option<&str>,
    ) -> Result<Interaction, String> {
        self.resolve(
            id,
            State::Answered,
            summary,
            Box::new(|item| {
                if item.kind == Kind::Secret {
                    return Err("use the private secret endpoint for this interaction".into());
                }
                if item.kind == Kind::Root {
                    return Err("use the root request endpoint for this interaction".into());
                }
                if item.kind == Kind::Question {
                    validate_question_answer(&item.payload, &answer)?;
                }
                if answer.to_string().len() > 200_000
                    || summary.is_some_and(|text| text.len() > 2000)
                {
                    return Err("interaction answer or summary is too large".into());
                }
                Ok(Some(answer))
            }),
        )
    }

    pub fn decline(&self, id: &str) -> Result<Interaction, String> {
        self.resolve(
            id,
            State::Declined,
            None,
            Box::new(|item| {
                if item.kind == Kind::Root {
                    return Err("use the root request endpoint for this interaction".into());
                }
                Ok(None)
            }),
        )
    }

    pub(crate) fn secret(
        &self,
        id: &str,
        value: &str,
        secrets: &crate::secret_store::SecretStore,
    ) -> Result<Interaction, String> {
        self.resolve(
            id,
            State::Answered,
            None,
            Box::new(|item| {
                if item.kind != Kind::Secret {
                    return Err("the private secret endpoint requires a secret interaction".into());
                }
                let name = item.payload["save_as"].as_str().unwrap_or(&item.id);
                secrets.save_named(&item.project_id, name, value)?;
                Ok(Some(json!({"name": name})))
            }),
        )
    }

    /// Return the row on resolution or timeout. Defer a still-pending answer
    /// before unlocking, so it cannot fall between this run and the next.
    pub fn wait(&self, id: &str, timeout: Duration) -> Result<Interaction, String> {
        self.wait_in_run(id, timeout, None, None)
    }
}

/// What a card worker is told about a wait for the operator.
pub(crate) const WAIT_GUIDANCE: &str = "When you wait for a decision or an action of the operator, ask with the question tool: it holds the card until the answer. notify alone does not hold the card. Do not end with a blocker in prose. If you cannot use question, end with `BLOCKED: <the action the operator must do>`.";

/// A question for one action that the operator must do. The card waits for
/// the answer on the same path as a `question` call.
pub(crate) fn action_request(action: &str) -> Value {
    let header: String = action
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect();
    serde_json::json!({"questions":[{"question":action,"header":header,"options":[]}]})
}

pub(crate) fn operator_answers(items: &[Interaction]) -> String {
    let mut text = String::from("Operator answers:");
    for item in items {
        text.push_str(&format!("\n{}: {}", item.title(), item.output()));
    }
    text
}

fn validate_question_answer(payload: &Value, answer: &Value) -> Result<(), String> {
    let questions = payload["questions"].as_array().ok_or("missing questions")?;
    let answers = answer["answers"]
        .as_array()
        .filter(|answers| answers.len() == questions.len())
        .ok_or("answer must have one entry per question")?;
    if answer.get("note").is_some_and(|note| !note.is_string()) {
        return Err("question note must be text".into());
    }
    for (question, answer) in questions.iter().zip(answers) {
        if answer.as_str().is_some_and(|text| !text.trim().is_empty()) {
            continue;
        }
        let choices = answer
            .as_array()
            .filter(|choices| !choices.is_empty())
            .ok_or("each answer must be selected labels or free text")?;
        if choices.len() > 1 && question["multiple"] != true {
            return Err("this question accepts only one label".into());
        }
        let options = question["options"].as_array().ok_or("missing options")?;
        if choices.iter().any(|label| {
            !label.is_string() || !options.iter().any(|option| option["label"] == *label)
        }) {
            return Err("answer includes an unknown option label".into());
        }
    }
    Ok(())
}
