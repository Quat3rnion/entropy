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

impl AgentDefinition {
    /// Explicit default saved by an approved agent edit. Other strings keep
    /// their legacy routing behavior.
    pub(crate) fn explicit_default_model(&self) -> Option<crate::model_routing::PhaseTarget> {
        use crate::model_routing::PhaseTarget;
        if let Some(route) = self.model.strip_prefix("route:") {
            Some(PhaseTarget::Route {
                route: route.into(),
            })
        } else {
            self.model
                .split_once('/')
                .map(|(provider_id, model)| PhaseTarget::Direct {
                    provider_id: provider_id.into(),
                    model: model.into(),
                })
        }
    }
}

/// SQLite catalog for trusted callers. Scopes do not grant access.
pub struct AgentRegistry {
    db: std::sync::Mutex<Connection>,
    bindings: std::sync::Mutex<AgentBindings>,
}

type AgentBindings = HashMap<String, HashMap<String, usize>>;

pub(crate) struct AgentUse<'a> {
    registry: &'a AgentRegistry,
    project: String,
    names: Vec<String>,
}

impl Drop for AgentUse<'_> {
    fn drop(&mut self) {
        let mut bindings = self
            .registry
            .bindings
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        for name in &self.names {
            if let Some(projects) = bindings.get_mut(name) {
                if let Some(count) = projects.get_mut(&self.project) {
                    *count -= 1;
                    if *count == 0 {
                        projects.remove(&self.project);
                    }
                }
                if projects.is_empty() {
                    bindings.remove(name);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StoredAgentDefinition {
    pub(crate) definition: AgentDefinition,
    encoded: String,
    inherited: bool,
    pub(crate) generation: String,
}

/// A definition and its revision.
pub(crate) type Revised = (AgentDefinition, String);

/// The result of a replacement in place.
pub(crate) enum Replaced {
    Saved,
    Missing,
    Changed,
}

fn without_revisions(rows: Vec<Revised>) -> Vec<AgentDefinition> {
    rows.into_iter().map(|(definition, _)| definition).collect()
}

/// API rows: the definition with its revision.
pub(crate) fn revision_rows(rows: Vec<Revised>) -> Vec<serde_json::Value> {
    rows.into_iter()
        .map(|(definition, revision)| {
            let mut row = serde_json::json!(definition);
            row["revision"] = revision.into();
            row
        })
        .collect()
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
        let has_generation: bool = tx.query_one(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('scoped_agent_definitions') WHERE name = 'generation')",
            [],
            |row| row.get(0),
        ).map_err(storage_error)?;
        if !has_generation {
            tx.execute_batch(
                "ALTER TABLE scoped_agent_definitions ADD COLUMN generation TEXT NOT NULL DEFAULT '';
                 UPDATE scoped_agent_definitions SET generation=lower(hex(randomblob(16)));",
            ).map_err(storage_error)?;
        }
        tx.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS scoped_agent_generation_insert
             AFTER INSERT ON scoped_agent_definitions BEGIN
                UPDATE scoped_agent_definitions SET generation=lower(hex(randomblob(16)))
                WHERE project_id=NEW.project_id AND name=NEW.name;
             END;
             CREATE TRIGGER IF NOT EXISTS scoped_agent_generation_update
             AFTER UPDATE OF definition, inherited ON scoped_agent_definitions BEGIN
                UPDATE scoped_agent_definitions SET generation=lower(hex(randomblob(16)))
                WHERE project_id=NEW.project_id AND name=NEW.name;
             END;",
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(Self {
            db: std::sync::Mutex::new(db),
            bindings: Default::default(),
        })
    }

    /// Serialize resolution and the admission marker with guarded deletion.
    /// No mutex guard remains held during the run.
    pub(crate) fn pin_agent_use<T>(
        &self,
        project: &str,
        resolve: impl FnOnce() -> Result<(T, String), String>,
    ) -> Result<(T, AgentUse<'_>), String> {
        self.pin_agent_uses(project, || {
            resolve().map(|(selected, name)| (selected, vec![name]))
        })
    }

    pub(crate) fn pin_agent_uses<T>(
        &self,
        project: &str,
        resolve: impl FnOnce() -> Result<(T, Vec<String>), String>,
    ) -> Result<(T, AgentUse<'_>), String> {
        let mut bindings = self.bindings.lock().map_err(|err| err.to_string())?;
        let (selected, names) = resolve()?;
        for name in &names {
            *bindings
                .entry(name.clone())
                .or_default()
                .entry(project.into())
                .or_default() += 1;
        }
        Ok((
            selected,
            AgentUse {
                registry: self,
                project: project.into(),
                names,
            },
        ))
    }

    /// A standing binding must be validated and persisted before releasing
    /// this guard. Do not call another bindings operation inside it.
    pub(crate) fn with_definition_bindings<T>(
        &self,
        write: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _bindings = self.lock_bindings()?;
        write()
    }

    fn lock_bindings(&self) -> Result<std::sync::MutexGuard<'_, AgentBindings>, String> {
        self.bindings.lock().map_err(|err| err.to_string())
    }

    pub(crate) fn if_unpinned<T>(
        &self,
        agent: &AgentDefinition,
        change: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let bindings = self.bindings.lock().map_err(|err| err.to_string())?;
        if bindings
            .get(&agent.name)
            .is_some_and(|projects| match &agent.scope {
                AgentScope::Global => !projects.is_empty(),
                AgentScope::Project(project) => projects.contains_key(project),
            })
        {
            return Err("The agent is in use by an active run.".into());
        }
        change()
    }

    /// Save a named definition. Replaces the previous definition in that scope.
    /// Use `upsert_global` to register a new inheritable global definition.
    pub fn upsert(&self, def: &AgentDefinition) -> Result<(), String> {
        let project_id = scope_key(&def.scope)?;
        let definition = encode(def)?;
        let _bindings = self.lock_bindings()?;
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

    /// Replace an existing named definition without changing its inheritance.
    /// With `before`, replace it only if it still has that revision.
    fn replace_named(
        &self,
        def: &AgentDefinition,
        before: Option<&str>,
    ) -> Result<Replaced, String> {
        let project_id = scope_key(&def.scope)?;
        let definition = encode_named_edit(def)?;
        let _bindings = self.lock_bindings()?;
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let current = tx
            .query_row(
                "SELECT generation FROM scoped_agent_definitions WHERE project_id=?1 AND name=?2",
                params![project_id, def.name],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage_error)?;
        let Some(current) = current else {
            return Ok(Replaced::Missing);
        };
        if before.is_some_and(|before| before != current) {
            return Ok(Replaced::Changed);
        }
        tx.execute(
            "UPDATE scoped_agent_definitions SET definition=?3
             WHERE project_id=?1 AND name=?2",
            params![project_id, def.name, definition],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(Replaced::Saved)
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

    /// Select the stored named row only, including its exact write guard.
    pub(crate) fn exact_named(
        &self,
        name: &str,
        scope: &AgentScope,
    ) -> Result<Option<StoredAgentDefinition>, String> {
        let row = self
            .conn()?
            .query_row(
                "SELECT definition, inherited, generation FROM scoped_agent_definitions
                 WHERE project_id=?1 AND name=?2",
                params![scope_key(scope)?, name],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(storage_error)?;
        row.map(|(encoded, inherited, generation)| {
            let definition = decode(&encoded)?;
            if definition.name != name || definition.scope != *scope {
                return Err("The stored definition does not match its agent identity.".into());
            }
            Ok(StoredAgentDefinition {
                definition,
                encoded,
                inherited,
                generation,
            })
        })
        .transpose()
    }

    /// Fence the exact named definition until the policy transaction commits.
    /// Do not acquire the bindings lock here: creation takes the permission
    /// store first, and binding checks may read permissions.
    pub(crate) fn with_named_policy_target<T>(
        &self,
        expected: &StoredAgentDefinition,
        apply: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let name = &expected.definition.name;
        // Built-in identities also use the name-keyed policy store.
        if matches!(name.as_str(), ORCHESTRATOR_NAME | "worker") {
            return Err("This name is reserved for a built-in agent.".into());
        }
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let (current, unambiguous): (bool, bool) = tx
            .query_row(
                "SELECT
                    EXISTS(SELECT 1 FROM scoped_agent_definitions
                        WHERE project_id=?1 AND name=?2 AND definition=?3
                          AND inherited=?4 AND generation=?5),
                    (SELECT COUNT(*) FROM scoped_agent_definitions WHERE name=?2) = 1
                    AND NOT EXISTS (SELECT 1 FROM agent_definitions
                        WHERE slot=?6 AND json_extract(definition, '$.name')=?2)",
                params![
                    scope_key(&expected.definition.scope)?,
                    name,
                    expected.encoded,
                    expected.inherited,
                    expected.generation,
                    ORCHESTRATOR_SLOT,
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(storage_error)?;
        if !current {
            return Err("The stored agent changed or was removed. Request a new approval.".into());
        }
        if !unambiguous {
            return Err(
                "More than one agent uses this policy name. Use agent settings instead.".into(),
            );
        }
        // The SQLite reservation lasts through apply(), including the
        // permission commit, even if another controller has its own registry.
        apply()
    }

    /// Check the approved row in the same SQLite statement that writes it.
    pub(crate) fn change_named(
        &self,
        expected: &StoredAgentDefinition,
        next: Option<&AgentDefinition>,
    ) -> Result<(), String> {
        let old = &expected.definition;
        let scope = scope_key(&old.scope)?;
        let conn = self.conn()?;
        let changed = if let Some(next) = next {
            if next.name != old.name || next.scope != old.scope || next.tool_allow != old.tool_allow
            {
                return Err("An agent edit cannot change identity or tools.".into());
            }
            conn.execute(
                "UPDATE scoped_agent_definitions SET definition=?6
                 WHERE project_id=?1 AND name=?2 AND definition=?3 AND inherited=?4 AND generation=?5",
                params![
                    scope,
                    old.name,
                    expected.encoded,
                    expected.inherited,
                    expected.generation,
                    encode_named_edit(next)?
                ],
            )
        } else {
            conn.execute(
                "DELETE FROM scoped_agent_definitions
                 WHERE project_id=?1 AND name=?2 AND definition=?3 AND inherited=?4 AND generation=?5",
                params![scope, old.name, expected.encoded, expected.inherited, expected.generation],
            )
        }
        .map_err(storage_error)?;
        if changed != 1 {
            return Err("The stored agent changed or was removed. Request a new approval.".into());
        }
        Ok(())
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
        let _bindings = self.lock_bindings()?;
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
        let _bindings = self.lock_bindings()?;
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
        Ok(without_revisions(self.global_agents_revised()?))
    }

    /// [`Self::global_agents`] with the revision of each row.
    pub(crate) fn global_agents_revised(&self) -> Result<Vec<Revised>, String> {
        self.revised(
            "SELECT definition, generation FROM scoped_agent_definitions
             WHERE project_id = ?1 AND inherited = 1 ORDER BY name",
            [GLOBAL_SCOPE],
        )
    }

    /// List inheritable definitions first, with project overrides in place.
    /// Append project-only definitions in name order.
    pub fn list_for_project(&self, project_id: &str) -> Result<Vec<AgentDefinition>, String> {
        Ok(without_revisions(
            self.list_for_project_revised(project_id)?,
        ))
    }

    /// [`Self::list_for_project`] with the revision of each row.
    pub(crate) fn list_for_project_revised(
        &self,
        project_id: &str,
    ) -> Result<Vec<Revised>, String> {
        validate_project_id(project_id)?;
        let definitions = self.revised(
            "SELECT definition, generation FROM scoped_agent_definitions
             WHERE project_id = ?1 OR (project_id = ?2 AND inherited = 1)
             ORDER BY project_id != ?2, name",
            [project_id, GLOBAL_SCOPE],
        )?;
        let mut result = Vec::new();
        let mut inherited = HashMap::new();
        for row in definitions {
            let definition = &row.0;
            if definition.scope == AgentScope::Global {
                inherited.insert(definition.name.clone(), result.len());
            } else if let Some(&index) = inherited.get(&definition.name) {
                result[index] = row;
                continue;
            }
            result.push(row);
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
        let _bindings = self.lock_bindings()?;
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
        let _bindings = self.lock_bindings()?;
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
        let _bindings = self.lock_bindings()?;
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

    fn revised(&self, sql: &str, params: impl Params) -> Result<Vec<Revised>, String> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(sql).map_err(storage_error)?;
        let rows = stmt
            .query_map(params, |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(storage_error)?;
        rows.map(|row| {
            let (definition, revision) = row.map_err(storage_error)?;
            Ok((decode(&definition)?, revision))
        })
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
    /// Update the exact named definition for a trusted panel caller.
    pub(crate) fn replace_named_agent(
        &self,
        def: &AgentDefinition,
        before: Option<&str>,
    ) -> Result<Replaced, String> {
        if let AgentScope::Project(project) = &def.scope {
            self.board.project(project).map_err(|err| err.to_string())?;
        }
        self.validate_agent_phase_targets(def)?;
        self.agents.replace_named(def, before)
    }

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

pub(crate) fn encode_named_edit(def: &AgentDefinition) -> Result<String, String> {
    let definition = encode(def)?;
    if definition.len() > MAX_DEFINITION_BYTES {
        return Err("The agent definition exceeds 128 KiB.".into());
    }
    Ok(definition)
}

fn decode(definition: &str) -> Result<AgentDefinition, String> {
    serde_json::from_str(definition)
        .map_err(|err| format!("Invalid stored agent definition: {err}"))
}

fn storage_error(err: rusqlite::Error) -> String {
    format!("Agent registry: {err}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prepared_change_cannot_overwrite_a_new_definition() {
        let catalog = AgentRegistry::open_in_memory().unwrap();
        let mut agent = AgentRegistry::built_in_orchestrator();
        agent.name = "specialist".into();
        catalog.create_named(&agent).unwrap();
        let expected = catalog
            .exact_named(&agent.name, &AgentScope::Global)
            .unwrap()
            .unwrap();
        let mut approved = agent.clone();
        approved.system_prompt = "Approved edit".into();
        agent.system_prompt = "Concurrent edit".into();
        catalog.upsert(&agent).unwrap();

        assert!(catalog.change_named(&expected, Some(&approved)).is_err());
        assert!(catalog.change_named(&expected, None).is_err());
        assert_eq!(catalog.get(&agent.name).unwrap(), Some(agent));
    }

    #[test]
    fn a_prepared_delete_cannot_remove_an_identical_replacement() {
        let catalog = AgentRegistry::open_in_memory().unwrap();
        let mut agent = AgentRegistry::built_in_orchestrator();
        agent.name = "specialist".into();
        catalog.create_named(&agent).unwrap();
        let expected = catalog
            .exact_named(&agent.name, &agent.scope)
            .unwrap()
            .unwrap();
        catalog.remove(&agent.name, agent.scope.clone()).unwrap();
        catalog.create_named(&agent).unwrap();
        assert!(catalog.change_named(&expected, None).is_err());
        assert_eq!(catalog.get(&agent.name).unwrap(), Some(agent));
    }
}
