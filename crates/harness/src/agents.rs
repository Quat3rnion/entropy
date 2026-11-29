//! Agent identity storage. This registry does not store sessions or memory.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Where an agent definition applies. Callers enforce project access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentScope {
    /// Available across projects.
    Global,
    /// Available in the project with this ID.
    Project(String),
}

/// Standing instructions and configuration for one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDefinition {
    /// Unique, case-sensitive name in the registry.
    pub name: String,
    /// Contents of the agent's SOUL.md. This text does not grant permissions.
    pub soul_md: String,
    /// Standing system prompt.
    pub system_prompt: String,
    /// Model selection.
    pub model: String,
    /// Tool allowlist configuration. The caller enforces it.
    pub tool_allow: Vec<String>,
    /// Project or global scope.
    pub scope: AgentScope,
}

/// SQLite catalog for trusted callers. Lookups do not filter by scope.
pub struct AgentRegistry {
    db: Connection,
}

// Valid names cannot be empty, so no named row can use this slot.
const ORCHESTRATOR_SLOT: &str = "";

impl AgentRegistry {
    /// Open or create a durable catalog at `path`.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::init(Connection::open(path).map_err(storage_error)?)
    }

    /// Open an isolated catalog that does not persist after it closes.
    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(storage_error)?)
    }

    fn init(db: Connection) -> Result<Self, String> {
        db.busy_timeout(Duration::from_secs(5))
            .map_err(storage_error)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_definitions (
                 slot TEXT PRIMARY KEY NOT NULL,
                 definition TEXT NOT NULL
             );",
        )
        .map_err(storage_error)?;
        Ok(Self { db })
    }

    /// Save a named definition. Replaces the previous definition with that name.
    pub fn upsert(&self, def: &AgentDefinition) -> Result<(), String> {
        self.save(&def.name, def)
    }

    /// Find a named definition by its exact name, regardless of scope.
    pub fn get(&self, name: &str) -> Result<Option<AgentDefinition>, String> {
        if name == ORCHESTRATOR_SLOT {
            return Ok(None);
        }
        self.load(name)
    }

    /// List named definitions from all scopes in name order. This list does not
    /// include the default orchestrator or its override.
    pub fn list(&self) -> Result<Vec<AgentDefinition>, String> {
        let mut stmt = self
            .db
            .prepare("SELECT definition FROM agent_definitions WHERE slot != ?1 ORDER BY slot")
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([ORCHESTRATOR_SLOT], |row| row.get::<_, String>(0))
            .map_err(storage_error)?;
        rows.map(|row| decode(&row.map_err(storage_error)?))
            .collect()
    }

    /// Replace the default orchestrator. The definition must have global scope.
    pub fn set_global(&self, def: &AgentDefinition) -> Result<(), String> {
        if def.scope != AgentScope::Global {
            return Err("The default orchestrator must have global scope.".into());
        }
        self.save(ORCHESTRATOR_SLOT, def)
    }

    /// Return the saved orchestrator or the built-in `orchestrator` identity.
    /// The built-in identity leaves model selection to the caller and grants
    /// no tools. Reading it does not save it to the catalog.
    pub fn global(&self) -> Result<AgentDefinition, String> {
        Ok(self
            .load(ORCHESTRATOR_SLOT)?
            .unwrap_or_else(|| AgentDefinition {
                name: "orchestrator".into(),
                soul_md: "# Orchestrator\n\
                          Coordinate work. Respect project boundaries and operator approvals. \
                          Report what you verified and what remains blocked.\n"
                    .into(),
                system_prompt: "You are the Entropy orchestrator. Clarify the operator's goal, \
                                assign work within scope, and verify results before reporting \
                                completion. Ask the operator before taking actions that require approval."
                    .into(),
                model: String::new(),
                tool_allow: Vec::new(),
                scope: AgentScope::Global,
            }))
    }

    fn save(&self, slot: &str, def: &AgentDefinition) -> Result<(), String> {
        if def.name.trim().is_empty() {
            return Err("The agent name is required.".into());
        }
        if def.system_prompt.trim().is_empty() {
            return Err("The agent system prompt is required.".into());
        }
        let definition = serde_json::to_string(def).map_err(|err| err.to_string())?;
        self.db
            .execute(
                "INSERT INTO agent_definitions (slot, definition) VALUES (?1, ?2)
                 ON CONFLICT (slot) DO UPDATE SET definition = excluded.definition",
                params![slot, definition],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    fn load(&self, slot: &str) -> Result<Option<AgentDefinition>, String> {
        let definition: Option<String> = self
            .db
            .query_row(
                "SELECT definition FROM agent_definitions WHERE slot = ?1",
                [slot],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        definition.as_deref().map(decode).transpose()
    }
}

fn decode(definition: &str) -> Result<AgentDefinition, String> {
    serde_json::from_str(definition)
        .map_err(|err| format!("Invalid stored agent definition: {err}"))
}

fn storage_error(err: rusqlite::Error) -> String {
    format!("Agent registry: {err}")
}
