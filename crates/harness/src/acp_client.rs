//! Outbound ACP client support: registration records for external harness
//! agents and a driver that runs exactly one prompt turn against one of them.
//!
//! This module is not a `ProviderKind`/`ModelAdapter` and not a CLI bridge.
//! It spawns a registered external agent under `Sandbox::spawn`, drives it as
//! an ACP *client* with the `agent-client-protocol` SDK types (schema and
//! transport only, never the CLI's logic), captures the session updates as
//! `ChatEvent`s and transcript entries, wires permission requests through the
//! operator approval machinery, and reconciles the checkout's Git state
//! afterwards as the turn's attributed result.
//!
//! Each process serves one turn. Continued turns load the bound remote session
//! if the registration and checkout still match. Environment variables travel by name
//! only: the record lists `env_names`, and the values are read from the
//! controller's environment at spawn time (the MCP catalog pattern) and never
//! stored. The agent environment is the sandbox allowlist plus the declared
//! names, so `ENTROPY_TOKEN`/`ENTROPY_URL` never leak into the agent.

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectOption, SessionConfigSelectOptions,
    SessionNotification, SetSessionConfigOptionRequest, TextContent,
};
use agent_client_protocol::{Agent, Client, Error, ErrorCode, Lines};
use futures_sink::Sink;
use serde_json::{json, Value};

use crate::approval_transcript::ToolApproval;
use crate::chat_model::ChatEvent;
use crate::sessions::{SessionRegistry, SessionStatus};
use crate::tool_permissions::{PermissionStore, ToolPermission};

/// A registered external ACP agent.
///
/// Follows the MCP catalog record shape: environment variables are referenced
/// by name only (`env_names`); their values are read from the controller's
/// environment at spawn time and never stored in the record.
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

    fn remote(&self, local: &str, binding: &str) -> Result<String, String> {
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

    fn bind(&self, local: &str, binding: &str, remote: &str) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO acp_sessions(local,binding,remote) VALUES (?1,?2,?3)",
                [local, binding, remote],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>, String> {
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

fn limits_within(max: u64, budget: Option<Duration>) -> (AcpTimeouts, u64) {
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
    agent: String,
    prompt: String,
    #[serde(default)]
    model_id: Option<String>,
    profile_id: Option<String>,
    session_id: Option<String>,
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
struct ModelSelector {
    config_id: String,
    current: String,
    models: Vec<AcpModelInfo>,
}

fn model_selector(options: &[SessionConfigOption]) -> Option<ModelSelector> {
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

fn model_info(option: &SessionConfigSelectOption) -> AcpModelInfo {
    AcpModelInfo {
        id: option.value.to_string(),
        name: option.name.clone(),
        description: option.description.clone(),
    }
}

fn catalog_from_options(options: &[SessionConfigOption]) -> Option<AcpModelCatalog> {
    let selector = model_selector(options)?;
    Some(AcpModelCatalog {
        models: selector.models,
        current_model_id: Some(selector.current),
    })
}

/// The legacy `models` object of a pre-configOptions `session/new` response:
/// `{"currentModelId":..., "availableModels":[{"modelId","name","description"}]}`.
fn legacy_catalog(models: &Value) -> Option<AcpModelCatalog> {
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

struct BoundTurn<'a> {
    session: crate::sessions::Session,
    sandbox: crate::sandbox::Sandbox,
    profile: &'a crate::profiles::Profile,
    registry: &'a AcpAgentRegistry,
    binding: String,
    remote: Option<String>,
    /// Releases this turn's checkout exclusion. Called once, before the
    /// terminal session status flip: the agent has exited and Git
    /// reconciliation is recorded by then, so a client that observes the
    /// final status can start the next turn in this checkout immediately.
    release: Option<Box<dyn Fn()>>,
    /// Called before the prompt is sent. An error sends nothing.
    before_prompt: Option<std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
}

impl crate::controller::Controller {
    pub(crate) fn start_acp(
        self: &std::sync::Arc<Self>,
        project: &str,
        input: AcpPrompt,
    ) -> Result<String, String> {
        if input.prompt.trim().is_empty() {
            return Err("Enter a prompt.".into());
        }
        let record = self
            .acp_agents
            .get(&input.agent)?
            .ok_or("Unknown ACP registration.")?;
        record.validate()?;
        let project = self.board.project(project).map_err(|e| e.to_string())?;
        let root = self
            .workspace_root(&project)?
            .ok_or("Enroll a project checkout first.")?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if self.environments.selection(&project.id)?.is_some() {
            return Err("ACP cannot run in the selected Docker environment.".into());
        }
        let existing = input
            .session_id
            .as_deref()
            .map(|id| {
                self.sessions
                    .get(id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "Unknown session.".to_string())
            })
            .transpose()?;
        let profile = self.active_profile(
            &project.id,
            input
                .profile_id
                .as_deref()
                .or(existing.as_ref().map(|s| s.profile_id.as_str()))
                .unwrap_or(crate::profiles::GENERAL),
        )?;
        if record
            .env_names
            .iter()
            .any(|name| !profile.allows_secret(&project.id, name))
        {
            return Err("This profile does not allow the registered environment names.".into());
        }
        let mut settings = self
            .board
            .project_settings(&project.id)
            .map_err(|e| e.to_string())?;
        if settings.plan_mode {
            return Err("External ACP tools are unavailable in plan mode.".into());
        }
        profile.restrict_sandbox(&mut settings);
        // A subprocess under operator control must never gain access to the controller's HOME or state.
        settings.sandbox.mode = crate::sandbox::Mode::Required;
        let mut sandbox = crate::sandbox::Sandbox {
            settings,
            agent: Some(record.name.clone()),
            state_dir: Some(self.dir.clone()),
            project: Some(project.id.clone()),
            ..Default::default()
        };
        sandbox.assert_root(&root)?;
        let binding = crate::types::revision_of(
            json!([record, root, profile.id, project.id])
                .to_string()
                .as_bytes(),
        );
        let minutes = sandbox.settings.max_minutes.filter(|minutes| *minutes > 0);
        let (timeouts, hold) = turn_limits(
            &self.resources,
            minutes.map(|minutes| Duration::from_secs(u64::from(minutes) * 60)),
        )?;
        let mut active = self
            .acp_active
            .lock()
            .map_err(|_| "ACP turn lock unavailable.")?;
        if active.contains(&root) {
            return Err("An ACP turn is running in this checkout.".into());
        }
        let (session, remote) = match existing {
            Some(s) => {
                if s.project != project.id
                    || s.agent != record.name
                    || s.profile_id != profile.id
                    || s.status != SessionStatus::Completed
                {
                    return Err("Select a completed ACP session for this project, registration and profile.".into());
                }
                let remote = self.acp_agents.remote(&s.id, &binding)?;
                self.sessions
                    .set_status(&s.id, SessionStatus::Running)
                    .map_err(|e| e.to_string())?;
                (s, Some(remote))
            }
            None => (
                self.sessions
                    .create_profile(&record.name, &project.id, &input.prompt, &profile.id)
                    .map_err(|e| e.to_string())?,
                None,
            ),
        };
        let id = session.id.clone();
        // The startup marker is recorded before the new id is returned: a
        // transcript that cannot record the start fails the request closed,
        // and the marker exists while the agent handshake is still pending.
        if let Err(e) = self.sessions.append(
            &id,
            "acp_starting",
            &json!({"agent": record.name, "resume": remote.is_some()}).to_string(),
        ) {
            let _ = self.sessions.fail_running(&id);
            return Err(format!("record the ACP start: {e}"));
        }
        sandbox.acp_home_session = Some(id.clone());
        let cancel = crate::subagents::Cancellation::new(&self.sessions, &id);
        // External harnesses can launch heavy tools without telling us which command runs.
        // Reserve a build slot for the entire process instead of guessing from the launcher.
        sandbox.resources = Some(
            crate::resource_guard::Scope::new(self.resources.clone(), &id, Some(&id), None)
                .explicit("build", false, Some(hold))
                .cancellation(Some(&cancel)),
        );
        active.insert(root.clone());
        let ctl = self.clone();
        let running_id = id.clone();
        let release_root = root.clone();
        let release_ctl = ctl.clone();
        let released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let released_flag = released.clone();
        std::thread::spawn(move || {
            let result = drive(
                &ctl.board,
                &ctl.sessions,
                &ctl.permissions,
                &record,
                &project.id,
                &root,
                &input.prompt,
                input.model_id.clone(),
                &timeouts,
                None,
                Some(BoundTurn {
                    session,
                    sandbox,
                    profile: &profile,
                    registry: &ctl.acp_agents,
                    binding,
                    remote,
                    before_prompt: None,
                    release: Some(Box::new(move || {
                        released_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        if let Ok(mut active) = release_ctl.acp_active.lock() {
                            active.remove(&release_root);
                        }
                    })),
                }),
            );
            if let Err(e) = result {
                let _ = ctl.sessions.append(&running_id, "acp_error", &e);
                let _ = ctl.sessions.fail_running(&running_id);
            }
            // Backstop for exits that never reached the terminal release (an
            // early error return). Skipped when the turn already released, so
            // this turn can never remove a later turn's checkout claim.
            if !released.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok(mut active) = ctl.acp_active.lock() {
                    active.remove(&root);
                }
            }
        });
        Ok(id)
    }

    /// Discover the model catalog of one registered agent for a project.
    ///
    /// Read-only admission parity with a real prompt turn: the same
    /// registration, profile, checkout and resource admission, with the
    /// checkout claimed for the duration. No session is created and nothing
    /// is written to any transcript.
    pub(crate) fn discover_acp_models(
        self: &std::sync::Arc<Self>,
        project: &str,
        input: AcpModelsRequest,
    ) -> Result<AcpModelCatalog, String> {
        let record = self
            .acp_agents
            .get(&input.agent)?
            .ok_or("Unknown ACP registration.")?;
        record.validate()?;
        let project = self.board.project(project).map_err(|e| e.to_string())?;
        let root = self
            .workspace_root(&project)?
            .ok_or("Enroll a project checkout first.")?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if self.environments.selection(&project.id)?.is_some() {
            return Err("ACP cannot run in the selected Docker environment.".into());
        }
        let existing = input
            .session_id
            .as_deref()
            .map(|id| {
                self.sessions
                    .get(id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "Unknown session.".to_string())
            })
            .transpose()?;
        if let Some(session) = &existing {
            if session.project != project.id || session.agent != record.name {
                return Err("Select an ACP session for this project and registration.".to_string());
            }
        }
        let profile = self.active_profile(
            &project.id,
            input
                .profile_id
                .as_deref()
                .or(existing.as_ref().map(|s| s.profile_id.as_str()))
                .unwrap_or(crate::profiles::GENERAL),
        )?;
        if record
            .env_names
            .iter()
            .any(|name| !profile.allows_secret(&project.id, name))
        {
            return Err("This profile does not allow the registered environment names.".into());
        }
        let mut settings = self
            .board
            .project_settings(&project.id)
            .map_err(|e| e.to_string())?;
        if settings.plan_mode {
            return Err("External ACP tools are unavailable in plan mode.".into());
        }
        profile.restrict_sandbox(&mut settings);
        settings.sandbox.mode = crate::sandbox::Mode::Required;
        let discovery_id = format!(
            "acp-model-discovery-{}",
            crate::types::revision_of(
                json!([record, root, profile.id, project.id, "models"])
                    .to_string()
                    .as_bytes()
            )
        );
        let cancel = crate::subagents::Cancellation::detached();
        let sandbox = crate::sandbox::Sandbox {
            settings,
            agent: Some(record.name.clone()),
            state_dir: Some(self.dir.clone()),
            project: Some(project.id.clone()),
            acp_home_session: Some(discovery_id.clone()),
            resources: Some(
                crate::resource_guard::Scope::new(
                    self.resources.clone(),
                    &discovery_id,
                    None,
                    None,
                )
                .explicit("build", false, None)
                .cancellation(Some(&cancel)),
            ),
            ..Default::default()
        };
        sandbox.assert_root(&root)?;
        // A bound session is discovered through its own remote session, so
        // the binding matches the one a prompt turn would compute.
        let binding = crate::types::revision_of(
            json!([record, root, profile.id, project.id])
                .to_string()
                .as_bytes(),
        );
        let resume = match &existing {
            Some(session) => Some(self.acp_agents.remote(&session.id, &binding)?),
            None => None,
        };
        {
            let mut active = self
                .acp_active
                .lock()
                .map_err(|_| "ACP turn lock unavailable.")?;
            if active.contains(&root) {
                return Err("An ACP turn is running in this checkout.".into());
            }
            active.insert(root.clone());
        }
        // The claim guard is released before the negotiation IO; the lock is
        // reacquired only for cleanup, so discovery never blocks prompt turns
        // (or itself) on the global mutex.
        let result =
            discover_with_sandbox(&record, &root, &sandbox, &AcpTimeouts::default(), resume);
        if let Ok(mut active) = self.acp_active.lock() {
            active.remove(&root);
        }
        result
    }
}

pub mod card;
mod redact;

/// Drive one prompt turn bound to an existing recorded session. The card-run
/// bridge uses this: the session, the sandbox and the checkout are owned by
/// the card lifecycle, so the turn never creates a session and never flips
/// the stream's session boundaries itself. This is the interface the
/// transport/negotiation layer must preserve; the current implementation
/// reuses the interactive turn driver.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_card_turn(
    board: &crate::board::Board,
    sessions: &SessionRegistry,
    permissions: &PermissionStore,
    record: &AcpAgentRecord,
    registry: &AcpAgentRegistry,
    project: &str,
    checkout: &Path,
    session: crate::sessions::Session,
    profile: &crate::profiles::Profile,
    sandbox: crate::sandbox::Sandbox,
    prompt: &str,
    model_id: Option<&str>,
    timeouts: &AcpTimeouts,
    sink: Option<&mut dyn FnMut(ChatEvent)>,
    before_prompt: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
) -> Result<TurnOutcome, String> {
    let binding = crate::types::revision_of(
        json!([record, checkout, profile.id, project, model_id])
            .to_string()
            .as_bytes(),
    );
    drive(
        board,
        sessions,
        permissions,
        record,
        project,
        checkout,
        prompt,
        model_id.map(str::to_owned),
        timeouts,
        sink,
        Some(BoundTurn {
            session,
            sandbox,
            profile,
            registry,
            binding,
            remote: None,
            release: None,
            before_prompt: Some(before_prompt),
        }),
    )
}

/// Drive exactly one prompt turn against a registered external ACP agent.
///
/// The caller owns the project checkout; `session/new` runs with it as the
/// agent's working directory. Events are forwarded to `sink` as they arrive and
/// the turn's assistant text, tool results, approvals and Git reconciliation
/// are recorded in the session transcript. The turn never commits: the Git
/// reconciliation records what the agent changed and leaves it for the
/// operator.
pub fn run_prompt_turn(
    board: &crate::board::Board,
    sessions: &SessionRegistry,
    permissions: &PermissionStore,
    record: &AcpAgentRecord,
    project: &str,
    checkout: &Path,
    prompt: &str,
    timeouts: &AcpTimeouts,
    sink: Option<&mut dyn FnMut(ChatEvent)>,
) -> Result<TurnOutcome, String> {
    run_prompt_turn_with_model(
        board,
        sessions,
        permissions,
        record,
        project,
        checkout,
        prompt,
        None,
        timeouts,
        sink,
    )
}

/// One prompt turn with an explicit model choice. The choice is applied
/// through the protocol the agent advertises (v1 `session/set_config_option`
/// or legacy `session/set_model`) and must be acknowledged before the prompt
/// runs; every failure mode is closed.
pub fn run_prompt_turn_with_model(
    board: &crate::board::Board,
    sessions: &SessionRegistry,
    permissions: &PermissionStore,
    record: &AcpAgentRecord,
    project: &str,
    checkout: &Path,
    prompt: &str,
    model: Option<&str>,
    timeouts: &AcpTimeouts,
    sink: Option<&mut dyn FnMut(ChatEvent)>,
) -> Result<TurnOutcome, String> {
    drive(
        board,
        sessions,
        permissions,
        record,
        project,
        checkout,
        prompt,
        model.map(str::to_string),
        timeouts,
        sink,
        None,
    )
}

/// Discover the model catalog one registered agent offers for a project
/// checkout. Read-only: no session is created and no transcript is written.
///
/// The agent is spawned under the project's stored sandbox settings, exactly
/// like an unbound prompt turn. The controller-level entry point
/// (`Controller::discover_acp_models`) adds profile restrictions, the
/// checkout claim and the resource admission of a real turn on top of the
/// same lower-level driver.
pub fn discover_model_catalog(
    board: &crate::board::Board,
    record: &AcpAgentRecord,
    project: &str,
    checkout: &Path,
    timeouts: &AcpTimeouts,
) -> Result<AcpModelCatalog, String> {
    let settings = board.project_settings(project).map_err(|e| e.to_string())?;
    let sandbox = crate::sandbox::Sandbox {
        settings,
        agent: Some(record.name.clone()),
        ..Default::default()
    };
    discover_with_sandbox(record, checkout, &sandbox, timeouts, None)
}

/// Run the bounded discovery negotiation: `initialize`, then `session/load`
/// for a bound session or `session/new` otherwise, and the teardown ladder.
/// The catalog comes from the agent's v1 `configOptions`; an agent without a
/// model selector falls back to the legacy `models.availableModels` object
/// of the raw response. The checkout is mounted read-only: discovery never
/// lets the agent write, and no tool permission is ever granted.
fn discover_with_sandbox(
    record: &AcpAgentRecord,
    checkout: &Path,
    sandbox: &crate::sandbox::Sandbox,
    timeouts: &AcpTimeouts,
    resume: Option<String>,
) -> Result<AcpModelCatalog, String> {
    record.validate()?;
    if !checkout.is_dir() {
        return Err(format!("checkout {} does not exist", checkout.display()));
    }
    let mut read_only = sandbox.clone();
    read_only.read_only = true;
    let sandbox = read_only.prepare_command(
        &record.command,
        &record.args.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    if let Some(permit) = &sandbox.resource_permit {
        permit.before_spawn().map_err(str::to_owned)?;
    }
    let secret_values: Vec<(String, String)> = record
        .env_names
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|value| (name.clone(), value)))
        .collect();
    let secrets: Vec<(&str, &str)> = secret_values
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let (mut child, _plan) = sandbox.spawn(checkout, &record.command, &record.args, &secrets)?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "the agent has no stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "the agent has no stdout".to_string())?;
    let (writer_tx, writer_rx) = mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        let mut stdin = stdin;
        while let Ok(Some(line)) = writer_rx.recv() {
            if stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.flush())
                .is_err()
            {
                break;
            }
        }
    });
    // The reader tees the raw response lines: the typed schema drops the
    // legacy `models` object, so the fallback needs the wire copy.
    let (line_tx, line_rx) = futures_channel::mpsc::unbounded::<io::Result<String>>();
    let legacy = std::sync::Arc::new(std::sync::Mutex::new(None::<Value>));
    let legacy_for_reader = legacy.clone();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut lines = BufReader::new(stdout.take(8 * 1024 * 1024)).lines();
        while let Some(Ok(line)) = lines.next() {
            if line.contains("availableModels") {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if let Some(models) = value.get("result").and_then(|r| r.get("models")) {
                        *legacy_for_reader.lock().unwrap() = Some(models.clone());
                    }
                }
            }
            if line_tx.unbounded_send(Ok(line)).is_err() {
                break;
            }
        }
    });
    let bridge = Lines::new(StdinWriter { tx: writer_tx }, line_rx);
    let masked = redact::Secrets::new(secrets.iter().map(|(_, value)| *value));
    let result = discovery_connection(bridge, timeouts, checkout, legacy, resume)
        .map_err(|err| masked.text(&err))
        .and_then(|catalog| mask_catalog(&masked, catalog));
    // Teardown ladder, identical to a prompt turn: the connection already
    // closed the agent's stdin; give it a bounded moment, then kill it.
    let exited = wait_for_exit(&mut child, TEARDOWN_WAIT);
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Mask the text of a catalog. A model with a masked ID is left out, because
/// the agent would not accept the masked value.
fn mask_catalog(
    secrets: &redact::Secrets,
    mut catalog: AcpModelCatalog,
) -> Result<AcpModelCatalog, String> {
    let offered = !catalog.models.is_empty();
    catalog
        .models
        .retain(|model| secrets.text(&model.id) == model.id);
    if offered && catalog.models.is_empty() {
        return Err("Each model ID of this agent holds the value of a declared variable.".into());
    }
    for model in &mut catalog.models {
        model.name = secrets.text(&model.name);
        model.description = model.description.take().map(|text| secrets.text(&text));
    }
    catalog.current_model_id = catalog
        .current_model_id
        .filter(|id| secrets.text(id) == *id);
    Ok(catalog)
}

fn discovery_connection(
    bridge: Lines<StdinWriter, futures_channel::mpsc::UnboundedReceiver<io::Result<String>>>,
    timeouts: &AcpTimeouts,
    checkout: &Path,
    legacy: std::sync::Arc<std::sync::Mutex<Option<Value>>>,
    resume: Option<String>,
) -> Result<AcpModelCatalog, String> {
    (|| -> Result<AcpModelCatalog, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("build the ACP runtime: {err}"))?;
        rt.block_on(
            Client
                .v1()
                .connect_with(bridge, |connection: AgentConnection| {
                    let timeouts = timeouts.clone();
                    let checkout = checkout.to_path_buf();
                    let legacy = legacy.clone();
                    let resume = resume.clone();
                    async move {
                        let initialized = tokio::time::timeout(
                            timeouts.initialize,
                            connection
                                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                                .block_task(),
                        )
                        .await
                        .map_err(|_| internal("initialize timed out"))?
                        .map_err(|err| internal(format!("initialize failed: {err}")))?;
                        if initialized.protocol_version != ProtocolVersion::V1 {
                            return Err(internal(format!(
                                "the agent selected protocol version {:?}",
                                initialized.protocol_version
                            )));
                        }
                        // A bound session is discovered through session/load,
                        // never through an unrelated session/new.
                        let config_options = if let Some(remote) = resume {
                            if !initialized.agent_capabilities.load_session {
                                return Err(internal(
                                    "The ACP agent no longer supports session/load.",
                                ));
                            }
                            let loaded = tokio::time::timeout(
                                timeouts.initialize,
                                connection
                                    .send_request(
                                        agent_client_protocol::v1::schema::LoadSessionRequest::new(
                                            remote, checkout,
                                        ),
                                    )
                                    .block_task(),
                            )
                            .await
                            .map_err(|_| internal("session/load timed out"))?
                            .map_err(|e| internal(format!("session/load failed: {e}")))?;
                            loaded.config_options
                        } else {
                            let created = tokio::time::timeout(
                                timeouts.initialize,
                                connection
                                    .send_request(NewSessionRequest::new(checkout))
                                    .block_task(),
                            )
                            .await
                            .map_err(|_| internal("session/new timed out"))?
                            .map_err(|err| internal(format!("session/new failed: {err}")))?;
                            created.config_options
                        };
                        if let Some(options) = config_options.as_deref() {
                            if let Some(catalog) = catalog_from_options(options) {
                                return Ok(catalog);
                            }
                        }
                        let captured = legacy.lock().unwrap().clone();
                        match captured.as_ref().and_then(legacy_catalog) {
                            Some(catalog) => Ok(catalog),
                            None => Err(internal("The agent reports no model catalog.")),
                        }
                    }
                }),
        )
        .map_err(|err| err.to_string())
    })()
}

#[allow(clippy::too_many_arguments)]
fn drive(
    board: &crate::board::Board,
    sessions: &SessionRegistry,
    permissions: &PermissionStore,
    record: &AcpAgentRecord,
    project: &str,
    checkout: &Path,
    prompt: &str,
    model: Option<String>,
    timeouts: &AcpTimeouts,
    mut sink: Option<&mut dyn FnMut(ChatEvent)>,
    bound: Option<BoundTurn<'_>>,
) -> Result<TurnOutcome, String> {
    record.validate()?;
    if !checkout.is_dir() {
        return Err(format!("checkout {} does not exist", checkout.display()));
    }

    // 1. The recorded session and the user prompt it is attributed to.
    let session = if let Some(bound) = &bound {
        bound.session.clone()
    } else {
        sessions
            .create(&record.name, project, prompt)
            .map_err(|err| err.to_string())?
    };
    let cancel = crate::subagents::Cancellation::new(sessions, &session.id);
    sessions
        .append(&session.id, "user", prompt)
        .map_err(|err| err.to_string())?;
    emit(
        &mut sink,
        ChatEvent::SessionStarted {
            session_id: session.id.clone(),
            message_index: None,
        },
    );

    // Spawn under the project sandbox policy. Environment values are read
    // by name from the controller environment at this moment and never stored.
    let settings = board
        .project_settings(project)
        .map_err(|err| err.to_string())?;
    let sandbox = bound
        .as_ref()
        .map(|b| b.sandbox.clone())
        .unwrap_or(crate::sandbox::Sandbox {
            settings,
            agent: Some(record.name.clone()),
            ..Default::default()
        });
    let sandbox = sandbox.prepare_command(
        &record.command,
        &record.args.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    if let Some(permit) = &sandbox.resource_permit {
        permit.before_spawn().map_err(str::to_owned)?;
    }
    let before = git_snapshot(checkout, &sandbox);
    if cancel.stopped() {
        return Err("Session stopped before starting the ACP agent.".into());
    }
    let secret_values: Vec<(String, String)> = record
        .env_names
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|value| (name.clone(), value)))
        .collect();
    let secrets: Vec<(&str, &str)> = secret_values
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let (mut child, plan) = sandbox.spawn(checkout, &record.command, &record.args, &secrets)?;
    let masked = redact::Secrets::new(secrets.iter().map(|(_, value)| *value));
    let unconfined = plan.unconfined_reason().map(str::to_string);
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "the agent has no stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "the agent has no stdout".to_string())?;

    // 4. Bridge the child's stdio into the SDK's line transport. The reader
    // thread feeds an unbounded channel (the incoming stream); the writer
    // thread drains a channel the SDK sink writes into (dropping its stdin on
    // close is the ACP shutdown signal).
    let (writer_tx, writer_rx) = mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        let mut stdin = stdin;
        while let Ok(Some(line)) = writer_rx.recv() {
            if stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.flush())
                .is_err()
            {
                break;
            }
        }
    });
    let (line_tx, line_rx) = futures_channel::mpsc::unbounded::<io::Result<String>>();
    // The reader tees the raw response lines: the typed schema drops the
    // legacy `models` object, so a legacy model selection needs the wire copy.
    let legacy = std::sync::Arc::new(std::sync::Mutex::new(None::<Value>));
    let legacy_for_reader = legacy.clone();
    std::thread::spawn(move || {
        // Bound the entire turn, including a peer that never emits a newline.
        use std::io::Read;
        let mut lines = BufReader::new(stdout.take(8 * 1024 * 1024)).lines();
        while let Some(Ok(line)) = lines.next() {
            if line.contains("availableModels") {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if let Some(models) = value.get("result").and_then(|r| r.get("models")) {
                        *legacy_for_reader.lock().unwrap() = Some(models.clone());
                    }
                }
            }
            if line_tx.unbounded_send(Ok(line)).is_err() {
                break;
            }
        }
    });

    // 5. The connection thread runs the SDK client; this thread stays the
    // synchronous driver that owns the sink, the approvals and the transcript.
    let (updates_tx, updates_rx) = mpsc::channel::<DriverMsg>();
    let bridge = Lines::new(StdinWriter { tx: writer_tx }, line_rx);
    let timeouts_for_task = timeouts.clone();
    let checkout_for_task = checkout.to_path_buf();
    let prompt_for_task = prompt.to_string();
    let resume = bound.as_ref().and_then(|b| b.remote.clone());
    let stop = cancel.clone();
    let permit = sandbox.resource_permit.clone();
    let model_for_task = model.clone();
    let legacy_for_task = legacy.clone();
    let before_prompt = bound.as_ref().and_then(|b| b.before_prompt.clone());
    let connection = std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            connection_task(
                bridge,
                updates_tx.clone(),
                &timeouts_for_task,
                &checkout_for_task,
                &prompt_for_task,
                resume,
                stop,
                permit,
                model_for_task,
                legacy_for_task,
                before_prompt,
            )
        }));
        let finished = match result {
            Ok(result) => result,
            Err(_) => Err("the ACP connection panicked".to_string()),
        };
        let _ = updates_tx.send(DriverMsg::Finished(finished));
    });

    // 6. The driver loop: forward updates, answer approvals, record the turn.
    let mut state = TurnState {
        sessions,
        session_id: &session.id,
        record_name: &record.name,
        permissions,
        timeouts,
        approval: ToolApproval::default(),
        assistant_text: String::new(),
        tool_names: std::collections::HashMap::new(),
        agent_info: None,
        cancel: &cancel,
        profile: bound.as_ref().map(|b| b.profile),
        project,
        permit: sandbox.resource_permit.as_deref(),
        secrets: &masked,
        record_updates: bound.is_some(),
        held: None,
    };
    let mut turn_end: TurnEnd;
    let mut opened = false;
    loop {
        let message = match updates_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(message) => message,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Before session/new or load returns there is no remote id
                // to cancel. Terminate the pending handshake directly.
                if !opened
                    && (cancel.stopped()
                        || sandbox
                            .resource_permit
                            .as_ref()
                            .and_then(|p| p.stop_reason())
                            .is_some())
                {
                    let _ = child.kill();
                    turn_end = TurnEnd::Stopped("ACP initialization stopped.".into());
                    break;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                turn_end = TurnEnd::Stopped("the ACP connection stopped".to_string());
                break;
            }
        };
        match message {
            DriverMsg::Opened(remote, supported) => {
                opened = true;
                if let Some(b) = &bound {
                    if supported && b.remote.is_none() {
                        if let Err(e) = b.registry.bind(&session.id, &b.binding, &remote) {
                            let _ = sessions.append(&session.id, "acp_error", &e);
                        }
                    }
                    let _ = sessions.append(
                        &session.id,
                        "acp_session",
                        &json!({"load_session":supported}).to_string(),
                    );
                }
            }
            DriverMsg::Initialized(agent_info) => {
                state.agent_info = agent_info.map(|info| masked.value(info))
            }
            DriverMsg::Update(notification) => state.handle_update(&mut sink, notification),
            DriverMsg::Permission(mut pending) => {
                state.flush(&mut sink);
                pending.redact(&masked);
                let decision = decide_permission(&mut state, &mut sink, &pending);
                let _ = pending.reply.send(decision);
            }
            DriverMsg::Finished(result) => {
                turn_end = match result {
                    Ok(stop) => TurnEnd::Completed(stop),
                    Err(err) => TurnEnd::Failed(err),
                };
                break;
            }
        }
    }
    if matches!(turn_end, TurnEnd::Completed(_)) && connection.join().is_err() {
        turn_end = TurnEnd::Failed("the ACP connection failed".to_string());
    }

    // 7. Teardown ladder: the connection already closed the agent's stdin
    // (EOF); give it a bounded moment to exit, then kill it.
    let exited = wait_for_exit(&mut child, TEARDOWN_WAIT);
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
    }

    // 8. Record the turn: assistant text, then the Git reconciliation.
    state.flush(&mut sink);
    if !state.assistant_text.is_empty() {
        let _ = state.sessions.append(
            state.session_id,
            "assistant",
            &masked.text(&state.assistant_text),
        );
    }
    let reconciliation = reconcile(checkout, &before, &sandbox, &masked);
    let entry = json!({
        "name": "acp_git_reconciliation",
        "repository": reconciliation.repository,
        "head_before": reconciliation.head_before,
        "head_after": reconciliation.head_after,
        "changed_files": reconciliation.changed_files,
        "diff": reconciliation.diff,
        "diff_truncated": reconciliation.diff_truncated,
        "note": reconciliation.note,
    });
    state
        .sessions
        .append(state.session_id, "acp_git", &entry.to_string())
        .map_err(|e| e.to_string())?;
    emit(&mut sink, ChatEvent::SessionEnded);

    // The turn is over: the agent exited and reconciliation is recorded. Free
    // the checkout before the terminal status flip so a client that observes
    // the final status can start its next turn in this checkout.
    if let Some(release) = bound.as_ref().and_then(|b| b.release.as_ref()) {
        release();
    }
    match turn_end {
        TurnEnd::Completed(stop) => {
            // Only `end_turn` is a finished turn.
            let status = if stop == "end_turn" {
                SessionStatus::Completed
            } else {
                let _ = state.sessions.append(
                    state.session_id,
                    "system",
                    &format!(
                        "The external agent stopped before it finished (stop reason: {}).",
                        masked.text(&stop)
                    ),
                );
                SessionStatus::Failed
            };
            let _ = state.sessions.set_status(state.session_id, status);
            Ok(TurnOutcome {
                session_id: session.id.clone(),
                stop_reason: stop,
                agent_info: state.agent_info,
                git: reconciliation,
                unconfined,
            })
        }
        TurnEnd::Failed(err) => {
            let _ = state
                .sessions
                .set_status(state.session_id, SessionStatus::Failed);
            Err(masked.text(&err))
        }
        TurnEnd::Stopped(reason) => {
            let _ = state
                .sessions
                .set_status(state.session_id, SessionStatus::Failed);
            Err(reason)
        }
    }
}

/// How an outbound turn ended, before the outcome is recorded.
enum TurnEnd {
    /// The agent answered the prompt; carries the stop reason.
    Completed(String),
    /// The turn failed; carries the reason.
    Failed(String),
    /// The connection stopped without a result.
    Stopped(String),
}

/// Bounded wait for the agent process to exit after its stdin closed.
const TEARDOWN_WAIT: Duration = Duration::from_secs(2);

/// The worker child is a std process on Unix and a confined-process shim on
/// Windows; both expose `try_wait`, so the loop is identical.
#[cfg(not(windows))]
fn wait_for_exit(child: &mut std::process::Child, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => return false,
        }
    }
}

#[cfg(windows)]
fn wait_for_exit(child: &mut crate::windows_isolation::ConfinedChild, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => return false,
        }
    }
}

fn emit(sink: &mut Option<&mut dyn FnMut(ChatEvent)>, event: ChatEvent) {
    if let Some(sink) = sink {
        sink(event);
    }
}

// ---------------------------------------------------------------------------
// Connection task (SDK client role on the bridged stdio)
// ---------------------------------------------------------------------------

type AgentConnection = agent_client_protocol::v1::ConnectionTo<Agent>;

#[derive(Debug)]
enum DriverMsg {
    Opened(String, bool),
    /// `agent_info` captured at `initialize`, if the agent sent one.
    Initialized(Option<Value>),
    Update(SessionNotification),
    Permission(PendingPermission),
    /// `Ok(stop_reason)` when the turn completed; otherwise the failure.
    Finished(Result<String, String>),
}

/// One `session/request_permission` request, forwarded to the driver thread.
#[derive(Debug)]
struct PendingPermission {
    tool_call_id: String,
    title: String,
    name: Option<String>,
    kind: String,
    raw_input: Option<Value>,
    /// `(option_id, kind)` pairs exactly as the agent offered them.
    options: Vec<(String, String)>,
    reply: Sender<PermissionDecision>,
}

#[derive(Debug, Clone)]
enum PermissionDecision {
    /// Select the offered option with this id.
    Selected(String),
    /// Fail closed: cancel the request without a selection.
    Cancelled,
}

fn connection_task(
    bridge: Lines<StdinWriter, futures_channel::mpsc::UnboundedReceiver<io::Result<String>>>,
    updates_tx: Sender<DriverMsg>,
    timeouts: &AcpTimeouts,
    checkout: &Path,
    prompt: &str,
    resume: Option<String>,
    cancel: crate::subagents::Cancellation,
    permit: Option<std::sync::Arc<crate::resource_guard::Permit>>,
    model: Option<String>,
    legacy: std::sync::Arc<std::sync::Mutex<Option<Value>>>,
    before_prompt: Option<std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
) -> Result<String, String> {
    (|| -> Result<String, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("build the ACP runtime: {err}"))?;
        let live_session = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
        let notification_id = live_session.clone();
        let permission_id = live_session.clone();
        let notification_updates = updates_tx.clone();
        let builder = Client.v1().on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if notification_id.get() == Some(&notification.session_id.to_string()) {
                    let _ = notification_updates.send(DriverMsg::Update(notification));
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        );
        let permission_updates = updates_tx.clone();
        let builder = builder.on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                if permission_id.get() != Some(&request.session_id.to_string()) {
                    return responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                }
                let (reply_tx, reply_rx) = mpsc::channel();
                let pending = pending_permission(request, reply_tx);
                if permission_updates
                    .send(DriverMsg::Permission(pending))
                    .is_err()
                {
                    let _ = responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                    return Ok(());
                }
                // The dispatch loop blocks here by design: the agent is
                // waiting for this answer and nothing else may overtake it.
                loop {
                    match reply_rx.try_recv() {
                        Ok(PermissionDecision::Selected(option_id)) => {
                            let _ = responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                                    option_id,
                                )),
                            ));
                            return Ok(());
                        }
                        Ok(PermissionDecision::Cancelled) | Err(TryRecvError::Disconnected) => {
                            let _ = responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            ));
                            return Ok(());
                        }
                        Err(TryRecvError::Empty) => {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    }
                }
            },
            agent_client_protocol::on_receive_request!(),
        );
        let outcome = rt.block_on(builder.connect_with(bridge, |connection: AgentConnection| {
            let updates = updates_tx.clone();
            let timeouts = timeouts.clone();
            async move {
                // Phase 1: initialize, pinned to protocol version 1.
                let initialized = tokio::time::timeout(
                    timeouts.initialize,
                    connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task(),
                )
                .await
                .map_err(|_| internal("initialize timed out"))?
                .map_err(|err| internal(format!("initialize failed: {err}")))?;
                if initialized.protocol_version != ProtocolVersion::V1 {
                    return Err(internal(format!(
                        "the agent selected protocol version {:?}",
                        initialized.protocol_version
                    )));
                }
                let agent_info = initialized
                    .agent_info
                    .map(|info| serde_json::to_value(info).unwrap_or(Value::Null));
                let _ = updates.send(DriverMsg::Initialized(agent_info));

                // Phase 2: one session, rooted at the project checkout. The
                // agent's config options (if any) gate model selection below.
                let supports_load = initialized.agent_capabilities.load_session;
                let config_options: Option<Vec<SessionConfigOption>>;
                let session_id = if let Some(remote) = resume {
                    if !supports_load {
                        return Err(internal("The ACP agent no longer supports session/load."));
                    }
                    let loaded = tokio::time::timeout(
                        timeouts.initialize,
                        connection
                            .send_request(
                                agent_client_protocol::v1::schema::LoadSessionRequest::new(
                                    remote.clone(),
                                    checkout,
                                ),
                            )
                            .block_task(),
                    )
                    .await
                    .map_err(|_| internal("session/load timed out"))?
                    .map_err(|e| internal(format!("session/load failed: {e}")))?;
                    config_options = loaded.config_options;
                    remote.into()
                } else {
                    let created = tokio::time::timeout(
                        timeouts.initialize,
                        connection
                            .send_request(NewSessionRequest::new(checkout.to_path_buf()))
                            .block_task(),
                    )
                    .await
                    .map_err(|_| internal("session/new timed out"))?
                    .map_err(|err| internal(format!("session/new failed: {err}")))?;
                    config_options = created.config_options;
                    created.session_id
                };
                let _ = live_session.set(session_id.to_string());
                let _ = updates.send(DriverMsg::Opened(session_id.to_string(), supports_load));

                // A requested model is set through the matching protocol and
                // must be confirmed by the agent before the prompt runs. A
                // stale, rejected or unconfirmed choice fails the turn.
                if let Some(requested) = model.as_deref() {
                    select_model_for_turn(
                        &connection,
                        session_id.clone(),
                        config_options.as_deref().unwrap_or(&[]),
                        &legacy,
                        requested,
                        timeouts.initialize,
                    )
                    .await?;
                }

                // Phase 3: exactly one prompt turn.
                if let Some(before) = &before_prompt {
                    before().map_err(internal)?;
                }
                let turn = connection.send_request(PromptRequest::new(
                    session_id.clone(),
                    vec![ContentBlock::Text(TextContent::new(prompt))],
                ));
                let mut turn = std::pin::pin!(turn.block_task());
                let deadline = Instant::now() + timeouts.prompt;
                let response = loop {
                    if cancel.stopped()
                        || permit.as_ref().and_then(|p| p.stop_reason()).is_some()
                        || Instant::now() >= deadline
                    {
                        break None;
                    }
                    if let Ok(result) =
                        tokio::time::timeout(Duration::from_millis(50), &mut turn).await
                    {
                        break Some(result);
                    }
                };
                match response {
                    Some(Ok(response)) => Ok(stop_reason_name(response.stop_reason)),
                    Some(Err(err)) => Err(internal(format!("prompt failed: {err}"))),
                    None => {
                        // Fail-closed stop: cancel the turn, then let the
                        // shutdown ladder run. The error path of the line
                        // transport does not drain outgoing messages, so give
                        // the transport a bounded moment to write the
                        // cancellation before the connection unwinds.
                        let _ = connection.send_notification(CancelNotification::new(session_id));
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        if cancel.stopped() {
                            Ok("cancelled".into())
                        } else {
                            Err(internal(
                                permit
                                    .as_ref()
                                    .and_then(|p| p.stop_reason())
                                    .unwrap_or("prompt timed out"),
                            ))
                        }
                    }
                }
            }
        }));
        outcome.map_err(|err| err.to_string())
    })()
}

/// Validate one requested model against the agent's catalog and set it
/// through the protocol the agent actually advertises: the v1
/// `session/set_config_option` when a model selector exists, otherwise the
/// legacy `session/set_model`. Every failure mode is closed: no catalog, a
/// stale choice, a rejected set or an unconfirmed current value all fail the
/// turn; there is no silent fallback to another model.
async fn select_model_for_turn(
    connection: &AgentConnection,
    session_id: agent_client_protocol::v1::schema::SessionId,
    options: &[SessionConfigOption],
    legacy: &std::sync::Arc<std::sync::Mutex<Option<Value>>>,
    requested: &str,
    timeout: Duration,
) -> Result<(), Error> {
    if let Some(selector) = model_selector(options) {
        if !selector.models.iter().any(|model| model.id == requested) {
            return Err(internal(format!(
                "Model '{requested}' is not offered by this agent."
            )));
        }
        let response = tokio::time::timeout(
            timeout,
            connection
                .send_request(SetSessionConfigOptionRequest::new(
                    session_id,
                    selector.config_id.clone(),
                    SessionConfigOptionValue::value_id(requested.to_string()),
                ))
                .block_task(),
        )
        .await
        .map_err(|_| internal("session/set_config_option timed out"))?
        .map_err(|err| internal(format!("the model selection was rejected: {err}")))?;
        return match model_selector(&response.config_options) {
            Some(selector) if selector.current == requested => Ok(()),
            _ => Err(internal("The agent did not confirm the model selection.")),
        };
    }
    // Legacy agent: the catalog came from the raw models object the typed
    // schema drops, so the selection goes through session/set_model and the
    // acknowledgment must confirm the advertised id.
    let captured = legacy.lock().unwrap().clone();
    let catalog = captured
        .as_ref()
        .and_then(legacy_catalog)
        .ok_or_else(|| internal("The agent offers no model selector for this session."))?;
    if !catalog.models.iter().any(|model| model.id == requested) {
        return Err(internal(format!(
            "Model '{requested}' is not offered by this agent."
        )));
    }
    let request = agent_client_protocol::UntypedMessage::new(
        "session/set_model",
        json!({"sessionId": session_id.to_string(), "modelId": requested}),
    )
    .map_err(|err| internal(format!("encode session/set_model: {err}")))?;
    let response = tokio::time::timeout(timeout, connection.send_request(request).block_task())
        .await
        .map_err(|_| internal("session/set_model timed out"))?
        .map_err(|err| internal(format!("the model selection was rejected: {err}")))?;
    // An acknowledgment that restates the models must confirm the choice; an
    // empty acknowledgment counts as success.
    match response.get("models").and_then(|m| m.get("currentModelId")) {
        None => Ok(()),
        Some(current) if current.as_str() == Some(requested) => Ok(()),
        _ => Err(internal("The agent did not confirm the model selection.")),
    }
}

fn internal(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::INTERNAL_ERROR, message.into())
}

fn pending_permission(
    request: RequestPermissionRequest,
    reply: Sender<PermissionDecision>,
) -> PendingPermission {
    let fields = &request.tool_call.fields;
    PendingPermission {
        tool_call_id: request.tool_call.tool_call_id.to_string(),
        title: fields.title.clone().unwrap_or_default(),
        name: fields.name.clone(),
        kind: fields
            .kind
            .and_then(|kind| serde_tag(&kind))
            .unwrap_or_else(|| "other".to_string()),
        raw_input: fields.raw_input.clone(),
        options: request
            .options
            .iter()
            .map(|option| {
                (
                    option.option_id.to_string(),
                    serde_tag(&option.kind).unwrap_or_else(|| "other".to_string()),
                )
            })
            .collect(),
        reply,
    }
}

fn serde_tag<T: serde::Serialize>(value: &T) -> Option<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
}

fn stop_reason_name(reason: agent_client_protocol::v1::schema::StopReason) -> String {
    serde_tag(&reason).unwrap_or_else(|| "other".to_string())
}

// ---------------------------------------------------------------------------
// Update capture and approval decisions (driver thread)
// ---------------------------------------------------------------------------

struct TurnState<'a> {
    cancel: &'a crate::subagents::Cancellation,
    permit: Option<&'a crate::resource_guard::Permit>,
    project: &'a str,
    profile: Option<&'a crate::profiles::Profile>,
    sessions: &'a SessionRegistry,
    session_id: &'a str,
    record_name: &'a str,
    permissions: &'a PermissionStore,
    timeouts: &'a AcpTimeouts,
    approval: ToolApproval,
    assistant_text: String,
    tool_names: std::collections::HashMap<String, String>,
    agent_info: Option<Value>,
    secrets: &'a redact::Secrets,
    /// Card and chat sessions also keep each raw update.
    record_updates: bool,
    held: Option<HeldMessage>,
}

/// The streamed message that is in progress.
struct HeldMessage {
    kind: &'static str,
    /// The last update of this message, without its text.
    update: Value,
    text: redact::Held,
}

impl PendingPermission {
    fn redact(&mut self, secrets: &redact::Secrets) {
        self.tool_call_id = secrets.text(&self.tool_call_id);
        self.title = secrets.text(&self.title);
        self.name = self.name.take().map(|name| secrets.text(&name));
        self.raw_input = self.raw_input.take().map(|input| secrets.value(input));
    }
}

impl TurnState<'_> {
    fn record_update(&self, update: &Value) {
        if self.record_updates {
            let _ = self
                .sessions
                .append(self.session_id, "acp_update", &update.to_string());
        }
    }

    /// Show one settled piece of a streamed message.
    fn show(
        &self,
        sink: &mut Option<&mut dyn FnMut(ChatEvent)>,
        kind: &str,
        mut update: Value,
        piece: String,
    ) {
        if piece.is_empty() {
            return;
        }
        update["content"]["text"] = Value::String(piece.clone());
        self.record_update(&update);
        match kind {
            "agent_message_chunk" => emit(sink, ChatEvent::Delta(piece)),
            "agent_thought_chunk" => emit(sink, ChatEvent::Thinking(piece)),
            _ => {}
        }
    }

    /// End the message in progress.
    fn flush(&mut self, sink: &mut Option<&mut dyn FnMut(ChatEvent)>) {
        if let Some(mut held) = self.held.take() {
            let piece = held.text.flush(self.secrets);
            self.show(sink, held.kind, held.update, piece);
        }
    }

    fn chunk(
        &mut self,
        sink: &mut Option<&mut dyn FnMut(ChatEvent)>,
        kind: &'static str,
        update: Value,
        text: &str,
    ) {
        if self.held.as_ref().is_some_and(|held| held.kind != kind) {
            self.flush(sink);
        }
        let held = self.held.get_or_insert_with(|| HeldMessage {
            kind,
            update: Value::Null,
            text: Default::default(),
        });
        let piece = held.text.push(self.secrets, text);
        let update = self.secrets.value(update);
        held.update = update.clone();
        self.show(sink, kind, update, piece);
    }

    fn handle_update(
        &mut self,
        sink: &mut Option<&mut dyn FnMut(ChatEvent)>,
        notification: SessionNotification,
    ) {
        use agent_client_protocol::v1::schema::SessionUpdate;
        let raw = json!(notification.update);
        let streamed = match &notification.update {
            SessionUpdate::AgentMessageChunk(chunk) => Some(("agent_message_chunk", chunk)),
            SessionUpdate::AgentThoughtChunk(chunk) => Some(("agent_thought_chunk", chunk)),
            SessionUpdate::UserMessageChunk(chunk) => Some(("user_message_chunk", chunk)),
            _ => None,
        };
        if let Some((kind, chunk)) = streamed {
            if let Some(text) = text_of(chunk.content.clone()) {
                if kind == "agent_message_chunk" {
                    self.assistant_text.push_str(&text);
                }
                self.chunk(sink, kind, raw, &text);
                return;
            }
        }
        // A tool call or a plan ends the message. Other updates can arrive
        // between two chunks of one message.
        if matches!(
            notification.update,
            SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_) | SessionUpdate::Plan(_)
        ) {
            self.flush(sink);
        }
        self.record_update(&self.secrets.value(raw));
        match notification.update {
            agent_client_protocol::v1::schema::SessionUpdate::ToolCall(call) => {
                let id = self.secrets.text(&call.tool_call_id.to_string());
                let name = call.name.clone().unwrap_or_else(|| call.title.clone());
                let name = self.secrets.text(&name);
                if !name.is_empty() {
                    self.tool_names.insert(id.clone(), name.clone());
                }
                emit(
                    sink,
                    ChatEvent::ToolCall {
                        id,
                        name,
                        arguments: self
                            .secrets
                            .value(call.raw_input.clone().unwrap_or(Value::Null)),
                    },
                );
            }
            agent_client_protocol::v1::schema::SessionUpdate::ToolCallUpdate(update) => {
                let id = self.secrets.text(&update.tool_call_id.to_string());
                if let Some(name) = update.fields.name.clone() {
                    self.tool_names.insert(id.clone(), self.secrets.text(&name));
                }
                match update.fields.status {
                    Some(agent_client_protocol::v1::schema::ToolCallStatus::Completed)
                    | Some(agent_client_protocol::v1::schema::ToolCallStatus::Failed) => {
                        let failed = update.fields.status
                            == Some(agent_client_protocol::v1::schema::ToolCallStatus::Failed);
                        let output = self
                            .secrets
                            .text(&tool_output_text(update.fields.content.as_deref()));
                        let name = self
                            .tool_names
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| format!("acp-tool-{id}"));
                        emit(
                            sink,
                            ChatEvent::ToolResult {
                                id: id.clone(),
                                name: name.clone(),
                                output: output.clone(),
                                resource_wait: None,
                            },
                        );
                        let entry = json!({
                            "name": name,
                            "tool_call_id": id,
                            "status": if failed { "failed" } else { "completed" },
                            "output": output,
                        });
                        let _ = self
                            .sessions
                            .append(self.session_id, "tool", &entry.to_string());
                    }
                    _ => {
                        emit(
                            sink,
                            ChatEvent::ToolProgress(format!("tool call {id} is running")),
                        );
                    }
                }
            }
            agent_client_protocol::v1::schema::SessionUpdate::Plan(plan) => {
                if let Ok(value) = serde_json::to_value(&plan) {
                    emit(sink, ChatEvent::Plan(self.secrets.value(value)));
                }
            }
            // UserMessageChunk, mode/config/usage and the unstable updates have
            // no ChatEvent mapping in slice 1.
            _ => {}
        }
    }
}

/// Text of a content block, when it is plain text. Other blocks (images,
/// resources) carry no chat text in slice 1.
fn text_of(block: agent_client_protocol::v1::schema::ContentBlock) -> Option<String> {
    match block {
        agent_client_protocol::v1::schema::ContentBlock::Text(text) => Some(text.text),
        _ => None,
    }
}

fn tool_output_text(
    content: Option<&[agent_client_protocol::v1::schema::ToolCallContent]>,
) -> String {
    let Some(content) = content else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in content {
        match item {
            agent_client_protocol::v1::schema::ToolCallContent::Content(content) => {
                if let agent_client_protocol::v1::schema::ContentBlock::Text(text) =
                    &content.content
                {
                    parts.push(text.text.clone());
                }
            }
            other => {
                if let Ok(value) = serde_json::to_string(other) {
                    parts.push(value);
                }
            }
        }
    }
    parts.join("\n")
}

/// Map one ACP permission request onto the harness approval machinery.
///
/// A saved `Allow` policy auto-approves once (selecting the offered
/// `allow_once` option by kind, never `allow_always`); a saved `Deny` rejects
/// once. `Ask` — and the absence of any saved policy — opens the operator
/// inbox with an exact-request binding and waits for the decision; a decision
/// that does not arrive fails closed (deny).
fn decide_permission(
    state: &mut TurnState<'_>,
    sink: &mut Option<&mut dyn FnMut(ChatEvent)>,
    pending: &PendingPermission,
) -> PermissionDecision {
    let pick = |kind: &str| {
        pending
            .options
            .iter()
            .find(|(_, option_kind)| option_kind == kind)
            .map(|(option_id, _)| option_id.clone())
    };
    let cancel = || PermissionDecision::Cancelled;

    // Tool identity: the programmatic name when the agent sends one, else the
    // title, else the kind. The exact-request binding hashes the whole
    // request, including the tool_call_id, so one approval never covers a
    // different request.
    let tool = pending
        .name
        .clone()
        .or_else(|| (!pending.title.is_empty()).then(|| pending.title.clone()))
        .unwrap_or_else(|| format!("acp-{}", pending.kind));
    let binding = json!({
        "session":state.session_id,
        "request":uuid::Uuid::new_v4().to_string(),
        "tool_call_id": pending.tool_call_id,
        "name": pending.name,
        "title": pending.title,
        "kind": pending.kind,
        "raw_input": pending.raw_input,
    });
    let arguments_hash = crate::types::revision_of(binding.to_string().as_bytes());

    // Saved policy first; an unsaved agent defaults to Ask (the inbox), never
    // to a silent deny or allow.
    if state.cancel.stopped() || state.profile.is_some_and(|p| !p.tool_available(&tool)) {
        return cancel();
    }
    // ACP tool arguments have no standard path/command schema. Apply the
    // most restrictive applicable resource ceiling rather than guessing.
    let ceiling = |set: &crate::tool_permissions::PermissionSet| {
        if set.accepts_ceiling(state.project, &tool, ToolPermission::Allow) {
            ToolPermission::Allow
        } else if set.accepts_ceiling(state.project, &tool, ToolPermission::Ask) {
            ToolPermission::Ask
        } else {
            ToolPermission::Deny
        }
    };
    let mut verdict = match state.permissions.saved(state.record_name) {
        Ok(true) => state
            .permissions
            .get(state.record_name)
            .ok()
            .map(|set| ceiling(&set))
            .unwrap_or(ToolPermission::Ask),
        _ => ToolPermission::Ask,
    };
    if let Some(profile) = state.profile.filter(|p| p.specialist()) {
        match ceiling(&profile.config.permissions) {
            ToolPermission::Deny => verdict = ToolPermission::Deny,
            ToolPermission::Ask if verdict == ToolPermission::Allow => {
                verdict = ToolPermission::Ask
            }
            _ => {}
        }
    }
    match verdict {
        ToolPermission::Allow => {
            return pick("allow_once")
                .map(PermissionDecision::Selected)
                .unwrap_or_else(cancel);
        }
        ToolPermission::Deny => {
            return pick("reject_once")
                .map(PermissionDecision::Selected)
                .unwrap_or_else(cancel);
        }
        ToolPermission::Ask => {}
    }

    let request = match state
        .permissions
        .request(state.record_name, &tool, &arguments_hash)
    {
        Ok(request) => request,
        Err(_) => return cancel(),
    };
    let event = state.approval.pending(
        &pending.tool_call_id,
        &binding,
        &request,
        Some((state.sessions, state.session_id)),
    );
    emit(sink, event);
    let deadline = Instant::now() + state.timeouts.approval;
    let decision = loop {
        if state.cancel.stopped()
            || state.permit.and_then(|p| p.stop_reason()).is_some()
            || Instant::now() >= deadline
        {
            break None;
        }
        match state
            .permissions
            .decision(state.record_name, &tool, &arguments_hash)
        {
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            other => break other.ok(),
        }
    };
    match decision {
        Some(Some(true)) => {
            if let Some(resolved) = state.approval.resolved(Some(state.permissions)) {
                emit(sink, resolved);
            }
            pick("allow_once")
                .map(PermissionDecision::Selected)
                .unwrap_or_else(cancel)
        }
        // Denied by the operator, or no decision at all: fail closed. An
        // unanswered request expires so the inbox never keeps a dead entry.
        _ => {
            if decision.flatten().is_none() {
                let _ = state.permissions.expire_pending(&request.id);
            }
            if let Some(resolved) = state.approval.resolved(Some(state.permissions)) {
                emit(sink, resolved);
            }
            pick("reject_once")
                .map(PermissionDecision::Selected)
                .unwrap_or_else(cancel)
        }
    }
}

// ---------------------------------------------------------------------------
// stdio bridge
// ---------------------------------------------------------------------------

/// The SDK sink that writes one JSON-RPC line per `start_send` into the
/// child's stdin through a writer thread. Closing the sink (or dropping it)
/// ends the channel; the writer thread then drops stdin, which is the ACP
/// shutdown signal for the agent.
struct StdinWriter {
    tx: Sender<Option<String>>,
}

impl Sink<String> for StdinWriter {
    type Error = io::Error;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: std::pin::Pin<&mut Self>, line: String) -> Result<(), Self::Error> {
        // StdinWriter is Unpin, so the pin can be dissolved for the send.
        let this = self.get_mut();
        this.tx
            .send(Some(line + "\n"))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the stdin writer is gone"))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        // The close marker is optional: dropping the sender has the same
        // effect. Either way the writer thread exits and stdin closes.
        let _ = self.get_mut().tx.send(None);
        Poll::Ready(Ok(()))
    }
}

// ---------------------------------------------------------------------------
// Git reconciliation
// ---------------------------------------------------------------------------

const DIFF_LIMIT: usize = 64 * 1024;

struct GitSnapshot {
    repository: bool,
    head: Option<String>,
    status: Option<String>,
}

fn git_snapshot(checkout: &Path, sandbox: &crate::sandbox::Sandbox) -> GitSnapshot {
    let head =
        git_run(checkout, sandbox, &["rev-parse", "HEAD"]).map(|output| output.trim().to_string());
    match git_run(
        checkout,
        sandbox,
        &["status", "--porcelain", "--ignore-submodules=all"],
    ) {
        Some(status) => GitSnapshot {
            repository: true,
            head,
            status: Some(status),
        },
        None => GitSnapshot {
            repository: false,
            head: None,
            status: None,
        },
    }
}

fn git_run(checkout: &Path, sandbox: &crate::sandbox::Sandbox, args: &[&str]) -> Option<String> {
    // Repository configuration can invoke programs. Inspect inside the same
    // confinement, with a read-only checkout and no registration credentials.
    let mut reader = sandbox.clone();
    reader.acp_home_session = None;
    reader.read_only = true;
    reader.resources = None;
    reader.resource_permit = None;
    let output = reader
        .output(
            checkout,
            "git",
            [
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]
            .into_iter()
            .chain(args.iter().copied()),
        )
        .ok()?
        .output;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn reconcile(
    checkout: &Path,
    before: &GitSnapshot,
    sandbox: &crate::sandbox::Sandbox,
    secrets: &redact::Secrets,
) -> GitReconciliation {
    let after = git_snapshot(checkout, sandbox);
    if !after.repository {
        return GitReconciliation {
            repository: false,
            note: Some("Git status is unavailable in this checkout.".to_string()),
            ..Default::default()
        };
    }
    let mut diff = git_run(
        checkout,
        sandbox,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=all",
            "--no-color",
            before.head.as_deref().unwrap_or("HEAD"),
        ],
    )
    .unwrap_or_default();
    // Before the cut, so that no part of a value stays at the end.
    diff = secrets.text(&diff);
    let diff_truncated = diff.len() > DIFF_LIMIT;
    diff.truncate(diff.floor_char_boundary(DIFF_LIMIT.min(diff.len())));
    GitReconciliation {
        repository: true,
        head_before: before.head.clone(),
        head_after: after.head.clone(),
        changed_files: changed_files(after.status.as_deref().unwrap_or_default())
            .iter()
            .map(|path| secrets.text(path))
            .collect(),
        diff,
        diff_truncated,
        note: before
            .status
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|_| {
                "The checkout already had changes before this turn. The diff includes them.".into()
            }),
    }
}

fn changed_files(status: &str) -> Vec<String> {
    let mut files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for line in status.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        // Porcelain v1: two status columns, a space, then the path. Renames
        // read "old -> new"; the new path is the attributed one.
        let path = line
            .get(3..)
            .unwrap_or(line)
            .rsplit(" -> ")
            .next()
            .unwrap_or(line)
            .trim()
            .trim_matches('"');
        if !path.is_empty() {
            files.insert(path.to_string());
        }
    }
    files.into_iter().collect()
}

#[cfg(test)]
mod turn_limit_tests {
    use super::*;

    #[test]
    fn the_prompt_limit_follows_the_budget_and_the_longest_hold() {
        let limits = |budget: Option<u64>| {
            let (timeouts, hold) = limits_within(7200, budget.map(Duration::from_secs));
            (timeouts.prompt.as_secs(), hold)
        };
        assert_eq!(limits(None), (7200, 7200));
        assert_eq!(limits(Some(1800)), (1805, 1925));
        assert_eq!(limits(Some(86_400)), (7200, 7200));
    }
}
