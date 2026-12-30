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
mod driver;
mod git_reconcile;
mod registry;

use self::driver::{drive, internal, wait_for_exit, AgentConnection, StdinWriter, TEARDOWN_WAIT};
use self::git_reconcile::{git_run, git_snapshot, reconcile};
#[cfg(test)]
use self::registry::limits_within;
use self::registry::{catalog_from_options, legacy_catalog, model_selector};
pub(crate) use self::registry::{turn_limits, AcpPrompt};
pub use self::registry::{
    AcpAgentRecord, AcpAgentRegistry, AcpModelCatalog, AcpModelInfo, AcpModelsRequest, AcpTimeouts,
    GitReconciliation, TurnOutcome,
};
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

#[cfg(test)]
mod turn_limit_tests {
    use super::*;

    #[test]
    pub(super) fn the_prompt_limit_follows_the_budget_and_the_longest_hold() {
        let limits = |budget: Option<u64>| {
            let (timeouts, hold) = limits_within(7200, budget.map(Duration::from_secs));
            (timeouts.prompt.as_secs(), hold)
        };
        assert_eq!(limits(None), (7200, 7200));
        assert_eq!(limits(Some(1800)), (1805, 1925));
        assert_eq!(limits(Some(86_400)), (7200, 7200));
    }
}
