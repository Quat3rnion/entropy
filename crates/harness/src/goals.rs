//! Standing goals use the schedule database so a goal and its schedule are
//! created and edited together. The board remains the source of card state.

mod heartbeat;

pub(crate) use heartbeat::{run, tool_schema as heartbeat_tool_schema};

use crate::board::BoardError;
use crate::controller::Controller;
use crate::scheduler::{Schedule, ScheduleKind, ScheduleStore, ScheduleTarget};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS goals (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS goals_by_project ON goals (project_id, id);
CREATE TABLE IF NOT EXISTS goal_heartbeats (
    id TEXT PRIMARY KEY,
    goal_id TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ok INTEGER,
    detail TEXT
);
CREATE INDEX IF NOT EXISTS goal_heartbeat_history ON goal_heartbeats (goal_id, started_at);";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Active,
    Completed,
    Abandoned,
}

#[derive(Serialize, Deserialize)]
struct Criterion {
    id: u32,
    text: String,
    checked: bool,
    evidence: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Note {
    id: String,
    at: DateTime<Utc>,
    author: String,
    source: String,
    text: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Goal {
    pub id: String,
    pub project_id: String,
    title: String,
    objective: String,
    owner: String,
    criteria: Vec<Criterion>,
    notes: Vec<Note>,
    status: Status,
    schedule_id: String,
    pub limit_usd: Option<f64>,
    /// Agent ownership is explicit, not inferred from a current card status.
    /// Operator links have no heartbeat card owner.
    pub links: BTreeMap<String, Option<String>>,
    revision: u64,
    criterion_seq: u32,
    next_action: Option<String>,
}

impl Goal {
    pub(crate) fn active(&self) -> bool {
        self.status == Status::Active
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    fn ensure_active(&self) -> Result<(), String> {
        self.active()
            .then_some(())
            .ok_or_else(|| "This goal is closed.".into())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    title: String,
    objective: String,
    owner: String,
    criteria: Vec<String>,
    kind: ScheduleKind,
    limit_usd: Option<f64>,
    #[serde(default)]
    card_ids: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Heartbeat {
    started_at: DateTime<Utc>,
    ok: Option<bool>,
    detail: Option<String>,
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA).map_err(error)
}

pub(crate) fn recover(store: &ScheduleStore) -> Result<(), String> {
    store.lock()?.execute(
        "UPDATE goal_heartbeats SET ok = 0, detail = 'Interrupted by a controller restart; effects were not replayed.'
         WHERE ok IS NULL", [],
    ).map_err(error)?;
    Ok(())
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn text(value: &str, field: &str, max: usize) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.len() > max {
        return Err(format!("{field} must contain 1 to {max} bytes of text."));
    }
    Ok(value.to_owned())
}

fn get(conn: &Connection, id: &str) -> Result<Option<Goal>, String> {
    conn.query_row("SELECT payload FROM goals WHERE id = ?1", [id], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .map_err(error)?
    .map(|row| serde_json::from_str(&row).map_err(error))
    .transpose()
}

fn required(conn: &Connection, id: &str) -> Result<Goal, String> {
    get(conn, id)?.ok_or_else(|| format!("No goal {id}."))
}

fn load(store: &ScheduleStore, id: &str) -> Result<Goal, String> {
    let conn = store.lock()?;
    required(&conn, id)
}

pub(crate) fn list(store: &ScheduleStore, project: &str) -> Result<Vec<Goal>, String> {
    let conn = store.lock()?;
    let mut stmt = conn
        .prepare("SELECT payload FROM goals WHERE project_id = ?1 ORDER BY rowid")
        .map_err(error)?;
    let rows = stmt
        .query_map([project], |r| r.get::<_, String>(0))
        .map_err(error)?;
    rows.map(|row| serde_json::from_str(&row.map_err(error)?).map_err(error))
        .collect()
}

pub(crate) fn has_active_owner(store: &ScheduleStore, name: &str) -> Result<bool, String> {
    store
        .lock()?
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM goals
             WHERE json_extract(payload, '$.status') = 'active'
               AND json_extract(payload, '$.owner') = ?1)",
            [name],
            |row| row.get(0),
        )
        .map_err(error)
}

fn save(conn: &Connection, goal: &Goal) -> Result<(), String> {
    let payload = serde_json::to_string(goal).map_err(error)?;
    conn.execute(
        "INSERT INTO goals (id, project_id, payload) VALUES (?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET payload = excluded.payload",
        params![goal.id, goal.project_id, payload],
    )
    .map_err(error)?;
    Ok(())
}

fn validate(c: &Controller, project: &str, input: &Input) -> Result<(), String> {
    c.board.project(project).map_err(error)?;
    text(&input.title, "Title", 240)?;
    text(&input.objective, "Objective", 16_384)?;
    crate::spending::valid(input.limit_usd)?;
    if matches!(input.kind, ScheduleKind::Interval { seconds: 0 }) {
        return Err("Heartbeat interval must be positive.".into());
    }
    if !(1..=50).contains(&input.criteria.len()) {
        return Err("Enter 1 to 50 success criteria.".into());
    }
    let mut criteria = std::collections::HashSet::new();
    for criterion in &input.criteria {
        if !criteria.insert(text(criterion, "Criterion", 2048)?) {
            return Err("Success criteria must be distinct.".into());
        }
    }
    if c.agents.resolve(&input.owner, project)?.is_none() {
        return Err("Select an agent registered in this project.".into());
    }
    for id in &input.card_ids {
        if c.board.card(id).map_err(error)?.project_id != project {
            return Err("Linked cards must belong to the goal's project.".into());
        }
    }
    Ok(())
}

fn configure(goal: &mut Goal, input: Input) {
    goal.title = input.title.trim().into();
    goal.objective = input.objective.trim().into();
    goal.owner = input.owner;
    goal.limit_usd = input.limit_usd;
    let mut previous = std::mem::take(&mut goal.criteria);
    let mut id = goal.criterion_seq;
    goal.criteria = input
        .criteria
        .into_iter()
        .map(|item| {
            let text = item.trim().to_owned();
            if let Some(index) = previous.iter().position(|row| row.text == text) {
                return previous.swap_remove(index);
            }
            id += 1;
            Criterion {
                id,
                text,
                checked: false,
                evidence: None,
            }
        })
        .collect();
    goal.criterion_seq = id;
    for card in input.card_ids {
        goal.links.entry(card).or_insert(None);
    }
    goal.revision += 1;
}

pub(crate) fn create(c: &Controller, project: &str, input: Input) -> Result<Value, String> {
    validate(c, project, &input)?;
    let id = format!("goal-{}", Uuid::new_v4());
    let mut goal = Goal {
        id: id.clone(),
        project_id: project.to_owned(),
        title: String::new(),
        objective: String::new(),
        owner: String::new(),
        criteria: vec![],
        notes: vec![],
        status: Status::Active,
        schedule_id: String::new(),
        limit_usd: None,
        links: BTreeMap::new(),
        revision: 0,
        criterion_seq: 0,
        next_action: None,
    };
    let kind = input.kind.clone();
    configure(&mut goal, input);
    c.agents.with_definition_bindings(|| {
        if c.agents.resolve(&goal.owner, project)?.is_none() {
            return Err("Select an agent registered in this project.".into());
        }
        let _guard = c.spend_gate.lock().map_err(error)?;
        let mut conn = c.schedules.lock()?;
        let tx = conn.transaction().map_err(error)?;
        let schedule = ScheduleStore::insert_target(
            &tx,
            &ScheduleTarget::Goal { id: id.clone() },
            "",
            project,
            kind,
            Utc::now(),
        )?;
        goal.schedule_id = schedule.id;
        save(&tx, &goal)?;
        tx.commit().map_err(error)
    })?;
    crate::spending::refresh_pauses(c, project)?;
    view(c, &goal)
}

pub(crate) fn edit(c: &Controller, id: &str, input: Input) -> Result<Value, String> {
    let project = load(&c.schedules, id)?.project_id;
    validate(c, &project, &input)?;
    let kind = input.kind.clone();
    c.agents.with_definition_bindings(|| {
        if c.agents.resolve(&input.owner, &project)?.is_none() {
            return Err("Select an agent registered in this project.".into());
        }
        update(c, id, |goal, tx| {
            goal.ensure_active()?;
            let schedule =
                ScheduleStore::get_in(tx, &goal.schedule_id)?.ok_or("Goal schedule is missing.")?;
            if schedule.kind != kind {
                ScheduleStore::set_kind_in(tx, &schedule.id, &kind, Utc::now())?;
            }
            configure(goal, input);
            Ok(())
        })
    })
}

fn update(
    c: &Controller,
    id: &str,
    change: impl FnOnce(&mut Goal, &Connection) -> Result<(), String>,
) -> Result<Value, String> {
    let goal = {
        let _guard = c.spend_gate.lock().map_err(error)?;
        let mut conn = c.schedules.lock()?;
        let tx = conn.transaction().map_err(error)?;
        let mut goal = required(&tx, id)?;
        change(&mut goal, &tx)?;
        save(&tx, &goal)?;
        tx.commit().map_err(error)?;
        goal
    };
    crate::spending::refresh_pauses(c, &goal.project_id)?;
    view(c, &goal)
}

pub(crate) fn operator(
    c: &Controller,
    id: &str,
    action: &str,
    body: &str,
    author: &str,
) -> Result<Value, String> {
    if action == "run" {
        let goal = load(&c.schedules, id)?;
        goal.ensure_active()?;
        return Ok(json!(c.run_schedule(&goal.schedule_id)?));
    }
    update(c, id, |goal, tx| {
        match action {
            "note" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    text: String,
                }
                let input: Input = serde_json::from_str(body).map_err(error)?;
                goal.notes.push(Note {
                    id: Uuid::new_v4().to_string(),
                    at: Utc::now(),
                    author: author.to_owned(),
                    source: "operator".into(),
                    text: text(&input.text, "Note", 8192)?,
                });
            }
            "pause" | "resume" | "complete" | "abandon" => {
                goal.ensure_active()?;
                goal.status = match action {
                    "complete" => Status::Completed,
                    "abandon" => Status::Abandoned,
                    _ => Status::Active,
                };
                goal.revision += 1;
                ScheduleStore::set_enabled_in(tx, &goal.schedule_id, action == "resume")?;
            }
            _ => return Err("Unknown goal action.".into()),
        }
        Ok(())
    })
}

pub(crate) fn detail(c: &Controller, id: &str) -> Result<Option<Value>, String> {
    let goal = {
        let conn = c.schedules.lock()?;
        get(&conn, id)?
    };
    goal.as_ref().map(|goal| view(c, goal)).transpose()
}

pub(crate) fn project_view(c: &Controller, project: &str) -> Result<Value, String> {
    c.board.project(project).map_err(error)?;
    let goals = list(&c.schedules, project)?;
    if goals.is_empty() {
        return Ok(json!([]));
    }
    let budget = crate::spending::goal_views(c, project)?;
    goals
        .iter()
        .map(|g| projection(c, g, &budget))
        .collect::<Result<Vec<_>, _>>()
        .map(|v| json!(v))
}

fn cards(c: &Controller, goal: &Goal) -> Result<Vec<Value>, String> {
    let mut cards = vec![];
    for (id, owner) in &goal.links {
        match c.board.card(id) {
            Ok(card) => {
                cards.push(json!({"id":id,"title":card.title,"status":card.status,"owner":owner}))
            }
            // An intent may link a card before its insertion commits.
            Err(BoardError::NotFound(_)) => continue,
            Err(e) => return Err(error(e)),
        }
    }
    Ok(cards)
}

fn view(c: &Controller, goal: &Goal) -> Result<Value, String> {
    projection(c, goal, &crate::spending::goal_views(c, &goal.project_id)?)
}

fn projection(
    c: &Controller,
    goal: &Goal,
    budget: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let (last, schedule) = {
        let conn = c.schedules.lock()?;
        let last = conn
            .query_row(
                "SELECT started_at, ok, detail FROM goal_heartbeats WHERE goal_id = ?1
             ORDER BY started_at DESC, rowid DESC LIMIT 1",
                [&goal.id],
                |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(error)?;
        let last = last
            .map(|(at, ok, detail)| -> Result<Heartbeat, String> {
                Ok(Heartbeat {
                    started_at: at.parse().map_err(error)?,
                    ok,
                    detail,
                })
            })
            .transpose()?;
        (last, ScheduleStore::get_in(&conn, &goal.schedule_id)?)
    };
    let funds = budget.get(&goal.id);
    Ok(json!({
        "id": goal.id, "project_id": goal.project_id, "title": goal.title,
        "objective": goal.objective, "owner":goal.owner, "criteria": goal.criteria,
        "notes": goal.notes, "status": goal.status, "limit_usd": goal.limit_usd,
        "cards": cards(c, goal)?, "schedule": schedule, "last_heartbeat": last,
        "next_action": goal.next_action, "spend": funds.map(|b| &b["spend"]),
        "budget_pause": funds.and_then(|b| b["paused"].as_str()),
    }))
}

pub(crate) fn heartbeat_goal(session: &str) -> Option<&str> {
    session
        .strip_prefix("heartbeat:")?
        .split_once(':')
        .map(|(id, _)| id)
}
