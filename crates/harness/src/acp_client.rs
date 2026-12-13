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
    SelectedPermissionOutcome, SessionNotification, TextContent,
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
    /// The whole `session/prompt` turn must complete within this. Keep the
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
    profile_id: Option<String>,
    session_id: Option<String>,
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
            ..Default::default()
        };
        sandbox.assert_root(&root)?;
        let binding = crate::types::revision_of(
            json!([record, root, profile.id, project.id])
                .to_string()
                .as_bytes(),
        );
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
        sandbox.acp_home_session = Some(id.clone());
        let cancel = crate::subagents::Cancellation::new(&self.sessions, &id);
        // External harnesses can launch heavy tools without telling us which command runs.
        // Reserve a build slot for the entire process instead of guessing from the launcher.
        sandbox.resources = Some(
            crate::resource_guard::Scope::new(self.resources.clone(), &id, Some(&id), None)
                .explicit("build", false, None)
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
                &AcpTimeouts::default(),
                None,
                Some(BoundTurn {
                    session,
                    sandbox,
                    profile: &profile,
                    registry: &ctl.acp_agents,
                    binding,
                    remote,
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
    drive(
        board,
        sessions,
        permissions,
        record,
        project,
        checkout,
        prompt,
        timeouts,
        sink,
        None,
    )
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
    std::thread::spawn(move || {
        // Bound the entire turn, including a peer that never emits a newline.
        use std::io::Read;
        let mut lines = BufReader::new(stdout.take(8 * 1024 * 1024)).lines();
        while let Some(Ok(line)) = lines.next() {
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
            DriverMsg::Initialized(agent_info) => state.agent_info = agent_info,
            DriverMsg::Update(notification) => {
                if bound.is_some() {
                    let _ = sessions.append(
                        &session.id,
                        "acp_update",
                        &json!(notification.update).to_string(),
                    );
                }
                state.handle_update(&mut sink, notification)
            }
            DriverMsg::Permission(pending) => {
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
    if !state.assistant_text.is_empty() {
        let _ = state
            .sessions
            .append(state.session_id, "assistant", &state.assistant_text);
    }
    let reconciliation = reconcile(checkout, &before, &sandbox);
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
            let _ = state
                .sessions
                .set_status(state.session_id, SessionStatus::Completed);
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
            Err(err)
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

                // Phase 2: one session, rooted at the project checkout.
                let supports_load = initialized.agent_capabilities.load_session;
                let session_id = if let Some(remote) = resume {
                    if !supports_load {
                        return Err(internal("The ACP agent no longer supports session/load."));
                    }
                    tokio::time::timeout(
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
                    remote.into()
                } else {
                    tokio::time::timeout(
                        timeouts.initialize,
                        connection
                            .send_request(NewSessionRequest::new(checkout.to_path_buf()))
                            .block_task(),
                    )
                    .await
                    .map_err(|_| internal("session/new timed out"))?
                    .map_err(|err| internal(format!("session/new failed: {err}")))?
                    .session_id
                };
                let _ = live_session.set(session_id.to_string());
                let _ = updates.send(DriverMsg::Opened(session_id.to_string(), supports_load));

                // Phase 3: exactly one prompt turn.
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
}

impl TurnState<'_> {
    fn handle_update(
        &mut self,
        sink: &mut Option<&mut dyn FnMut(ChatEvent)>,
        notification: SessionNotification,
    ) {
        match notification.update {
            agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(chunk) => {
                if let Some(text) = text_of(chunk.content) {
                    emit(sink, ChatEvent::Delta(text.clone()));
                    self.assistant_text.push_str(&text);
                }
            }
            agent_client_protocol::v1::schema::SessionUpdate::AgentThoughtChunk(chunk) => {
                if let Some(text) = text_of(chunk.content) {
                    emit(sink, ChatEvent::Thinking(text));
                }
            }
            agent_client_protocol::v1::schema::SessionUpdate::ToolCall(call) => {
                let id = call.tool_call_id.to_string();
                let name = call.name.clone().unwrap_or_else(|| call.title.clone());
                if !name.is_empty() {
                    self.tool_names.insert(id.clone(), name.clone());
                }
                emit(
                    sink,
                    ChatEvent::ToolCall {
                        id,
                        name,
                        arguments: call.raw_input.clone().unwrap_or(Value::Null),
                    },
                );
            }
            agent_client_protocol::v1::schema::SessionUpdate::ToolCallUpdate(update) => {
                let id = update.tool_call_id.to_string();
                if let Some(name) = update.fields.name.clone() {
                    self.tool_names.insert(id.clone(), name);
                }
                match update.fields.status {
                    Some(agent_client_protocol::v1::schema::ToolCallStatus::Completed)
                    | Some(agent_client_protocol::v1::schema::ToolCallStatus::Failed) => {
                        let failed = update.fields.status
                            == Some(agent_client_protocol::v1::schema::ToolCallStatus::Failed);
                        let output = tool_output_text(update.fields.content.as_deref());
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
                    emit(sink, ChatEvent::Plan(value));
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
    let diff_truncated = diff.len() > DIFF_LIMIT;
    diff.truncate(diff.floor_char_boundary(DIFF_LIMIT.min(diff.len())));
    GitReconciliation {
        repository: true,
        head_before: before.head.clone(),
        head_after: after.head.clone(),
        changed_files: changed_files(after.status.as_deref().unwrap_or_default()),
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
