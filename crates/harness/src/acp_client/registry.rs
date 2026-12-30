use super::*;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpAgentRecord {
    /// Unique registration name. Also the permission-store agent key.
    pub name: String,
    /// Program spawned under the sandbox.
    pub command: String,
    /// Arguments passed to `command`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variable names delivered to the agent, by name only.
    #[serde(default)]
    pub env_names: Vec<String>,
}

impl AcpAgentRecord {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty()
            || self.name.len() > 96
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(
                "Use letters, digits, hyphens or underscores for the ACP registration name.".into(),
            );
        }
        if self.command.trim().is_empty() {
            return Err(format!("ACP agent record '{}' has no command", self.name));
        }
        for name in &self.env_names {
            if name.is_empty()
                || crate::sandbox::reserved_env(name)
                || name.starts_with("ENTROPY_")
                || name.starts_with("OPENCODE_SERVER_")
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err("Invalid or reserved ACP environment name.".into());
            }
        }
        Ok(())
    }
}

/// SQLite-backed registry of external ACP agent records, keyed by name.
#[derive(Debug)]
pub struct AcpAgentRegistry {
    conn: std::sync::Mutex<rusqlite::Connection>,
}

impl AcpAgentRegistry {
    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = rusqlite::Connection::open(path)
            .map_err(|err| format!("open {}: {err}", path.display()))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS acp_agents (
                 name TEXT PRIMARY KEY,
                 record_json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS acp_sessions (
                 local TEXT PRIMARY KEY, binding TEXT NOT NULL, remote TEXT NOT NULL
             )",
        )
        .map_err(|err| err.to_string())?;
        Ok(Self {
            conn: std::sync::Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    /// Register or replace a record. The record is stored as given; only the
    /// environment variable names are kept.
    pub fn put(&self, record: &AcpAgentRecord) -> Result<(), String> {
        record.validate()?;
        let record_json = serde_json::to_string(record).map_err(|err| err.to_string())?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO acp_agents (name, record_json) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET record_json = excluded.record_json",
            rusqlite::params![record.name, record_json],
        )
        .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<Option<AcpAgentRecord>, String> {
        let conn = self.lock()?;
        let stored: Option<String> = conn
            .query_row(
                "SELECT record_json FROM acp_agents WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| err.to_string())?;
        stored
            .map(|json| serde_json::from_str(&json).map_err(|err| err.to_string()))
            .transpose()
    }

    pub fn list(&self) -> Result<Vec<AcpAgentRecord>, String> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare("SELECT record_json FROM acp_agents ORDER BY name")
            .map_err(|err| err.to_string())?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|err| err.to_string())?;
        let mut records = Vec::new();
        for row in rows {
            let json = row.map_err(|err| err.to_string())?;
            records.push(serde_json::from_str(&json).map_err(|err| err.to_string())?);
        }
        Ok(records)
    }

    pub fn remove(&self, name: &str) -> Result<bool, String> {
        let conn = self.lock()?;
        let removed = conn
            .execute("DELETE FROM acp_agents WHERE name = ?1", [name])
            .map_err(|err| err.to_string())?;
        Ok(removed > 0)
    }

    pub(super) fn remote(&self, local: &str, binding: &str) -> Result<String, String> {
        self.lock()?
            .query_row(
                "SELECT remote FROM acp_sessions WHERE local=?1 AND binding=?2",
                [local, binding],
                |r| r.get(0),
            )
            .map_err(|_| {
                "This session cannot be loaded with the selected registration and checkout.".into()
            })
    }

    pub(super) fn bind(&self, local: &str, binding: &str, remote: &str) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO acp_sessions(local,binding,remote) VALUES (?1,?2,?3)",
                [local, binding, remote],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub(super) fn lock(&self) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "ACP agent registry lock poisoned".to_string())
    }
}

/// Explicit per-phase timeouts for one outbound turn. There are no implicit
/// waits: every phase below is bounded by one of these values.
#[derive(Debug, Clone)]
pub struct AcpTimeouts {
    /// `initialize` and `session/new` must complete within this.
    pub initialize: Duration,
    /// The whole `session/prompt` turn must complete within this. Card runs
    /// and chat turns derive it from their time budget (`turn_limits`). Keep the
    /// approval timeout below this so a pending approval cannot outlive the
    /// turn it belongs to.
    pub prompt: Duration,
    /// An operator approval request must be decided within this; a decision
    /// that does not arrive fails closed (deny).
    pub approval: Duration,
}

impl Default for AcpTimeouts {
    fn default() -> Self {
        Self {
            initialize: Duration::from_secs(30),
            prompt: Duration::from_secs(300),
            approval: Duration::from_secs(45),
        }
    }
}

/// The time limit of one prompt turn and the hold of its build slot, in
/// seconds. `budget` is the time left of the card or chat time budget. Without
/// a time budget, the longest hold of the resource settings applies (default
/// two hours). That hold also caps a longer budget.
pub(crate) fn turn_limits(
    resources: &crate::resource_guard::Store,
    budget: Option<Duration>,
) -> Result<(AcpTimeouts, u64), String> {
    let snapshot = serde_json::to_value(resources.snapshot()?).map_err(|e| e.to_string())?;
    let max = snapshot["settings"]["max_hold_seconds"]
        .as_u64()
        .ok_or("The resource settings have no longest hold.")?;
    Ok(limits_within(max, budget))
}

pub(super) fn limits_within(max: u64, budget: Option<Duration>) -> (AcpTimeouts, u64) {
    // The margin lets the budget watchdog report its own reason first.
    let prompt = budget
        .map_or(Duration::from_secs(max), |left| {
            left.saturating_add(Duration::from_secs(5))
        })
        .min(Duration::from_secs(max));
    // The hold also covers the agent start before the prompt.
    let hold = prompt.as_secs().saturating_add(120).min(max);
    let timeouts = AcpTimeouts {
        prompt,
        ..Default::default()
    };
    (timeouts, hold)
}

/// Git state of the checkout attributed to one turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct GitReconciliation {
    /// False when the checkout is not a Git repository.
    pub repository: bool,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    /// `git status --porcelain` entries after the turn.
    pub changed_files: Vec<String>,
    /// `git diff HEAD` after the turn (staged and unstaged), truncated.
    pub diff: String,
    pub diff_truncated: bool,
    pub note: Option<String>,
}

/// The attributed result of one outbound ACP turn.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TurnOutcome {
    /// The recorded session this turn is attributed to.
    pub session_id: String,
    /// ACP stop reason: `end_turn`, `max_tokens`, `max_turn_requests`,
    /// `refusal` or `cancelled`.
    pub stop_reason: String,
    /// The agent's self-reported implementation info captured at `initialize`.
    pub agent_info: Option<Value>,
    pub git: GitReconciliation,
    /// Set when the sandbox fell back to unconfined execution, with the reason.
    pub unconfined: Option<String>,
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcpPrompt {
    pub(crate) agent: String,
    pub(crate) prompt: String,
    #[serde(default)]
    pub(crate) model_id: Option<String>,
    pub(crate) profile_id: Option<String>,
    pub(crate) session_id: Option<String>,
}

/// One model an external agent offers for a session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AcpModelInfo {
    /// The value id the agent accepts for this model.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// An agent's model catalog with the selection the agent currently holds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AcpModelCatalog {
    pub models: Vec<AcpModelInfo>,
    pub current_model_id: Option<String>,
}

/// Body of `POST /api/projects/{project}/acp/models`.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpModelsRequest {
    pub agent: String,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// The agent's v1 model selector, resolved from `session/new` or
/// `session/load` `configOptions`, grouped options flattened in group order.
pub(super) struct ModelSelector {
    pub(super) config_id: String,
    pub(super) current: String,
    pub(super) models: Vec<AcpModelInfo>,
}

pub(super) fn model_selector(options: &[SessionConfigOption]) -> Option<ModelSelector> {
    let option = options
        .iter()
        .find(|option| option.category == Some(SessionConfigOptionCategory::Model))?;
    let SessionConfigKind::Select(select) = &option.kind else {
        return None;
    };
    let models = match &select.options {
        SessionConfigSelectOptions::Ungrouped(flat) => {
            flat.iter().map(model_info).collect::<Vec<_>>()
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .map(model_info)
            .collect::<Vec<_>>(),
        // The enum is non-exhaustive across protocol versions: an unknown
        // shape offers no selectable value.
        _ => Vec::new(),
    };
    Some(ModelSelector {
        config_id: option.id.to_string(),
        current: select.current_value.to_string(),
        models,
    })
}

pub(super) fn model_info(option: &SessionConfigSelectOption) -> AcpModelInfo {
    AcpModelInfo {
        id: option.value.to_string(),
        name: option.name.clone(),
        description: option.description.clone(),
    }
}

pub(super) fn catalog_from_options(options: &[SessionConfigOption]) -> Option<AcpModelCatalog> {
    let selector = model_selector(options)?;
    Some(AcpModelCatalog {
        models: selector.models,
        current_model_id: Some(selector.current),
    })
}

/// The legacy `models` object of a pre-configOptions `session/new` response:
/// `{"currentModelId":..., "availableModels":[{"modelId","name","description"}]}`.
pub(super) fn legacy_catalog(models: &Value) -> Option<AcpModelCatalog> {
    let available = models.get("availableModels")?.as_array()?;
    let mut out = Vec::new();
    for model in available {
        let Some(id) = model
            .get("modelId")
            .or_else(|| model.get("id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        out.push(AcpModelInfo {
            id: id.to_string(),
            name: model
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string(),
            description: model
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    if out.is_empty() {
        return None;
    }
    Some(AcpModelCatalog {
        models: out,
        current_model_id: models
            .get("currentModelId")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}
