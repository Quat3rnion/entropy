//! Controller: composes the board, dispatcher, journal and budgets.
//!
//! All state is on disk, so a crash and restart is just a new Controller over
//! the same directory. A disconnected client cannot cause a second run: the
//! dispatcher reserves one attempt, and the journal records one intent.

use crate::agents::AgentRegistry;
use crate::auth::AuthStore;
use crate::board::Board;
use crate::boards::BoardRegistry;
use crate::budget::{Budget, BudgetLedger};
use crate::chat_attachments::AttachmentStore;
use crate::dispatch::{Decision, Dispatcher, WaitReason};
use crate::effect::EffectLedger;
use crate::extension_catalog::ExtensionManager;
use crate::fs::FileExplorer;
use crate::journal::{Intent, Journal, RecoveryAction};
use crate::knowledge::KnowledgeStore;
use crate::lifecycle::{Lifecycle, RunState, TerminalKind};
use crate::messaging::Messaging;
use crate::notifications::{NotificationKind, NotificationStore};
use crate::orchestrator::{self, OrchestratorAction};
use crate::otlp::OtlpExporter;
use crate::overrides::OverrideStore;
use crate::provider_config::ProviderStore;
use crate::scheduler::ScheduleStore;
use crate::secret_store::SecretStore;
use crate::sections::SectionStore;
use crate::sessions::SessionRegistry;
use crate::tool_permissions::PermissionStore;
use crate::tools::{ToolContext, ToolEgress, ToolRegistry};
use crate::traces::TraceStore;
use crate::types::{scratch_root, Revision};
use crate::usage::UsageLedger;
use crate::workspace::Workspace;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TickReport {
    pub reserved: Vec<String>,
    pub waiting: HashMap<String, String>,
    pub reconciled: Vec<RecoveryAction>,
}

pub struct Controller {
    pub board: Arc<Board>,
    pub dispatcher: Dispatcher,
    pub journal: Journal,
    pub budgets: BudgetLedger,
    pub agents: Arc<AgentRegistry>,
    pub sessions: Arc<SessionRegistry>,
    pub traces: Arc<TraceStore>,
    pub usage: Arc<UsageLedger>,
    pub messaging: Arc<Messaging>,
    pub effects: Arc<EffectLedger>,
    pub lifecycle: Arc<Lifecycle>,
    pub knowledge: Arc<KnowledgeStore>,
    pub overrides: Arc<OverrideStore>,
    pub notifications: Arc<NotificationStore>,
    pub explorer: FileExplorer,
    pub sections: Arc<SectionStore>,
    pub providers: Arc<ProviderStore>,
    pub secrets: Arc<SecretStore>,
    pub extensions: Arc<ExtensionManager>,
    pub auth: Arc<AuthStore>,
    pub boards: Arc<BoardRegistry>,
    pub schedules: Arc<ScheduleStore>,
    pub permissions: Arc<PermissionStore>,
    pub attachments: Arc<AttachmentStore>,
    pub otlp: Option<OtlpExporter>,
    pub dir: PathBuf,
}

impl Controller {
    /// Open a controller rooted at a directory. A fresh instance over the same
    /// directory is a controller restart.
    pub fn open(dir: &Path, capacity: usize) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let board = Arc::new(Board::open(&dir.join("board.db")).map_err(|e| e.to_string())?);
        let secrets = Arc::new(SecretStore::open(dir).map_err(|e| e.to_string())?);
        Ok(Self {
            dispatcher: Dispatcher::new(board.clone(), capacity),
            journal: Journal::open(&dir.join("journal.db")).map_err(|e| e.to_string())?,
            budgets: BudgetLedger::open(&dir.join("budget.db")).map_err(|e| e.to_string())?,
            agents: Arc::new(
                AgentRegistry::open(&dir.join("agents.db")).map_err(|e| e.to_string())?,
            ),
            sessions: Arc::new(
                SessionRegistry::open(&dir.join("sessions.db")).map_err(|e| e.to_string())?,
            ),
            traces: Arc::new(TraceStore::open(&dir.join("traces.db")).map_err(|e| e.to_string())?),
            usage: Arc::new(UsageLedger::open(&dir.join("usage.db")).map_err(|e| e.to_string())?),
            messaging: Arc::new(
                Messaging::open(&dir.join("messaging.db")).map_err(|e| e.to_string())?,
            ),
            effects: Arc::new(
                EffectLedger::open(&dir.join("effects.db")).map_err(|e| e.to_string())?,
            ),
            lifecycle: Arc::new(
                Lifecycle::open(&dir.join("lifecycle.db")).map_err(|e| e.to_string())?,
            ),
            knowledge: Arc::new(
                KnowledgeStore::open(&dir.join("knowledge.db")).map_err(|e| e.to_string())?,
            ),
            overrides: Arc::new(
                OverrideStore::open(&dir.join("overrides.db")).map_err(|e| e.to_string())?,
            ),
            notifications: Arc::new(
                NotificationStore::open(&dir.join("notifications.db"))
                    .map_err(|e| e.to_string())?,
            ),
            explorer: FileExplorer::new(FileExplorer::default_roots()),
            sections: Arc::new(
                SectionStore::open(&dir.join("sections.db")).map_err(|e| e.to_string())?,
            ),
            providers: Arc::new(
                ProviderStore::open(&dir.join("providers.db"))
                    .map_err(|e| e.to_string())?
                    .with_secrets(secrets.clone()),
            ),
            secrets,
            extensions: Arc::new(
                ExtensionManager::open(&dir.join("extensions.db")).map_err(|e| e.to_string())?,
            ),
            auth: Arc::new(AuthStore::open(&dir.join("auth.db")).map_err(|e| e.to_string())?),
            boards: Arc::new(BoardRegistry::open(&dir).map_err(|e| e.to_string())?),
            schedules: Arc::new(
                ScheduleStore::open(&dir.join("schedules.db")).map_err(|e| e.to_string())?,
            ),
            permissions: Arc::new(
                PermissionStore::open(&dir.join("permissions.db")).map_err(|e| e.to_string())?,
            ),
            attachments: Arc::new(AttachmentStore::open(dir).map_err(|e| e.to_string())?),
            otlp: std::env::var("ENTROPY_OTLP_ENDPOINT")
                .ok()
                .map(|endpoint| {
                    OtlpExporter::new(
                        &endpoint,
                        std::env::var("ENTROPY_OTLP_TOKEN_ENV").ok().as_deref(),
                    )
                })
                .transpose()
                .map_err(|e| e.to_string())?,
            board,
            dir: dir.to_path_buf(),
        })
    }

    pub fn scratch(name: &str) -> PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("controller-{name}-{}", Uuid::new_v4()))
    }

    /// Reconcile intents left by a crash before any new dispatch. The observer
    /// supplies what actually happened on disk for each intent.
    pub fn reconcile_before_dispatch<F>(&self, observer: F) -> Result<Vec<RecoveryAction>, String>
    where
        F: Fn(&Intent) -> (Revision, bool),
    {
        let mut actions = Vec::new();
        for intent in self.journal.unresolved().map_err(|e| e.to_string())? {
            let (revision, log_exists) = observer(&intent);
            actions.push(
                self.journal
                    .reconcile(&intent, &revision, log_exists)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(actions)
    }

    /// Dispatch eligible cards and record one intent per new attempt.
    pub fn tick(&self, project_id: &str) -> Result<TickReport, String> {
        let reconciled = self.reconcile_before_dispatch(|_| ("unchanged".to_string(), false))?;
        let decisions = self
            .dispatcher
            .plan(project_id)
            .map_err(|e| e.to_string())?;
        let mut reserved = Vec::new();
        let mut waiting = HashMap::new();
        for decision in decisions {
            match decision {
                Decision::Reserved {
                    card_id,
                    attempt_id,
                } => {
                    let Some(attempt) = self
                        .dispatcher
                        .claim(project_id, &card_id, &attempt_id, &self.lifecycle)
                        .map_err(|e| e.to_string())?
                    else {
                        continue;
                    };
                    self.journal
                        .begin_intent(&card_id, &attempt.id, "run", "", "unchanged")
                        .map_err(|e| e.to_string())?;
                    let _ = self.notifications.append(
                        NotificationKind::Dispatched,
                        "Run dispatched",
                        &format!("Reserved attempt {} for {}", attempt.id, card_id),
                        Some(&card_id),
                        None,
                    );
                    self.budgets
                        .set_budget(&card_id, &Budget::boundless())
                        .map_err(|e| e.to_string())?;
                    reserved.push(card_id);
                }
                Decision::Waiting { card_id, reason } => {
                    let text = match reason {
                        WaitReason::NotReady(status) => format!("not ready: {status:?}"),
                        WaitReason::UnfinishedDependencies(ids) => {
                            format!("waiting on {}", ids.join(","))
                        }
                        WaitReason::AlreadyRunning => "already running".to_string(),
                        WaitReason::CapacityFull { active, capacity } => {
                            format!("capacity full {active}/{capacity}")
                        }
                    };
                    waiting.insert(card_id, text);
                }
            }
        }
        Ok(TickReport {
            reserved,
            waiting,
            reconciled,
        })
    }

    /// Prepare and apply operator chat intents for a project. Runtime data is
    /// read from the controller; preparation never fabricates a result.
    pub fn chat(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        input: &str,
    ) -> Result<orchestrator::ChatResponse, String> {
        let mut skills: Vec<String> = self
            .extensions
            .list(
                Some(project_id),
                Some(crate::extension_catalog::ExtensionKind::Skill),
            )
            .unwrap_or_default()
            .into_iter()
            .map(|record| record.name)
            .collect();
        skills.push("orchestrator".to_string());
        let tools = ToolRegistry::builtins()
            .names()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let mut response = orchestrator::prepare(input, &skills, &tools);

        if let Some(id) = session_id {
            let _ = self.sessions.append(id, "user", input);
            let _ = self.sessions.append(id, "assistant", &response.text);
        }
        for action in &response.actions {
            match action {
                OrchestratorAction::SetGoal(goal) => {
                    if let Some(id) = session_id {
                        let _ = self.sessions.append(id, "system", &format!("goal: {goal}"));
                    }
                }
                OrchestratorAction::Dispatch => {
                    let _ = self.tick(project_id);
                }
                OrchestratorAction::Pause => {
                    if let Some(id) = session_id {
                        let _ = self
                            .sessions
                            .set_status(id, crate::sessions::SessionStatus::Waiting);
                    }
                }
                OrchestratorAction::Cancel => {
                    if let Some(id) = session_id {
                        let _ = self
                            .sessions
                            .set_status(id, crate::sessions::SessionStatus::Stopped);
                    }
                }
                OrchestratorAction::ReadyCard(card) => {
                    let _ = self.board.ready(card);
                }
                OrchestratorAction::CreateCard {
                    title,
                    body,
                    priority,
                } => {
                    let _ = self
                        .board
                        .create_card(project_id, title, body, *priority, &[]);
                }
                OrchestratorAction::RunTool { name, arguments } => {
                    let project = self.board.project(project_id).ok();
                    let root = project
                        .and_then(|p| p.directory)
                        .map(PathBuf::from)
                        .unwrap_or_else(|| scratch_root().join("chat"));
                    let workspace = Workspace::new(root);
                    let ctx = ToolContext {
                        root: workspace.root.clone(),
                        workspace: Arc::new(workspace),
                        card_id: session_id.unwrap_or("chat").to_string(),
                        owner: "orchestrator".to_string(),
                        board: Some(self.board.clone()),
                        journal: Some(Arc::new(
                            Journal::open(&self.dir.join("journal.db")).unwrap_or_else(|_| {
                                Journal::open(std::path::Path::new(":memory:"))
                                    .expect("in-memory journal")
                            }),
                        )),
                    };
                    let egress = ToolEgress {
                        policy: crate::tools::NetworkPolicy::Online,
                    };
                    match ToolRegistry::builtins().call(name, arguments, &ctx, &egress) {
                        Ok(result) => {
                            let excerpt: String = result.output.chars().take(1200).collect();
                            let redacted = crate::traces::TraceStore::redact(&excerpt);
                            response.text.push_str(&format!(
                                "\n{name} succeeded: {redacted}{}",
                                if result.output.chars().count() > 1200 {
                                    "\n[output truncated]"
                                } else {
                                    ""
                                }
                            ));
                        }
                        Err(err) => response.text.push_str(&format!("\n{name} failed: {err}")),
                    }
                }
                OrchestratorAction::AskApproval { id } => {
                    response.text.push_str(&format!(
                        "\nApproval request {id} is pending operator decision"
                    ));
                }
                OrchestratorAction::UnknownCommand(command) => {
                    response
                        .text
                        .push_str(&format!("\nCommand {command} was not executed"));
                }
                OrchestratorAction::None => {}
            }
        }
        if let Some(id) = session_id {
            let _ = self.sessions.append(
                id,
                "system",
                &format!("controller handled {} chat actions", response.actions.len()),
            );
        }
        Ok(response)
    }

    /// Signal liveness for a dispatched worker run.
    pub fn heartbeat(&self, run_id: &str, note: &str) -> Result<(), String> {
        self.lifecycle
            .heartbeat(run_id, note, None)
            .map_err(|e| e.to_string())
    }

    /// Record the mandatory terminal handoff for a worker run.
    pub fn terminal(&self, run_id: &str, kind: TerminalKind) -> Result<(), String> {
        self.lifecycle
            .terminal(run_id, kind)
            .map_err(|e| e.to_string())?;
        let run = self
            .lifecycle
            .get(run_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("no run {run_id}"))?;
        let notice_kind = match kind {
            TerminalKind::Completed => NotificationKind::Completed,
            TerminalKind::Review => NotificationKind::Question,
            TerminalKind::Blocked => NotificationKind::Blocked,
        };
        let _ = self.notifications.append(
            notice_kind,
            &format!("Worker {kind:?}"),
            &format!("Run {run_id} for card {} handed off", run.card_id),
            Some(&run.card_id),
            None,
        );
        match kind {
            TerminalKind::Completed | TerminalKind::Review => {
                let _ = self.board.request_review(&run.card_id);
            }
            TerminalKind::Blocked => {
                let _ = self.board.block(&run.card_id);
            }
        }
        Ok(())
    }

    /// Reclaim stale runs. Runs past the failure limit park their cards;
    /// others are marked stale so the dispatcher can retry them.
    pub fn reclaim_stale(
        &self,
        timeout: chrono::Duration,
        failure_limit: u32,
    ) -> Result<Vec<String>, String> {
        let stale = self
            .lifecycle
            .stale_runs(timeout)
            .map_err(|e| e.to_string())?;
        let mut reclaimed = Vec::new();
        for run in stale {
            let failed = self
                .lifecycle
                .fail(&run.id, "heartbeat expired")
                .map_err(|e| e.to_string())?;
            if failed.failures >= failure_limit {
                let _ = self.board.block(&run.card_id);
            } else {
                reclaimed.push(run.card_id);
            }
        }
        Ok(reclaimed)
    }

    pub fn run_state(&self, run_id: &str) -> Result<Option<RunState>, String> {
        Ok(self
            .lifecycle
            .get(run_id)
            .map_err(|e| e.to_string())?
            .map(|run| run.state))
    }

    /// Cancel a card so it releases capacity and cannot be dispatched again.
    pub fn cancel(&self, card_id: &str) -> Result<(), String> {
        self.board.cancel(card_id).map_err(|e| e.to_string())?;
        self.budgets.cancel(card_id).map_err(|e| e.to_string())?;
        Ok(())
    }
}
