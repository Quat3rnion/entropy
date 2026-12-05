//! Agent identity storage. This registry does not store sessions or memory.

use rusqlite::{params, Connection, OptionalExtension, Params, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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
    /// Unique, case-sensitive name within its scope.
    pub name: String,
    /// Contents of the agent's SOUL.md. This text does not grant permissions.
    pub soul_md: String,
    /// Standing system prompt.
    pub system_prompt: String,
    /// Model selection.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner_model: Option<crate::model_routing::PhaseTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_model: Option<crate::model_routing::PhaseTarget>,
    /// Tool allowlist configuration. The caller enforces it.
    pub tool_allow: Vec<String>,
    /// Project or global scope.
    pub scope: AgentScope,
}

/// SQLite catalog for trusted callers. Scopes do not grant access.
pub struct AgentRegistry {
    db: std::sync::Mutex<Connection>,
}

// Valid names cannot be empty, so no named row can use this slot.
const ORCHESTRATOR_SLOT: &str = "";
const ORCHESTRATOR_NAME: &str = "orchestrator";
// Also used by Linux workstation paths. A fresh name must be usable there.
pub(crate) const MAX_NAME_BYTES: usize = 96;
pub(crate) const MAX_DEFINITION_BYTES: usize = 128 * 1024;
// Project IDs cannot be blank, so this key identifies named global agents.
const GLOBAL_SCOPE: &str = "";

impl AgentRegistry {
    /// Open or create a durable catalog at `path`.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::init(Connection::open(path).map_err(storage_error)?)
    }

    /// Open an isolated catalog that does not persist after it closes.
    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(storage_error)?)
    }

    fn init(mut db: Connection) -> Result<Self, String> {
        db.busy_timeout(Duration::from_secs(5))
            .map_err(storage_error)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        // Move legacy named rows to the scoped catalog. Leave the singleton
        // in its original slot and require explicit registration to inherit.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_definitions (
                 slot TEXT PRIMARY KEY NOT NULL,
                 definition TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS scoped_agent_definitions (
                 project_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 definition TEXT NOT NULL,
                 inherited INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (project_id, name)
             );
             INSERT INTO scoped_agent_definitions (project_id, name, definition)
                 SELECT COALESCE(json_extract(definition, '$.scope.project'), ''), slot, definition
                 FROM agent_definitions WHERE slot != '';
             DELETE FROM agent_definitions WHERE slot != '';",
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(Self {
            db: std::sync::Mutex::new(db),
        })
    }

    /// Save a named definition. Replaces the previous definition in that scope.
    /// Use `upsert_global` to register a new inheritable global definition.
    pub fn upsert(&self, def: &AgentDefinition) -> Result<(), String> {
        let project_id = scope_key(&def.scope)?;
        let definition = encode(def)?;
        self.conn()?
            .execute(
                "INSERT INTO scoped_agent_definitions (project_id, name, definition)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (project_id, name) DO UPDATE SET definition = excluded.definition",
                params![project_id, def.name, definition],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    /// Register a fresh named identity without changing any existing row.
    /// Permissions are keyed by name, so a new identity cannot shadow another
    /// scope. Global definitions created here are inherited by projects.
    pub fn create_named(&self, def: &AgentDefinition) -> Result<AgentDefinition, String> {
        validate_new_name(&def.name)?;
        let project_id = scope_key(&def.scope)?;
        let definition = encode(def)?;
        if definition.len() > MAX_DEFINITION_BYTES {
            return Err("The agent definition exceeds 128 KiB.".into());
        }
        let changed = self
            .conn()?
            .execute(
                "INSERT INTO scoped_agent_definitions (project_id, name, definition, inherited)
                 SELECT ?1, ?2, ?3, ?4
                 WHERE NOT EXISTS (SELECT 1 FROM scoped_agent_definitions WHERE name = ?2)
                   AND NOT EXISTS (
                       SELECT 1 FROM agent_definitions
                       WHERE slot = ?5 AND json_extract(definition, '$.name') = ?2
                   )",
                params![
                    project_id,
                    def.name,
                    definition,
                    def.scope == AgentScope::Global,
                    ORCHESTRATOR_SLOT
                ],
            )
            .map_err(storage_error)?;
        if changed == 0 {
            return Err(format!("The agent name '{}' is already in use.", def.name));
        }
        Ok(def.clone())
    }

    /// Find a named definition by exact name. If scopes share the name, return
    /// the named global definition first, then the first project by ID.
    pub fn get(&self, name: &str) -> Result<Option<AgentDefinition>, String> {
        self.load(
            "SELECT definition FROM scoped_agent_definitions
             WHERE name = ?1 ORDER BY project_id LIMIT 1",
            [name],
        )
    }

    /// List named definitions from all scopes in name order. This list does not
    /// include the default orchestrator or its override.
    pub fn list(&self) -> Result<Vec<AgentDefinition>, String> {
        self.definitions(
            "SELECT definition FROM scoped_agent_definitions ORDER BY name, project_id",
            [],
        )
    }

    /// Change only model phase selection. Preserve identity and permissions.
    pub(crate) fn set_phase_models(
        &self,
        name: &str,
        scope: &AgentScope,
        planner: Option<crate::model_routing::PhaseTarget>,
        editor: Option<crate::model_routing::PhaseTarget>,
    ) -> Result<Option<AgentDefinition>, String> {
        let conn = self.conn()?;
        let project = scope_key(scope)?;
        let saved = conn.query_row(
            "UPDATE scoped_agent_definitions
             SET definition = json_set(definition, '$.planner_model', json(?3), '$.editor_model', json(?4))
             WHERE project_id=?1 AND name=?2 RETURNING definition",
            params![project, name, serde_json::to_string(&planner).map_err(|e| e.to_string())?,
                serde_json::to_string(&editor).map_err(|e| e.to_string())?],
            |row| row.get::<_, String>(0),
        ).optional().map_err(storage_error)?;
        saved.as_deref().map(decode).transpose()
    }

    /// Register an inheritable global definition. Rejects a duplicate
    /// inheritable name and does not change the default orchestrator.
    pub fn upsert_global(&self, definition: &AgentDefinition) -> Result<AgentDefinition, String> {
        if definition.scope != AgentScope::Global {
            return Err("An inheritable agent must have global scope.".into());
        }
        let encoded = encode(definition)?;
        let changed = self
            .conn()?
            .execute(
                "INSERT INTO scoped_agent_definitions (project_id, name, definition, inherited)
                 VALUES (?1, ?2, ?3, 1)
                 ON CONFLICT (project_id, name) DO UPDATE
                 SET definition = excluded.definition, inherited = 1
                 WHERE inherited = 0",
                params![GLOBAL_SCOPE, definition.name, encoded],
            )
            .map_err(storage_error)?;
        if changed == 0 {
            return Err(format!(
                "Global agent '{}' already exists.",
                definition.name
            ));
        }
        Ok(definition.clone())
    }

    /// List inheritable global definitions in name order.
    pub fn global_agents(&self) -> Result<Vec<AgentDefinition>, String> {
        self.definitions(
            "SELECT definition FROM scoped_agent_definitions
             WHERE project_id = ?1 AND inherited = 1 ORDER BY name",
            [GLOBAL_SCOPE],
        )
    }

    /// List inheritable definitions first, with project overrides in place.
    /// Append project-only definitions in name order.
    pub fn list_for_project(&self, project_id: &str) -> Result<Vec<AgentDefinition>, String> {
        validate_project_id(project_id)?;
        let definitions = self.definitions(
            "SELECT definition FROM scoped_agent_definitions
             WHERE project_id = ?1 OR (project_id = ?2 AND inherited = 1)
             ORDER BY project_id != ?2, name",
            [project_id, GLOBAL_SCOPE],
        )?;
        let mut result = Vec::new();
        let mut inherited = HashMap::new();
        for definition in definitions {
            if definition.scope == AgentScope::Global {
                inherited.insert(definition.name.clone(), result.len());
            } else if let Some(&index) = inherited.get(&definition.name) {
                result[index] = definition;
                continue;
            }
            result.push(definition);
        }
        Ok(result)
    }

    /// Find the project definition first, then the inheritable global
    /// definition. This does not consult the default orchestrator.
    pub fn resolve(&self, name: &str, project_id: &str) -> Result<Option<AgentDefinition>, String> {
        validate_project_id(project_id)?;
        self.load(
            "SELECT definition FROM scoped_agent_definitions
             WHERE name = ?1 AND (project_id = ?2 OR (project_id = ?3 AND inherited = 1))
             ORDER BY project_id != ?2 LIMIT 1",
            [name, project_id, GLOBAL_SCOPE],
        )
    }

    /// Remove a named definition in this scope, if it exists.
    pub fn remove(&self, name: &str, scope: AgentScope) -> Result<(), String> {
        self.conn()?
            .execute(
                "DELETE FROM scoped_agent_definitions WHERE project_id = ?1 AND name = ?2",
                params![scope_key(&scope)?, name],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    /// Replace the default orchestrator. The definition must have global scope.
    pub fn set_global(&self, def: &AgentDefinition) -> Result<(), String> {
        if def.scope != AgentScope::Global {
            return Err("The default orchestrator must have global scope.".into());
        }
        let definition = encode(def)?;
        self.conn()?
            .execute(
                "INSERT INTO agent_definitions (slot, definition) VALUES (?1, ?2)
                 ON CONFLICT (slot) DO UPDATE SET definition = excluded.definition",
                params![ORCHESTRATOR_SLOT, definition],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    /// Return the saved orchestrator or the built-in `orchestrator` identity.
    /// The built-in identity leaves model selection to the caller and grants
    /// no tools. Reading it does not save it to the catalog.
    pub fn global(&self) -> Result<AgentDefinition, String> {
        Ok(self
            .load(
                "SELECT definition FROM agent_definitions WHERE slot = ?1",
                [ORCHESTRATOR_SLOT],
            )?
            .unwrap_or_else(Self::built_in_orchestrator))
    }

    pub(crate) fn built_in_orchestrator() -> AgentDefinition {
        AgentDefinition {
            name: ORCHESTRATOR_NAME.into(),
            soul_md: include_str!("../prompts/orchestrator-soul.md").into(),
            system_prompt: include_str!("../prompts/orchestrator.md").into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: Vec::new(),
            scope: AgentScope::Global,
        }
    }

    /// Remove the saved override so future reads use the built-in identity.
    pub(crate) fn reset_global(&self) -> Result<(), String> {
        self.conn()?
            .execute(
                "DELETE FROM agent_definitions WHERE slot = ?1",
                [ORCHESTRATOR_SLOT],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    fn conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.db
            .lock()
            .map_err(|_| "agent registry lock poisoned".to_string())
    }

    fn definitions(&self, sql: &str, params: impl Params) -> Result<Vec<AgentDefinition>, String> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params, |row| row.get::<_, String>(0))
            .map_err(storage_error)?;
        rows.map(|row| decode(&row.map_err(storage_error)?))
            .collect()
    }

    fn load(&self, sql: &str, params: impl Params) -> Result<Option<AgentDefinition>, String> {
        let definition: Option<String> = self
            .conn()?
            .query_row(sql, params, |row| row.get(0))
            .optional()
            .map_err(storage_error)?;
        definition.as_deref().map(decode).transpose()
    }
}

impl crate::controller::Controller {
    /// Create a named identity without changing existing definitions or granting tools.
    pub fn create_named_agent(&self, def: &AgentDefinition) -> Result<AgentDefinition, String> {
        if let AgentScope::Project(project) = &def.scope {
            self.board.project(project).map_err(|err| err.to_string())?;
        }
        self.validate_agent_phase_targets(def)?;
        if self
            .routes
            .get(&def.name)
            .map_err(|err| err.to_string())?
            .is_some()
        {
            return Err(format!("The name '{}' is already a model route.", def.name));
        }
        // Standing work resolves agent names again when it runs.
        if crate::goals::has_active_owner(&self.schedules, &def.name)? {
            return Err(format!("Agent '{}' owns an active goal.", def.name));
        }
        if self.profiles.has_saved_agent(&def.name)? {
            return Err(format!(
                "Agent '{}' is assigned to a saved specialist profile.",
                def.name
            ));
        }
        if self
            .board
            .has_nonterminal_child_owner(&def.name)
            .map_err(|err| err.to_string())?
        {
            return Err(format!(
                "Agent '{}' owns a nonterminal delegated child card.",
                def.name
            ));
        }
        self.permissions
            .with_unsaved_agent(&def.name, || self.agents.create_named(def))
    }
}

pub(crate) fn validate_new_name(value: &str) -> Result<(), String> {
    let mut name = value.bytes();
    if value.len() > MAX_NAME_BYTES
        || !name.next().is_some_and(|byte| byte.is_ascii_alphanumeric())
        || !name.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(format!("Use 1 to {MAX_NAME_BYTES} ASCII letters, digits, dots, dashes or underscores for the agent name. Start with a letter or digit."));
    }
    if matches!(value, ORCHESTRATOR_NAME | "worker") {
        return Err(format!("The agent name '{value}' is reserved."));
    }
    Ok(())
}

fn scope_key(scope: &AgentScope) -> Result<&str, String> {
    match scope {
        AgentScope::Global => Ok(GLOBAL_SCOPE),
        AgentScope::Project(id) => {
            validate_project_id(id)?;
            Ok(id)
        }
    }
}

fn validate_project_id(id: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err("The project ID is required.".into());
    }
    Ok(())
}

fn encode(def: &AgentDefinition) -> Result<String, String> {
    if def.name.trim().is_empty() {
        return Err("The agent name is required.".into());
    }
    if def.system_prompt.trim().is_empty() {
        return Err("The agent system prompt is required.".into());
    }
    serde_json::to_string(def).map_err(|err| err.to_string())
}

fn decode(definition: &str) -> Result<AgentDefinition, String> {
    serde_json::from_str(definition)
        .map_err(|err| format!("Invalid stored agent definition: {err}"))
}

fn storage_error(err: rusqlite::Error) -> String {
    format!("Agent registry: {err}")
}
