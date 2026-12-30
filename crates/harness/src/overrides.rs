//! Per-card execution overrides. A card may only tighten the agent's
//! authority: pin a model/provider, narrow tools, or add project skills.
//! It cannot widen an allowlist or grant credentials the agent lacks.

use crate::agents::AgentDefinition;
use crate::model_routing::PhaseTarget;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionOverride {
    pub card_id: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub skills: Vec<String>,
    pub tool_allow: Option<Vec<String>>,
    pub credential_scope: Option<String>,
    /// Run this card in an isolated git worktree. Default: off.
    pub worktree: bool,
    /// Run this card automatically when the controller sweeps. Default: off.
    pub auto_run: bool,
    /// None inherits the project plan mode.
    #[serde(default)]
    pub plan_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner_model: Option<PhaseTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_model: Option<PhaseTarget>,
    /// Bound on consecutive failed automatic runs before the card is
    /// force-blocked by the circuit breaker. Default 3.
    pub auto_max_attempts: u32,
    /// Model turns this card's run may use, overriding the project limit.
    /// None inherits the project `max_turns`. A verification-heavy card can
    /// raise its own budget without changing the project default for every
    /// other card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// None inherits the project mode. A finite turn override stays saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlimited_run_budget: Option<bool>,
    /// Base branch for the worktree. Empty means the checkout's HEAD.
    /// Default: main when it exists, else the current HEAD.
    pub base_branch: Option<String>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrideError {
    Widening(String),
    NotFound(String),
    Io(String),
}

impl fmt::Display for OverrideError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Widening(msg) => write!(f, "override would widen authority: {msg}"),
            Self::NotFound(id) => write!(f, "no execution override for {id}"),
            Self::Io(msg) => write!(f, "override error: {msg}"),
        }
    }
}
impl std::error::Error for OverrideError {}

#[derive(Debug)]
pub struct OverrideStore {
    db: crate::sqlite::SqliteDb,
}

impl OverrideStore {
    const SCHEMA: &'static str = "CREATE TABLE IF NOT EXISTS execution_overrides (
                 card_id TEXT PRIMARY KEY, model TEXT, provider TEXT,
                 skills TEXT NOT NULL, tool_allow TEXT, credential_scope TEXT,
                 revision INTEGER NOT NULL,
                 worktree INTEGER NOT NULL DEFAULT 0,
                 base_branch TEXT,
                 auto_run INTEGER NOT NULL DEFAULT 0,
                 auto_max_attempts INTEGER NOT NULL DEFAULT 3,
                 plan_mode INTEGER,
                 planner_model TEXT,
                 editor_model TEXT
             );";

    pub fn open_in_memory() -> Result<Self, OverrideError> {
        let db = crate::sqlite::SqliteDb::open_in_memory(Self::SCHEMA)
            .map_err(|e| OverrideError::Io(e.to_string()))?;
        Self::migrate(db)
    }

    pub fn open(path: &Path) -> Result<Self, OverrideError> {
        let db = crate::sqlite::SqliteDb::open(path, Self::SCHEMA)
            .map_err(|e| OverrideError::Io(e.to_string()))?;
        Self::migrate(db)
    }

    fn migrate(db: crate::sqlite::SqliteDb) -> Result<Self, OverrideError> {
        let conn = db.lock_err(OverrideError::Io)?;
        let existing = {
            let mut stmt = conn
                .prepare("SELECT name FROM pragma_table_info('execution_overrides')")
                .map_err(|e| OverrideError::Io(e.to_string()))?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| OverrideError::Io(e.to_string()))?;
            names
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| OverrideError::Io(e.to_string()))?
        };
        let columns = [
            ("worktree", "INTEGER NOT NULL DEFAULT 0"),
            ("base_branch", "TEXT"),
            ("auto_run", "INTEGER NOT NULL DEFAULT 0"),
            ("auto_max_attempts", "INTEGER NOT NULL DEFAULT 3"),
            ("plan_mode", "INTEGER"),
            ("planner_model", "TEXT"),
            ("editor_model", "TEXT"),
            ("max_turns", "INTEGER"),
            ("unlimited_run_budget", "INTEGER"),
        ];
        if columns
            .iter()
            .any(|(name, _)| !existing.iter().any(|column| column == name))
        {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| OverrideError::Io(e.to_string()))?;
            for (name, definition) in columns {
                if !existing.iter().any(|column| column == name) {
                    tx.execute(
                        &format!("ALTER TABLE execution_overrides ADD COLUMN {name} {definition}"),
                        [],
                    )
                    .map_err(|e| OverrideError::Io(e.to_string()))?;
                }
            }
            tx.commit().map_err(|e| OverrideError::Io(e.to_string()))?;
        }
        drop(conn);
        Ok(Self { db })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, OverrideError> {
        self.db.lock_err(OverrideError::Io)
    }

    /// Set an override. `expected` is the current revision, or 0 to create.
    /// `agent` supplies the baseline authority that may not be widened.
    pub fn set(
        &self,
        override_: &ExecutionOverride,
        expected: u64,
        agent: &AgentDefinition,
    ) -> Result<ExecutionOverride, OverrideError> {
        if let Some(tools) = &override_.tool_allow {
            if agent.tool_allow.is_empty() {
                return Err(OverrideError::Widening(
                    "agent has no tool allowlist to narrow".to_string(),
                ));
            }
            if tools.iter().any(|tool| !agent.tool_allow.contains(tool)) {
                return Err(OverrideError::Widening(
                    "card tool allowlist contains a tool the agent lacks".to_string(),
                ));
            }
        }
        if let Some(scope) = &override_.credential_scope {
            if scope.trim().is_empty() {
                return Err(OverrideError::Widening(
                    "empty credential scope".to_string(),
                ));
            }
        }
        if override_.worktree {
            if let Some(branch) = override_.base_branch.as_deref() {
                if branch.trim().is_empty()
                    || branch.starts_with('-')
                    || branch.chars().any(|c| {
                        c.is_whitespace()
                            || matches!(
                                c,
                                '~' | '^'
                                    | ':'
                                    | '?'
                                    | '*'
                                    | '['
                                    | '\\'
                                    | ';'
                                    | '&'
                                    | '|'
                                    | '$'
                                    | '`'
                            )
                    })
                {
                    return Err(OverrideError::Widening(format!(
                        "'{branch}' is not a valid base branch"
                    )));
                }
            }
        }
        let conn = self.lock()?;
        let current = Self::get_in(&conn, &override_.card_id)?;
        let actual = current.as_ref().map(|o| o.revision).unwrap_or(0);
        if actual != expected {
            return Err(OverrideError::Io(format!(
                "stale revision: expected {expected}, found {actual}"
            )));
        }
        let mut saved = override_.clone();
        saved.revision = actual + 1;
        let skills =
            serde_json::to_string(&saved.skills).map_err(|e| OverrideError::Io(e.to_string()))?;
        let tools = match &saved.tool_allow {
            Some(tools) => {
                Some(serde_json::to_string(tools).map_err(|e| OverrideError::Io(e.to_string()))?)
            }
            None => None,
        };
        let encode_target = |target: &Option<PhaseTarget>| {
            target
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| OverrideError::Io(e.to_string()))
        };
        conn.execute(
            "INSERT INTO execution_overrides (card_id, model, provider, skills, tool_allow, credential_scope, worktree, base_branch, auto_run, auto_max_attempts, revision, plan_mode, planner_model, editor_model, max_turns, unlimited_run_budget)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(card_id) DO UPDATE SET model=excluded.model, provider=excluded.provider,
               skills=excluded.skills, tool_allow=excluded.tool_allow,
               credential_scope=excluded.credential_scope, worktree=excluded.worktree,
               base_branch=excluded.base_branch, auto_run=excluded.auto_run,
               auto_max_attempts=excluded.auto_max_attempts, revision=excluded.revision, plan_mode=excluded.plan_mode,
               planner_model=excluded.planner_model, editor_model=excluded.editor_model, max_turns=excluded.max_turns, unlimited_run_budget=excluded.unlimited_run_budget",
            params![
                saved.card_id,
                saved.model,
                saved.provider,
                skills,
                tools,
                saved.credential_scope,
                saved.worktree as i64,
                saved.base_branch,
                saved.auto_run as i64,
                saved.auto_max_attempts as i64,
                saved.revision as i64,
                saved.plan_mode,
                encode_target(&saved.planner_model)?,
                encode_target(&saved.editor_model)?,
                saved.max_turns.map(|turns| turns as i64),
                saved.unlimited_run_budget,
            ],
        )
        .map_err(|e| OverrideError::Io(e.to_string()))?;
        Ok(saved)
    }

    fn get_in(
        conn: &Connection,
        card_id: &str,
    ) -> Result<Option<ExecutionOverride>, OverrideError> {
        conn.query_row(
            "SELECT card_id, model, provider, skills, tool_allow, credential_scope, worktree, base_branch, auto_run, auto_max_attempts, revision, plan_mode, planner_model, editor_model, max_turns, unlimited_run_budget
             FROM execution_overrides WHERE card_id = ?1",
            params![card_id],
            |row| {
                let skills: String = row.get(3)?;
                let tools: Option<String> = row.get(4)?;
                let revision: i64 = row.get(10)?;
                let target = |index| {
                    row.get::<_, Option<String>>(index)?
                        .map(|text| serde_json::from_str::<PhaseTarget>(&text))
                        .transpose()
                        .map_err(|_| rusqlite::Error::InvalidQuery)
                };
                Ok(ExecutionOverride {
                    card_id: row.get(0)?,
                    model: row.get(1)?,
                    provider: row.get(2)?,
                    skills: serde_json::from_str(&skills)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    tool_allow: tools
                        .map(|text| serde_json::from_str(&text))
                        .transpose()
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    credential_scope: row.get(5)?,
                    worktree: row.get::<_, i64>(6)? != 0,
                    base_branch: row.get(7)?,
                    auto_run: row.get::<_, i64>(8)? != 0,
                    auto_max_attempts: row.get::<_, i64>(9)? as u32,
                    max_turns: row.get::<_, Option<i64>>(14)?.map(|turns| turns as u32),
                    unlimited_run_budget: row.get(15)?,
                    revision: revision as u64,
                    plan_mode: row.get(11)?,
                    planner_model: target(12)?,
                    editor_model: target(13)?,
                })
            },
        )
        .optional()
        .map_err(|e| OverrideError::Io(e.to_string()))
    }

    pub fn get(&self, card_id: &str) -> Result<Option<ExecutionOverride>, OverrideError> {
        let conn = self.lock()?;
        Self::get_in(&conn, card_id)
    }

    /// Apply a card override to an agent definition. Only tightening is
    /// possible here because `set` already rejected widened tool sets.
    pub fn apply(
        &self,
        card_id: &str,
        agent: &AgentDefinition,
    ) -> Result<AgentDefinition, OverrideError> {
        let Some(override_) = self.get(card_id)? else {
            return Ok(agent.clone());
        };
        let mut effective = agent.clone();
        if let Some(model) = override_.model {
            effective.model = model;
        }
        if override_.planner_model.is_some() {
            effective.planner_model = override_.planner_model;
        }
        if override_.editor_model.is_some() {
            effective.editor_model = override_.editor_model;
        }
        if let Some(tools) = override_.tool_allow {
            effective.tool_allow = tools;
        }
        Ok(effective)
    }
}
