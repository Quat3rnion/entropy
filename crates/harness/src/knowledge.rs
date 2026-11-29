//! Durable project knowledge for trusted callers. Callers authorize project,
//! session, and reviewer identities before they use this store.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Params, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Mutex, MutexGuard},
    time::Duration,
};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeSource {
    Human,
    Agent,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Draft,
    Proposed,
    ChangesRequested,
    Approved,
    InProgress,
    Verified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    CommandOutput,
    Log,
    Diff,
    Screenshot,
    Commit,
    PullRequest,
    PlanReview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub body: String,
    pub source: KnowledgeSource,
    pub chat_ref: Option<String>,
    pub revision: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub id: String,
    pub project_id: String,
    pub text: String,
    pub done: bool,
    pub plan_id: Option<String>,
    pub dependencies: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub markdown: String,
    pub status: PlanStatus,
    pub reviewed_revision: Option<String>,
    pub reviewer: Option<String>,
    pub rationale: Option<String>,
    pub revision: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub project_id: String,
    pub owner_kind: String,
    pub owner_id: String,
    pub kind: ArtifactKind,
    pub reference: String,
    pub summary: String,
    pub revision: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub struct KnowledgeStore {
    db: Mutex<Connection>,
}

impl KnowledgeStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::init(Connection::open(path).map_err(message)?)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(message)?)
    }

    fn init(db: Connection) -> Result<Self, String> {
        db.busy_timeout(Duration::from_secs(5)).map_err(message)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS knowledge_objects (
                kind TEXT NOT NULL,
                id TEXT NOT NULL,
                project_id TEXT NOT NULL,
                payload TEXT NOT NULL CHECK (json_valid(payload)),
                PRIMARY KEY (kind, id)
             );
             CREATE INDEX IF NOT EXISTS knowledge_objects_project
                ON knowledge_objects (project_id, kind, id);
             CREATE TABLE IF NOT EXISTS knowledge_pins (
                session_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                id TEXT NOT NULL,
                PRIMARY KEY (session_id, kind, id)
             );",
        )
        .map_err(message)?;
        Ok(Self { db: Mutex::new(db) })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.db
            .lock()
            .map_err(|_| "knowledge store lock poisoned".into())
    }

    // Start the write transaction before reading any value used for validation.
    // This also protects writes made through independent store connections.
    fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T, String>) -> Result<T, String> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(message)?;
        let result = f(&tx)?;
        tx.commit().map_err(message)?;
        Ok(result)
    }

    /// Insert with no expected revision, or replace with the current revision.
    /// An empty input ID allocates a new one. Use the returned record for edits.
    pub fn upsert_note(
        &self,
        note: &Note,
        expected_revision: Option<&str>,
    ) -> Result<Note, String> {
        self.write(|db| {
            let mut note = note.clone();
            assign_id(&mut note.id);
            let previous: Option<Note> = object(db, "note", &note.id)?;
            match (previous, expected_revision) {
                (None, None) => {}
                (Some(old), Some(expected))
                    if old.project_id == note.project_id && old.revision == expected =>
                {
                    note.created_at = old.created_at;
                }
                _ => return Err("note revision conflict".into()),
            }
            note.revision = revision(&(&note.title, &note.body, &note.source, &note.chat_ref))?;
            note.updated_at = Utc::now();
            save(db, "note", &note.id, &note.project_id, &note)?;
            Ok(note)
        })
    }

    pub fn notes(&self, project: &str) -> Result<Vec<Note>, String> {
        let db = self.lock()?;
        list(&db, "note", project)
    }

    pub fn upsert_todo(&self, todo: &Todo) -> Result<Todo, String> {
        self.write(|db| {
            let mut todo = todo.clone();
            assign_id(&mut todo.id);
            if let Some(old) = object::<Todo>(db, "todo", &todo.id)? {
                if old.project_id != todo.project_id {
                    return Err("todo belongs to a different project".into());
                }
                if old.plan_id != todo.plan_id
                    && todo_list(db, &old.project_id, old.plan_id.as_deref())?
                        .iter()
                        .any(|item| item.dependencies.contains(&todo.id))
                {
                    return Err("cannot move a todo with dependents".into());
                }
                todo.created_at = old.created_at;
            }
            if let Some(plan_id) = &todo.plan_id {
                if !object::<Plan>(db, "plan", plan_id)?
                    .is_some_and(|plan| plan.project_id == todo.project_id)
                {
                    return Err("todo plan not found in this project".into());
                }
                if !todo.dependencies.is_empty() {
                    let todos = todo_list(db, &todo.project_id, Some(plan_id))?;
                    validate_dependencies(&todo, &todos)?;
                }
            } else if !todo.dependencies.is_empty() {
                return Err("standalone todos cannot have dependencies".into());
            }
            todo.updated_at = Utc::now();
            save(db, "todo", &todo.id, &todo.project_id, &todo)?;
            Ok(todo)
        })
    }

    /// With no plan filter, list both standalone and plan-linked todos.
    pub fn todos(&self, project: &str, plan_id: Option<&str>) -> Result<Vec<Todo>, String> {
        let db = self.lock()?;
        todo_list(&db, project, plan_id)
    }

    pub fn ready_todos(&self, project: &str, plan_id: &str) -> Result<Vec<Todo>, String> {
        let todos = self.todos(project, Some(plan_id))?;
        let done: HashSet<_> = todos
            .iter()
            .filter(|todo| todo.done)
            .map(|todo| todo.id.clone())
            .collect();
        Ok(todos
            .into_iter()
            .filter(|todo| !todo.done && todo.dependencies.iter().all(|id| done.contains(id)))
            .collect())
    }

    pub fn create_plan(&self, project: &str, title: &str, markdown: &str) -> Result<Plan, String> {
        let now = Utc::now();
        let plan = Plan {
            id: Uuid::new_v4().to_string(),
            project_id: project.into(),
            title: title.into(),
            markdown: markdown.into(),
            status: PlanStatus::Draft,
            reviewed_revision: None,
            reviewer: None,
            rationale: None,
            revision: revision(&(title, markdown))?,
            created_at: now,
            updated_at: now,
        };
        self.write(|db| {
            save(db, "plan", &plan.id, project, &plan)?;
            Ok(plan)
        })
    }

    pub fn plan(&self, id: &str) -> Result<Option<Plan>, String> {
        let db = self.lock()?;
        object(&db, "plan", id)
    }

    pub fn plans(&self, project: &str) -> Result<Vec<Plan>, String> {
        let db = self.lock()?;
        list(&db, "plan", project)
    }

    /// An edit invalidates any proposal or change request. Approved content is
    /// frozen, so an updated revision cannot inherit a prior approval.
    pub fn set_plan_markdown(
        &self,
        id: &str,
        markdown: &str,
        expected_revision: &str,
    ) -> Result<Plan, String> {
        self.write(|db| {
            let mut plan = require_plan(db, id)?;
            if plan.revision != expected_revision {
                return Err("plan revision conflict".into());
            }
            if plan.markdown == markdown {
                return Ok(plan);
            }
            if matches!(
                plan.status,
                PlanStatus::Approved | PlanStatus::InProgress | PlanStatus::Verified
            ) {
                return Err("approved plans cannot be edited".into());
            }
            plan.markdown = markdown.into();
            plan.revision = revision(&(&plan.title, markdown))?;
            plan.status = PlanStatus::Draft;
            clear_review(&mut plan);
            plan.updated_at = Utc::now();
            save(db, "plan", id, &plan.project_id, &plan)?;
            Ok(plan)
        })
    }

    pub fn set_plan_status(
        &self,
        id: &str,
        status: PlanStatus,
        reviewer: Option<&str>,
        reviewed_revision: Option<&str>,
        rationale: Option<&str>,
    ) -> Result<Plan, String> {
        use PlanStatus::*;

        self.write(|db| {
            let mut plan = require_plan(db, id)?;
            if reviewed_revision.is_some_and(|reviewed| reviewed != plan.revision) {
                return Err("plan review revision conflict".into());
            }
            let is_review = matches!(status, ChangesRequested | Approved);
            if is_review
                && (reviewed_revision.is_none() || !nonblank(reviewer) || !nonblank(rationale))
            {
                return Err(
                    "plan review requires the current revision, a reviewer, and a rationale".into(),
                );
            }
            let status_name = match status {
                Draft => "draft",
                Proposed => "proposed",
                ChangesRequested => "changes_requested",
                Approved => "approved",
                InProgress => "in_progress",
                Verified => "verified",
            };
            // The decision ID is deterministic, including action metadata.
            let digest = content_digest(&(
                "plan_review",
                id,
                &plan.revision,
                status_name,
                reviewer,
                rationale,
            ))?;
            let mut bytes = [0; 16];
            bytes.copy_from_slice(&digest[..16]);
            let decision_id = uuid::Builder::from_custom_bytes(bytes)
                .into_uuid()
                .to_string();
            let previous: Option<Artifact> = object(db, "artifact", &decision_id)?;
            let now = Utc::now();
            let mut summary = status_name.to_owned();
            if let Some(reviewer) = reviewer {
                summary.push_str(&format!("\nReviewer: {reviewer}"));
            }
            if let Some(rationale) = rationale {
                summary.push_str(&format!("\nRationale: {rationale}"));
            }
            let evidence = Artifact {
                id: decision_id,
                project_id: plan.project_id.clone(),
                owner_kind: "plan".into(),
                owner_id: id.into(),
                kind: ArtifactKind::PlanReview,
                reference: plan.revision.clone(),
                summary,
                revision: Some(plan.revision.clone()),
                created_at: previous
                    .as_ref()
                    .map_or(now, |artifact| artifact.created_at),
            };
            if previous
                .as_ref()
                .is_some_and(|artifact| artifact != &evidence)
            {
                return Err("plan review artifact already exists with different content".into());
            }
            if plan.status == status && previous.is_some() {
                return Ok(plan);
            }
            if !matches!(
                (&plan.status, &status),
                (Draft | ChangesRequested, Proposed)
                    | (Proposed, ChangesRequested | Approved)
                    | (Approved, InProgress)
                    | (InProgress, Verified)
            ) {
                return Err(format!(
                    "invalid plan transition: {:?} -> {status:?}",
                    plan.status
                ));
            }
            if matches!(status, InProgress | Verified)
                && plan.reviewed_revision.as_deref() != Some(plan.revision.as_str())
            {
                return Err("plan does not have approval for this revision".into());
            }
            if is_review {
                plan.reviewed_revision = reviewed_revision.map(str::to_owned);
                plan.reviewer = reviewer.map(str::to_owned);
                plan.rationale = rationale.map(str::to_owned);
            } else if status == Proposed {
                clear_review(&mut plan);
            }
            plan.status = status;
            plan.updated_at = now;
            if previous.is_none() {
                save(db, "artifact", &evidence.id, &plan.project_id, &evidence)?;
            }
            save(db, "plan", id, &plan.project_id, &plan)?;
            Ok(plan)
        })
    }

    pub fn upsert_artifact(&self, artifact: &Artifact) -> Result<Artifact, String> {
        self.write(|db| {
            let mut artifact = artifact.clone();
            assign_id(&mut artifact.id);
            record_artifact(db, &artifact)?;
            Ok(artifact)
        })
    }

    pub fn artifacts(
        &self,
        project: &str,
        owner_kind: &str,
        owner_id: &str,
    ) -> Result<Vec<Artifact>, String> {
        let db = self.lock()?;
        query(
            &db,
            "SELECT payload FROM knowledge_objects WHERE kind = 'artifact' AND project_id = ?1
             AND json_extract(payload, '$.owner_kind') = ?2
             AND json_extract(payload, '$.owner_id') = ?3
             ORDER BY json_extract(payload, '$.created_at'), id",
            params![project, owner_kind, owner_id],
        )
    }

    pub fn pin(&self, session_id: &str, kind: &str, id: &str) -> Result<(), String> {
        if [session_id, kind, id].iter().any(|v| v.trim().is_empty()) {
            return Err("pin requires a session, kind, and object ID".into());
        }
        self.lock()?
            .execute(
                "INSERT INTO knowledge_pins (session_id, kind, id) VALUES (?1, ?2, ?3)
                 ON CONFLICT (session_id, kind, id) DO NOTHING",
                params![session_id, kind, id],
            )
            .map_err(message)?;
        Ok(())
    }

    pub fn pinned(&self, session_id: &str) -> Result<Vec<(String, String)>, String> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare("SELECT kind, id FROM knowledge_pins WHERE session_id = ?1 ORDER BY kind, id")
            .map_err(message)?;
        let rows = stmt
            .query_map([session_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(message)?;
        rows.collect::<Result<_, _>>().map_err(message)
    }

    pub fn search(&self, project: &str, needle: &str) -> Result<serde_json::Value, String> {
        let mut db = self.lock()?;
        // A single read snapshot keeps results consistent across sections.
        let tx = db.transaction().map_err(message)?;
        let needle = needle.to_lowercase();
        let contains = |text: &str| text.to_lowercase().contains(&needle);
        let notes: Vec<_> = list::<Note>(&tx, "note", project)?
            .into_iter()
            .filter(|note| contains(&note.title) || contains(&note.body))
            .collect();
        let todos: Vec<_> = list::<Todo>(&tx, "todo", project)?
            .into_iter()
            .filter(|todo| contains(&todo.text))
            .collect();
        let plans: Vec<_> = list::<Plan>(&tx, "plan", project)?
            .into_iter()
            .filter(|plan| contains(&plan.title) || contains(&plan.markdown))
            .collect();
        Ok(serde_json::json!({ "notes": notes, "todos": todos, "plans": plans }))
    }
}

fn message(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn nonblank(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

fn assign_id(id: &mut String) {
    if id.is_empty() {
        *id = Uuid::new_v4().to_string();
    }
}

fn content_digest(content: &impl Serialize) -> Result<[u8; 32], String> {
    Ok(Sha256::digest(serde_json::to_vec(content).map_err(message)?).into())
}

fn revision(content: &impl Serialize) -> Result<String, String> {
    Ok(content_digest(content)?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn object<T: DeserializeOwned>(db: &Connection, kind: &str, id: &str) -> Result<Option<T>, String> {
    let payload = db
        .query_row(
            "SELECT payload FROM knowledge_objects WHERE kind = ?1 AND id = ?2",
            params![kind, id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(message)?;
    payload
        .map(|value| serde_json::from_str(&value).map_err(message))
        .transpose()
}

fn save(
    db: &Connection,
    kind: &str,
    id: &str,
    project: &str,
    value: &impl Serialize,
) -> Result<(), String> {
    let payload = serde_json::to_string(value).map_err(message)?;
    db.execute(
        "INSERT INTO knowledge_objects (kind, id, project_id, payload) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (kind, id) DO UPDATE SET payload = excluded.payload",
        params![kind, id, project, payload],
    )
    .map_err(message)?;
    Ok(())
}

fn query<T: DeserializeOwned>(
    db: &Connection,
    sql: &str,
    params: impl Params,
) -> Result<Vec<T>, String> {
    let mut stmt = db.prepare(sql).map_err(message)?;
    let rows = stmt
        .query_map(params, |row| row.get::<_, String>(0))
        .map_err(message)?;
    rows.map(|row| serde_json::from_str(&row.map_err(message)?).map_err(message))
        .collect()
}

fn list<T: DeserializeOwned>(db: &Connection, kind: &str, project: &str) -> Result<Vec<T>, String> {
    query(
        db,
        "SELECT payload FROM knowledge_objects WHERE kind = ?1 AND project_id = ?2
         ORDER BY json_extract(payload, '$.created_at'), id",
        params![kind, project],
    )
}

fn todo_list(db: &Connection, project: &str, plan_id: Option<&str>) -> Result<Vec<Todo>, String> {
    match plan_id {
        None => list(db, "todo", project),
        Some(id) => query(
            db,
            "SELECT payload FROM knowledge_objects WHERE kind = 'todo' AND project_id = ?1
             AND json_extract(payload, '$.plan_id') = ?2
             ORDER BY json_extract(payload, '$.created_at'), id",
            params![project, id],
        ),
    }
}

fn validate_dependencies(todo: &Todo, todos: &[Todo]) -> Result<(), String> {
    let by_id: HashMap<_, _> = todos.iter().map(|todo| (todo.id.as_str(), todo)).collect();
    let mut pending: Vec<_> = todo.dependencies.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    while let Some(id) = pending.pop() {
        if id == todo.id {
            return Err("todo dependency cycle".into());
        }
        if seen.insert(id) {
            let dependency = by_id
                .get(id)
                .ok_or("todo dependency not found in this plan")?;
            pending.extend(dependency.dependencies.iter().map(String::as_str));
        }
    }
    Ok(())
}

fn require_plan(db: &Connection, id: &str) -> Result<Plan, String> {
    object(db, "plan", id)?.ok_or_else(|| "plan not found".into())
}

fn clear_review(plan: &mut Plan) {
    plan.reviewed_revision = None;
    plan.reviewer = None;
    plan.rationale = None;
}

fn record_artifact(db: &Connection, artifact: &Artifact) -> Result<(), String> {
    match object::<Artifact>(db, "artifact", &artifact.id)? {
        Some(old) if old == *artifact => Ok(()),
        Some(_) => Err("artifact already exists with different content".into()),
        None => save(db, "artifact", &artifact.id, &artifact.project_id, artifact),
    }
}
