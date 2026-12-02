//! Bounded and boundless runs.
//!
//! Usage counts persist across controller restarts. Bounded runs pause at a
//! configured limit. Boundless runs have no hidden cap, stay cancellable, and
//! release capacity on a real blocker. Cost is exposed when known and
//! reported as unknown otherwise.

use crate::types::scratch_root;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub bounded: bool,
    pub max_duration_secs: Option<u64>,
    pub max_calls: Option<u32>,
    pub max_retries: Option<u32>,
}

impl Default for Budget {
    fn default() -> Self {
        Self::boundless()
    }
}

impl Budget {
    pub fn boundless() -> Self {
        Self {
            bounded: false,
            max_duration_secs: None,
            max_calls: None,
            max_retries: None,
        }
    }

    pub fn bounded(max_duration_secs: u64, max_calls: u32, max_retries: u32) -> Self {
        Self {
            bounded: true,
            max_duration_secs: Some(max_duration_secs),
            max_calls: Some(max_calls),
            max_retries: Some(max_retries),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub elapsed_secs: u64,
    pub calls: u32,
    pub retries: u32,
    pub cost: Option<f64>,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.elapsed_secs += other.elapsed_secs;
        self.calls += other.calls;
        self.retries += other.retries;
        self.cost = match (self.cost, other.cost) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
    }

    pub fn cost_report(&self) -> String {
        match self.cost {
            Some(cost) => format!("{cost:.4}"),
            None => "unknown".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunStatus {
    Active,
    Paused(String),
    Blocked(String),
    Canceled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetError {
    NotFound(String),
    Io(String),
    Corrupt(String),
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "no run for {id}"),
            Self::Io(msg) => write!(f, "budget error: {msg}"),
            Self::Corrupt(msg) => write!(f, "corrupt budget: {msg}"),
        }
    }
}
impl std::error::Error for BudgetError {}

#[derive(Debug)]
pub struct BudgetLedger {
    conn: Mutex<Connection>,
}

impl BudgetLedger {
    pub fn open_in_memory() -> Result<Self, BudgetError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn scratch(name: &str) -> std::path::PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("budget-{name}-{}.db", Uuid::new_v4()))
    }

    pub fn open(path: &Path) -> Result<Self, BudgetError> {
        let conn = Connection::open(path).map_err(|e| BudgetError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS runs (
                 card_id TEXT PRIMARY KEY, budget TEXT NOT NULL, usage TEXT NOT NULL,
                 blocker TEXT, canceled INTEGER NOT NULL DEFAULT 0
             );",
        )
        .map_err(|e| BudgetError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, BudgetError> {
        self.conn
            .lock()
            .map_err(|e| BudgetError::Io(format!("lock: {e}")))
    }

    pub fn set_budget(&self, card_id: &str, budget: &Budget) -> Result<(), BudgetError> {
        self.write_budget(card_id, budget, true)
    }

    pub(crate) fn initialize_budget(
        &self,
        card_id: &str,
        budget: &Budget,
    ) -> Result<(), BudgetError> {
        self.write_budget(card_id, budget, false)
    }

    fn write_budget(
        &self,
        card_id: &str,
        budget: &Budget,
        replace: bool,
    ) -> Result<(), BudgetError> {
        let conn = self.lock()?;
        let payload =
            serde_json::to_string(budget).map_err(|e| BudgetError::Corrupt(e.to_string()))?;
        let initial = serde_json::to_string(&Usage {
            cost: Some(0.0),
            ..Default::default()
        })
        .map_err(|e| BudgetError::Corrupt(e.to_string()))?;
        conn.execute(
            "INSERT INTO runs (card_id, budget, usage, canceled) VALUES (?1, ?2, ?3, 0)
             ON CONFLICT(card_id) DO UPDATE SET budget = excluded.budget WHERE ?4",
            params![card_id, payload, initial, replace],
        )
        .map_err(|e| BudgetError::Io(format!("set budget: {e}")))?;
        Ok(())
    }

    pub fn budget(&self, card_id: &str) -> Result<Budget, BudgetError> {
        let conn = self.lock()?;
        let payload: String = conn
            .query_row(
                "SELECT budget FROM runs WHERE card_id = ?1",
                params![card_id],
                |row| row.get(0),
            )
            .map_err(|_| BudgetError::NotFound(card_id.to_string()))?;
        serde_json::from_str(&payload).map_err(|e| BudgetError::Corrupt(e.to_string()))
    }

    /// Add usage that happened since the last observation.
    pub fn add_usage(&self, card_id: &str, delta: &Usage) -> Result<(), BudgetError> {
        let conn = self.lock()?;
        let payload: String = conn
            .query_row(
                "SELECT usage FROM runs WHERE card_id = ?1",
                params![card_id],
                |row| row.get(0),
            )
            .map_err(|_| BudgetError::NotFound(card_id.to_string()))?;
        let mut usage: Usage =
            serde_json::from_str(&payload).map_err(|e| BudgetError::Corrupt(e.to_string()))?;
        usage.add(delta);
        let updated =
            serde_json::to_string(&usage).map_err(|e| BudgetError::Corrupt(e.to_string()))?;
        conn.execute(
            "UPDATE runs SET usage = ?1 WHERE card_id = ?2",
            params![updated, card_id],
        )
        .map_err(|e| BudgetError::Io(format!("add usage: {e}")))?;
        Ok(())
    }

    pub fn usage(&self, card_id: &str) -> Result<Usage, BudgetError> {
        let conn = self.lock()?;
        let payload: String = conn
            .query_row(
                "SELECT usage FROM runs WHERE card_id = ?1",
                params![card_id],
                |row| row.get(0),
            )
            .map_err(|_| BudgetError::NotFound(card_id.to_string()))?;
        serde_json::from_str(&payload).map_err(|e| BudgetError::Corrupt(e.to_string()))
    }

    pub fn block(&self, card_id: &str, reason: &str) -> Result<(), BudgetError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET blocker = ?1 WHERE card_id = ?2",
            params![reason, card_id],
        )
        .map_err(|e| BudgetError::Io(format!("block: {e}")))?;
        Ok(())
    }

    pub fn unblock(&self, card_id: &str) -> Result<(), BudgetError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET blocker = NULL WHERE card_id = ?1",
            params![card_id],
        )
        .map_err(|e| BudgetError::Io(format!("unblock: {e}")))?;
        Ok(())
    }

    pub fn cancel(&self, card_id: &str) -> Result<(), BudgetError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE runs SET canceled = 1 WHERE card_id = ?1",
            params![card_id],
        )
        .map_err(|e| BudgetError::Io(format!("cancel: {e}")))?;
        Ok(())
    }

    /// Evaluate limits and operator actions. A boundless run has no cap.
    pub fn status(&self, card_id: &str) -> Result<RunStatus, BudgetError> {
        self.status_for(card_id, true)
    }

    fn status_for(&self, card_id: &str, check_retries: bool) -> Result<RunStatus, BudgetError> {
        let conn = self.lock()?;
        let (budget_json, usage_json, blocker, canceled): (String, String, Option<String>, i64) =
            conn.query_row(
                "SELECT budget, usage, blocker, canceled FROM runs WHERE card_id = ?1",
                params![card_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|_| BudgetError::NotFound(card_id.to_string()))?;
        let budget: Budget =
            serde_json::from_str(&budget_json).map_err(|e| BudgetError::Corrupt(e.to_string()))?;
        let usage: Usage =
            serde_json::from_str(&usage_json).map_err(|e| BudgetError::Corrupt(e.to_string()))?;
        if canceled != 0 {
            return Ok(RunStatus::Canceled);
        }
        if let Some(reason) = blocker {
            return Ok(RunStatus::Blocked(reason));
        }
        if budget.bounded {
            if let Some(max) = budget.max_calls {
                if usage.calls >= max {
                    return Ok(RunStatus::Paused(format!("max_calls {max} reached")));
                }
            }
            if let Some(max) = budget.max_retries.filter(|_| check_retries) {
                if usage.retries >= max {
                    return Ok(RunStatus::Paused(format!("max_retries {max} reached")));
                }
            }
            if let Some(max) = budget.max_duration_secs {
                if usage.elapsed_secs >= max {
                    return Ok(RunStatus::Paused(format!("max_duration {max}s reached")));
                }
            }
        }
        Ok(RunStatus::Active)
    }

    pub(crate) fn charge_model_call(&self, card_id: &str) -> Result<(), String> {
        self.allow_model_call(card_id)?;
        self.add_usage(
            card_id,
            &Usage {
                calls: 1,
                cost: Some(0.0),
                ..Usage::default()
            },
        )
        .map_err(|e| e.to_string())
    }

    pub(crate) fn allow_model_call(&self, card_id: &str) -> Result<(), String> {
        match self.status_for(card_id, false).map_err(|e| e.to_string())? {
            RunStatus::Active => Ok(()),
            RunStatus::Paused(reason) | RunStatus::Blocked(reason) => {
                Err(format!("Card budget: {reason}"))
            }
            RunStatus::Canceled => Err("Card budget has been canceled.".into()),
        }
    }
}
