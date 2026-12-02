//! Per-card execution overrides. A card may only tighten the agent's
//! authority: pin a model/provider, narrow tools, or add project skills.
//! It cannot widen an allowlist or grant credentials the agent lacks.

use crate::agents::AgentDefinition;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;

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
    /// Bound on consecutive failed automatic runs before the card is
    /// force-blocked by the circuit breaker. Default 3.
    pub auto_max_attempts: u32,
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
    conn: Mutex<Connection>,
}

impl OverrideStore {
    pub fn open_in_memory() -> Result<Self, OverrideError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, OverrideError> {
        let conn = Connection::open(path).map_err(|e| OverrideError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS execution_overrides (
                 card_id TEXT PRIMARY KEY, model TEXT, provider TEXT,
                 skills TEXT NOT NULL, tool_allow TEXT, credential_scope TEXT,
                 revision INTEGER NOT NULL
             );",
        )
        .map_err(|e| OverrideError::Io(e.to_string()))?;
        // Older stores predate worktree execution.
        let _ = conn.execute(
            "ALTER TABLE execution_overrides ADD COLUMN worktree INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE execution_overrides ADD COLUMN base_branch TEXT",
            [],
        );
        // Older stores predate automatic runs.
        let _ = conn.execute(
            "ALTER TABLE execution_overrides ADD COLUMN auto_run INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE execution_overrides ADD COLUMN auto_max_attempts INTEGER NOT NULL DEFAULT 3",
            [],
        );
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('execution_overrides') WHERE name = 'plan_mode')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(|e| OverrideError::Io(e.to_string()))? {
            conn.execute("ALTER TABLE execution_overrides ADD COLUMN plan_mode INTEGER", [])
                .map_err(|e| OverrideError::Io(e.to_string()))?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, OverrideError> {
        self.conn
            .lock()
            .map_err(|e| OverrideError::Io(format!("lock: {e}")))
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
        conn.execute(
            "INSERT INTO execution_overrides (card_id, model, provider, skills, tool_allow, credential_scope, worktree, base_branch, auto_run, auto_max_attempts, revision, plan_mode)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(card_id) DO UPDATE SET model=excluded.model, provider=excluded.provider,
               skills=excluded.skills, tool_allow=excluded.tool_allow,
               credential_scope=excluded.credential_scope, worktree=excluded.worktree,
               base_branch=excluded.base_branch, auto_run=excluded.auto_run,
               auto_max_attempts=excluded.auto_max_attempts, revision=excluded.revision, plan_mode=excluded.plan_mode",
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
                saved.plan_mode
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
            "SELECT card_id, model, provider, skills, tool_allow, credential_scope, worktree, base_branch, auto_run, auto_max_attempts, revision, plan_mode
             FROM execution_overrides WHERE card_id = ?1",
            params![card_id],
            |row| {
                let skills: String = row.get(3)?;
                let tools: Option<String> = row.get(4)?;
                let revision: i64 = row.get(10)?;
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
                    revision: revision as u64,
                    plan_mode: row.get(11)?,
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
        if let Some(tools) = override_.tool_allow {
            effective.tool_allow = tools;
        }
        Ok(effective)
    }
}
