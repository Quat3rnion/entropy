//! Per-agent tool policy and durable approval requests.

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, types::Type, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use std::time::Instant;
use uuid::Uuid;

const APPROVAL_COLUMNS: &str = "id, agent, tool, arguments_hash, state, created_at";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolPermission {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRule {
    pub pattern: String,
    pub permission: ToolPermission,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSet {
    pub default: ToolPermission,
    pub rules: Vec<ToolRule>,
}

impl PermissionSet {
    /// Exact names win over prefixes. The first rule wins ties.
    pub fn evaluate(&self, tool: &str) -> ToolPermission {
        let mut best_prefix = None;
        for rule in &self.rules {
            if let Some(prefix) = rule.pattern.strip_suffix('*') {
                if tool.starts_with(prefix) && best_prefix.is_none_or(|(len, _)| prefix.len() > len)
                {
                    best_prefix = Some((prefix.len(), rule.permission));
                }
            } else if rule.pattern == tool {
                return rule.permission;
            }
        }
        best_prefix.map_or(self.default, |(_, permission)| permission)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalState {
    Pending,
    Approved,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub agent: String,
    pub tool: String,
    pub arguments_hash: String,
    pub state: ApprovalState,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct PermissionStore {
    conn: Mutex<Connection>,
}

impl PermissionStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(db_error)?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(db_error)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS tool_permission_sets (
                agent TEXT PRIMARY KEY NOT NULL,
                policy_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS tool_approval_requests (
                id TEXT PRIMARY KEY NOT NULL,
                agent TEXT NOT NULL,
                tool TEXT NOT NULL,
                arguments_hash TEXT NOT NULL,
                state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'denied')),
                created_at TEXT NOT NULL,
                UNIQUE (agent, tool, arguments_hash)
            );
            CREATE INDEX IF NOT EXISTS tool_approvals_pending
            ON tool_approval_requests (created_at, id) WHERE state = 'pending';",
        )
        .map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    pub fn set(&self, agent: &str, set: &PermissionSet) -> Result<(), String> {
        let policy_json = serde_json::to_string(set).map_err(|error| error.to_string())?;
        self.lock()?
            .execute(
                "INSERT INTO tool_permission_sets (agent, policy_json) VALUES (?1, ?2)
                 ON CONFLICT(agent) DO UPDATE SET policy_json = excluded.policy_json",
                params![agent, policy_json],
            )
            .map_err(db_error)?;
        Ok(())
    }

    /// True when an operator saved a policy. Without one, `get` reports the
    /// built-in deny-all default, which a human must be able to tell apart.
    pub fn saved(&self, agent: &str) -> Result<bool, String> {
        let found: Option<i64> = self
            .lock()?
            .query_row(
                "SELECT 1 FROM tool_permission_sets WHERE agent = ?1",
                [agent],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        Ok(found.is_some())
    }

    pub fn get(&self, agent: &str) -> Result<PermissionSet, String> {
        let policy_json: Option<String> = self
            .lock()?
            .query_row(
                "SELECT policy_json FROM tool_permission_sets WHERE agent = ?1",
                [agent],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)?;
        match policy_json {
            Some(json) => serde_json::from_str(&json).map_err(|error| error.to_string()),
            None => Ok(PermissionSet {
                default: ToolPermission::Deny,
                rules: Vec::new(),
            }),
        }
    }

    /// Record a request once, even if another connection requests the same call.
    /// The caller must check the current policy before requesting approval.
    pub fn request(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
    ) -> Result<ApprovalRequest, String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO tool_approval_requests
             (id, agent, tool, arguments_hash, state, created_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5)
             ON CONFLICT(agent, tool, arguments_hash) DO NOTHING",
            params![
                Uuid::new_v4().to_string(),
                agent,
                tool,
                arguments_hash,
                Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
            ],
        )
        .map_err(db_error)?;
        conn.query_row(
            &format!(
                "SELECT {APPROVAL_COLUMNS} FROM tool_approval_requests
                 WHERE agent = ?1 AND tool = ?2 AND arguments_hash = ?3"
            ),
            params![agent, tool, arguments_hash],
            read_approval,
        )
        .map_err(db_error)
    }

    pub fn approve(&self, id: &str) -> Result<ApprovalRequest, String> {
        self.resolve(id, "approved")
    }

    pub fn deny(&self, id: &str) -> Result<ApprovalRequest, String> {
        self.resolve(id, "denied")
    }

    fn resolve(&self, id: &str, state: &str) -> Result<ApprovalRequest, String> {
        // Complete the write before returning the updated row.
        self.lock()?
            .query_one(
                &format!(
                    "UPDATE tool_approval_requests SET state = ?2
                     WHERE id = ?1 AND state = 'pending' RETURNING {APPROVAL_COLUMNS}"
                ),
                params![id, state],
                read_approval,
            )
            .optional()
            .map_err(db_error)?
            .ok_or_else(|| format!("approval request {id} does not exist or is already final"))
    }

    pub fn pending(&self, agent: Option<&str>) -> Result<Vec<ApprovalRequest>, String> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare(&format!(
                "SELECT {APPROVAL_COLUMNS} FROM tool_approval_requests
                 WHERE state = 'pending' AND (?1 IS NULL OR agent = ?1)
                 ORDER BY created_at, id"
            ))
            .map_err(db_error)?;
        let rows = statement
            .query_map([agent], read_approval)
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_error)
    }

    /// Block until a matching pending request reaches a final state or the
    /// deadline passes. Returns Some(true)/Some(false) for approved/denied,
    /// None if it is still pending at the deadline. Polls the SQLite store on
    /// a 250ms cadence; request volumes are tiny, so this is cheap.
    pub fn wait_for_decision(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
        deadline: Instant,
    ) -> Result<Option<bool>, String> {
        loop {
            let decision = self.decision(agent, tool, arguments_hash)?;
            if decision.is_some() || Instant::now() >= deadline {
                return Ok(decision);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    /// Return a cached decision for an exact call after the current policy returns `Ask`.
    pub fn decision(
        &self,
        agent: &str,
        tool: &str,
        arguments_hash: &str,
    ) -> Result<Option<bool>, String> {
        self.lock()?
            .query_row(
                "SELECT state = 'approved' FROM tool_approval_requests
                 WHERE agent = ?1 AND tool = ?2 AND arguments_hash = ?3
                   AND state != 'pending'",
                params![agent, tool, arguments_hash],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "permission store lock poisoned".into())
    }
}

fn read_approval(row: &Row<'_>) -> rusqlite::Result<ApprovalRequest> {
    let state = match row.get_ref(4)?.as_str()? {
        "pending" => ApprovalState::Pending,
        "approved" => ApprovalState::Approved,
        "denied" => ApprovalState::Denied,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                4,
                Type::Text,
                "invalid approval state".into(),
            ))
        }
    };
    let created_at = row.get_ref(5)?.as_str()?.parse().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(5, Type::Text, Box::new(error))
    })?;
    Ok(ApprovalRequest {
        id: row.get(0)?,
        agent: row.get(1)?,
        tool: row.get(2)?,
        arguments_hash: row.get(3)?,
        state,
        created_at,
    })
}

fn db_error(error: rusqlite::Error) -> String {
    error.to_string()
}
