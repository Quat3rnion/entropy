//! Model assignment with ordered fallbacks.
//!
//! A route binds an agent to a primary provider/model and a list of fallbacks.
//! Resolution is capability-based: a target is usable only when its provider
//! is enabled and has a usable credential. No secret value is stored here.

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTarget {
    pub provider_id: String,
    pub model: String,
}

/// A scoped route or one explicit provider model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum PhaseTarget {
    Route { route: String },
    Direct { provider_id: String, model: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    Planner,
    Editor,
}

impl RunPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Editor => "editor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRoute {
    pub key: String,
    pub project_id: Option<String>,
    pub primary: ModelTarget,
    pub fallbacks: Vec<ModelTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingError {
    Invalid(String),
    NotFound(String),
    Io(String),
    Unavailable(String),
}

impl std::fmt::Display for RoutingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "invalid route: {msg}"),
            Self::NotFound(key) => write!(f, "no model route for {key}"),
            Self::Io(msg) => write!(f, "routing error: {msg}"),
            Self::Unavailable(msg) => write!(f, "no usable model: {msg}"),
        }
    }
}
impl std::error::Error for RoutingError {}

#[derive(Debug)]
pub struct ModelRouteStore {
    conn: Mutex<Connection>,
}

impl ModelRouteStore {
    pub fn open_in_memory() -> Result<Self, RoutingError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, RoutingError> {
        let conn = Connection::open(path).map_err(|e| RoutingError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS model_routes (
                 key TEXT PRIMARY KEY, project_id TEXT, primary_json TEXT NOT NULL,
                 fallbacks_json TEXT NOT NULL
             );",
        )
        .map_err(|e| RoutingError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, RoutingError> {
        self.conn
            .lock()
            .map_err(|e| RoutingError::Io(format!("lock: {e}")))
    }

    pub fn upsert(&self, route: &ModelRoute) -> Result<ModelRoute, RoutingError> {
        if route.key.trim().is_empty()
            || route.primary.provider_id.trim().is_empty()
            || route.primary.model.trim().is_empty()
        {
            return Err(RoutingError::Invalid(
                "key, provider and model are required".to_string(),
            ));
        }
        if route
            .fallbacks
            .iter()
            .any(|target| target.provider_id.trim().is_empty() || target.model.trim().is_empty())
        {
            return Err(RoutingError::Invalid("invalid fallback target".to_string()));
        }
        let conn = self.lock()?;
        let primary =
            serde_json::to_string(&route.primary).map_err(|e| RoutingError::Io(e.to_string()))?;
        let fallbacks =
            serde_json::to_string(&route.fallbacks).map_err(|e| RoutingError::Io(e.to_string()))?;
        conn.execute(
            "INSERT INTO model_routes (key, project_id, primary_json, fallbacks_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET project_id=excluded.project_id,
               primary_json=excluded.primary_json, fallbacks_json=excluded.fallbacks_json",
            params![route.key, route.project_id, primary, fallbacks],
        )
        .map_err(|e| RoutingError::Io(e.to_string()))?;
        Ok(route.clone())
    }

    fn parse(row: &rusqlite::Row<'_>) -> Result<ModelRoute, rusqlite::Error> {
        let primary: String = row.get(2)?;
        let fallbacks: String = row.get(3)?;
        Ok(ModelRoute {
            key: row.get(0)?,
            project_id: row.get(1)?,
            primary: serde_json::from_str(&primary).map_err(|_| rusqlite::Error::InvalidQuery)?,
            fallbacks: serde_json::from_str(&fallbacks)
                .map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub fn get(&self, key: &str) -> Result<Option<ModelRoute>, RoutingError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT key, project_id, primary_json, fallbacks_json FROM model_routes WHERE key = ?1",
            params![key],
            Self::parse,
        )
        .optional()
        .map_err(|e| RoutingError::Io(e.to_string()))
    }

    pub fn list(&self, project_id: Option<&str>) -> Result<Vec<ModelRoute>, RoutingError> {
        let conn = self.lock()?;
        let (sql, param): (&str, Option<&str>) = match project_id {
            Some(id) => (
                "SELECT key, project_id, primary_json, fallbacks_json FROM model_routes
                 WHERE project_id = ?1 ORDER BY key",
                Some(id),
            ),
            None => (
                "SELECT key, project_id, primary_json, fallbacks_json FROM model_routes ORDER BY key",
                None,
            ),
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| RoutingError::Io(e.to_string()))?;
        let rows = if let Some(id) = param {
            stmt.query_map(params![id], Self::parse)
        } else {
            stmt.query_map([], Self::parse)
        }
        .map_err(|e| RoutingError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| RoutingError::Io(e.to_string()))
    }

    pub fn delete(&self, key: &str) -> Result<(), RoutingError> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM model_routes WHERE key = ?1", params![key])
            .map_err(|e| RoutingError::Io(e.to_string()))?;
        Ok(())
    }

    /// Pick the first usable target in priority order. The caller supplies
    /// provider availability so this store never needs credential access.
    pub fn resolve<F>(&self, key: &str, mut usable: F) -> Result<ModelTarget, RoutingError>
    where
        F: FnMut(&ModelTarget) -> bool,
    {
        let route = self
            .get(key)?
            .ok_or_else(|| RoutingError::NotFound(key.to_string()))?;
        let mut tried = Vec::new();
        for target in std::iter::once(&route.primary).chain(route.fallbacks.iter()) {
            if usable(target) {
                return Ok(target.clone());
            }
            tried.push(format!("{}/{}", target.provider_id, target.model));
        }
        Err(RoutingError::Unavailable(format!(
            "all targets unavailable: {}",
            tried.join(", ")
        )))
    }
}

use rusqlite::OptionalExtension;
