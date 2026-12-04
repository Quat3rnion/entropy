//! Controller: composes the board, dispatcher, journal and budgets.
//!
//! All state is on disk, so a crash and restart is just a new Controller over
//! the same directory. A disconnected client cannot cause a second run: the
//! dispatcher reserves one attempt, and the journal records one intent.

use crate::agent::ModelMessage;
use crate::agents::AgentRegistry;
use crate::auth::AuthStore;
use crate::board::Board;
use crate::board::CardStatus;
use crate::boards::BoardRegistry;
use crate::budget::{Budget, BudgetLedger};
use crate::chat_attachments::{is_inline_image, AttachmentStore, ChatAttachment, MAX_BYTES};
use crate::chat_model;
use crate::custom_commands::{self, Command};
use crate::dispatch::{Decision, Dispatcher, WaitReason};
use crate::effect::EffectLedger;
use crate::extension_catalog::ExtensionManager;
use crate::forge_store::{ForgeLink, ForgeLinkKind, ForgeSettings, ForgeStore};
use crate::fs::FileExplorer;
use crate::journal::{Intent, Journal, RecoveryAction};
use crate::knowledge::KnowledgeStore;
use crate::lifecycle::{Lifecycle, RunState, TerminalKind};
use crate::lsp::LspSettings;
use crate::memory_graph::MemoryGraphStore;
use crate::messaging::Messaging;
use crate::model_routing::{ModelRouteStore, ModelTarget};
use crate::notifications::{NotificationKind, NotificationStore};
use crate::orchestrator::{self, OrchestratorAction};
use crate::otlp::OtlpExporter;
use crate::overrides::OverrideStore;
use crate::plugin_api::PluginStore;
use crate::provider_config::{AuthStatus, ProviderConfig, ProviderStore};
use crate::registry_index::{RegistryEndpoints, RegistryIndex};
use crate::run_context::{RunContext, RunIdentity};
use crate::scheduler::{ScheduleStore, ScheduleTarget};
use crate::secret_store::SecretStore;
use crate::sections::SectionStore;
use crate::sessions::SessionRegistry;
use crate::tool_permissions::{ApprovalScope, CallAuthorization, CallPolicy, PermissionStore};
use crate::tools::{ToolContext, ToolEgress, ToolRegistry};
use crate::traces::TraceStore;
use crate::types::{scratch_root, Revision};
use crate::usage::{UsageKind, UsageLedger};
use crate::workspace::Workspace;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const CHAT_INTERACTIONS: &str = r#"Use question for decisions that belong to the operator. Give a short header and clear options.
Use render for a mockup or custom visual. Use await=now only when the answer changes this turn; use later for feedback that does not block work, and none to show only.
For data, tables, charts, or steps, put an `openui-lang` fenced block in the reply. Start with `root = Stack([...])`; write one `name = Component(args)` statement per line. Use positional arguments only; make every element reachable from root.
Layout: Stack, Row, Card, Tabs, Tab, Details.
Content: Text, Badge, Callout, KeyValue, Table, Stat, Progress, Steps.
Charts: BarChart, LineChart, Series.
Input: Choice, Input, DateInput, Slider, Button. Button actions arrive as the next user message.
Never ask for a secret in chat. Use secret_request; refer to the returned name, not the value.
Use notify when you are blocked on the operator or when long work is done."#;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TickReport {
    pub reserved: Vec<String>,
    pub waiting: HashMap<String, String>,
    pub reconciled: Vec<RecoveryAction>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScheduleRun {
    pub schedule_id: String,
    pub target: String,
    pub ok: bool,
    pub detail: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

pub struct Controller {
    pub platform: crate::platform::Platform,
    sandbox_warmup: std::sync::OnceLock<bool>,
    pub board: Arc<Board>,
    pub dispatcher: Dispatcher,
    pub journal: Journal,
    pub budgets: BudgetLedger,
    pub agents: Arc<AgentRegistry>,
    pub sessions: Arc<SessionRegistry>,
    pub(crate) card_streams: crate::card_run::CardStreams,
    pub(crate) phone_runs: crate::card_run::PhoneRuns,
    pub traces: Arc<TraceStore>,
    pub usage: Arc<UsageLedger>,
    pub pricing: Arc<crate::pricing::Pricing>,
    pub(crate) spend_gate: std::sync::Mutex<()>,
    pub messaging: Arc<Messaging>,
    pub gateway: crate::messaging::gateway::Gateway,
    pub effects: Arc<EffectLedger>,
    pub lifecycle: Arc<Lifecycle>,
    pub knowledge: Arc<KnowledgeStore>,
    pub overrides: Arc<OverrideStore>,
    pub notifications: Arc<NotificationStore>,
    pub interactions: crate::interactions::InteractionStore,
    pub discord: crate::discord::Bridge,
    pub browser: crate::browser::Browser,
    pub(crate) interaction_wait: Option<std::time::Duration>,
    pub explorer: FileExplorer,
    pub sections: Arc<SectionStore>,
    pub providers: Arc<ProviderStore>,
    pub secrets: Arc<SecretStore>,
    pub(crate) environments: Arc<crate::environments::Store>,
    pub(crate) hosts: crate::hosts::Store,
    pub extensions: Arc<ExtensionManager>,
    pub auth: Arc<AuthStore>,
    pub boards: Arc<BoardRegistry>,
    pub schedules: Arc<ScheduleStore>,
    pub permissions: Arc<PermissionStore>,
    pub attachments: Arc<AttachmentStore>,
    pub checkpoints: crate::checkpoints::Checkpoints,
    pub routes: Arc<ModelRouteStore>,
    pub memory: Arc<MemoryGraphStore>,
    pub profiles: crate::profiles::ProfileStore,
    pub(crate) upkeep: crate::user_model::Upkeep,
    pub plugins: Arc<PluginStore>,
    pub gate: Arc<crate::concurrency::ConcurrencyGate>,
    pub queue: Arc<crate::provider_queue::ProviderQueue>,
    queue_drain: std::sync::Mutex<()>,
    pub lsp: Arc<LspSettings>,
    pub registry: Arc<RegistryIndex>,
    pub forge: Arc<ForgeStore>,
    pub(crate) forge_reader: Option<Arc<dyn crate::forge::Forge>>,
    pub(crate) publish_forge: Option<Arc<dyn crate::publish_worker::PublishForge>>,
    pub(crate) feed_forge: Option<Arc<dyn crate::forge_feed::FeedForge>>,
    pub(crate) feed_sweep: std::sync::Mutex<()>,
    pub(crate) publish_gate: std::sync::Mutex<()>,
    pub otlp: Option<OtlpExporter>,
    pub dir: PathBuf,
    pub(crate) storage_health: crate::storage::Health,
    pub memory_catalog: crate::memory::MemoryStore,
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.pricing.shutdown();
    }
}

impl Controller {
    /// Open a controller rooted at a directory. A fresh instance over the same
    /// directory is a controller restart.
    pub fn open(dir: &Path, capacity: usize) -> Result<Self, String> {
        Self::open_for_platform(dir, capacity, Default::default())
    }

    pub fn open_for_platform(
        dir: &Path,
        capacity: usize,
        platform: crate::platform::Platform,
    ) -> Result<Self, String> {
        Self::open_inner(dir, capacity, false, platform)
    }

    /// Integration-test fixture: preserve custom local catalogs but never
    /// contact the public pricing service.
    #[doc(hidden)]
    pub fn open_fixture(dir: &Path, capacity: usize) -> Result<Self, String> {
        Self::open_fixture_for_platform(dir, capacity, Default::default())
    }

    #[doc(hidden)]
    pub fn open_fixture_for_platform(
        dir: &Path,
        capacity: usize,
        platform: crate::platform::Platform,
    ) -> Result<Self, String> {
        Self::seed_fixture_catalog(dir)?;
        Self::open_inner(dir, capacity, true, platform)
    }

    /// Seed a local catalog before spawning a controller process in a test.
    #[doc(hidden)]
    pub fn seed_fixture_catalog(dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let path = dir.join("models-dev.json");
        if !path.try_exists().map_err(|e| e.to_string())? {
            let staging = dir.join(format!("fixture-catalog-{}", Uuid::new_v4()));
            std::fs::write(&staging, br#"{"fixture":{"models":{}}}"#).map_err(|e| e.to_string())?;
            let installed = std::fs::hard_link(&staging, path);
            let _ = std::fs::remove_file(staging);
            if let Err(err) = installed {
                if err.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(err.to_string());
                }
            }
        }
        Ok(())
    }

    fn open_inner(
        dir: &Path,
        capacity: usize,
        fixture: bool,
        platform: crate::platform::Platform,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let phone = platform == crate::platform::Platform::AndroidLocal;
        let roots = if phone {
            crate::platform::private_dir(dir, "scratch", true)?;
            vec![crate::platform::private_dir(dir, "workspace", true)?]
        } else {
            FileExplorer::default_roots()
        };
        let secrets = Arc::new(SecretStore::open(dir).map_err(|e| e.to_string())?);
        let storage = crate::storage::Storage::open(dir, &secrets)?;
        let board = Arc::new(Board::open(&dir.join("board.db")).map_err(|e| e.to_string())?);
        let hosts = crate::hosts::Store::open(dir)?;
        // Built-in plugin pack: registered as untrusted proposals so the
        // operator grants capabilities deliberately.
        let plugin_store = PluginStore::open(&dir.join("plugins.db"))
            .map_err(|e| e.to_string())?
            .for_phone(phone);
        let _ = crate::web_search::bundled::ensure_registered(&plugin_store);
        let controller = Self {
            platform,
            sandbox_warmup: Default::default(),
            dispatcher: Dispatcher::new(board.clone(), capacity),
            card_streams: Default::default(),
            phone_runs: Default::default(),
            journal: Journal::open_selected(&dir.join("journal.db"), &storage)
                .map_err(|e| e.to_string())?,
            budgets: BudgetLedger::open(&dir.join("budget.db")).map_err(|e| e.to_string())?,
            agents: Arc::new(
                AgentRegistry::open(&dir.join("agents.db")).map_err(|e| e.to_string())?,
            ),
            sessions: Arc::new(
                SessionRegistry::open_selected(&dir.join("sessions.db"), &storage)
                    .map_err(|e| e.to_string())?,
            ),
            traces: Arc::new(TraceStore::open_selected(&dir.join("traces.db"), &storage)?),
            usage: Arc::new(UsageLedger::open_selected(&dir.join("usage.db"), &storage)?),
            pricing: if fixture {
                crate::pricing::Pricing::open_offline(dir)?
            } else {
                crate::pricing::Pricing::open(dir)?
            },
            spend_gate: Default::default(),
            messaging: Arc::new(Messaging::open_with_transfers(dir)?),
            gateway: crate::messaging::gateway::Gateway::open(dir)?,
            effects: Arc::new(EffectLedger::open_selected(
                &dir.join("effects.db"),
                &storage,
            )?),
            lifecycle: Arc::new(
                Lifecycle::open(&dir.join("lifecycle.db")).map_err(|e| e.to_string())?,
            ),
            knowledge: Arc::new(
                KnowledgeStore::open(&dir.join("knowledge.db")).map_err(|e| e.to_string())?,
            ),
            overrides: Arc::new(
                OverrideStore::open(&dir.join("overrides.db")).map_err(|e| e.to_string())?,
            ),
            notifications: Arc::new(NotificationStore::open_selected(
                &dir.join("notifications.db"),
                &storage,
            )?),
            interactions: crate::interactions::InteractionStore::open_selected(
                &dir.join("interactions.db"),
                &storage,
            )?,
            discord: crate::discord::Bridge::new(),
            browser: crate::browser::Browser::new(dir),
            interaction_wait: None,
            explorer: FileExplorer::new(roots).hide(dir.join("ssh-keys")),
            sections: Arc::new(
                SectionStore::open(&dir.join("sections.db")).map_err(|e| e.to_string())?,
            ),
            providers: Arc::new(
                ProviderStore::open(&dir.join("providers.db"))
                    .map_err(|e| e.to_string())?
                    .with_secrets(secrets.clone()),
            ),
            secrets,
            environments: Arc::new(crate::environments::Store::open(dir)?),
            hosts,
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
            checkpoints: crate::checkpoints::Checkpoints::open(dir)?,
            routes: Arc::new(
                ModelRouteStore::open(&dir.join("routes.db")).map_err(|e| e.to_string())?,
            ),
            memory: Arc::new(
                MemoryGraphStore::open_selected(&dir.join("memory.db"), &storage)
                    .map_err(|e| e.to_string())?,
            ),
            memory_catalog: crate::memory::MemoryStore::open_selected(
                &dir.join("memory-catalog.db"),
                &storage,
            )
            .map_err(|e| e.to_string())?,
            profiles: crate::profiles::ProfileStore::open(&dir.join("profiles.db"))?,
            upkeep: crate::user_model::Upkeep::open(&dir.join("upkeep.db"))?,
            gate: Arc::new(
                crate::concurrency::ConcurrencyGate::open(&dir.join("concurrency.db"))
                    .map_err(|e| e.to_string())?,
            ),
            queue: Arc::new(
                crate::provider_queue::ProviderQueue::open(&dir.join("queue.db"))
                    .map_err(|e| e.to_string())?,
            ),
            queue_drain: Default::default(),
            plugins: Arc::new(plugin_store),
            lsp: Arc::new(LspSettings::open(&dir.join("lsp.db")).map_err(|e| e.to_string())?),
            registry: Arc::new(RegistryIndex::open(
                &dir.join("registry.db"),
                RegistryEndpoints::default(),
            )?),
            forge: Arc::new(ForgeStore::open(&dir.join("forge.db")).map_err(|e| e.to_string())?),
            forge_reader: None,
            publish_forge: None,
            feed_forge: None,
            feed_sweep: std::sync::Mutex::new(()),
            publish_gate: std::sync::Mutex::new(()),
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
            storage_health: storage.health,
        };
        controller.usage.backfill(
            &controller.sessions,
            &controller.providers.list().map_err(|e| e.to_string())?,
        )?;
        controller
            .sessions
            .bind_child_cards(controller.board.clone(), controller.usage.clone());
        controller.board.bind_child_sessions(&controller.sessions);
        controller.reconcile_orphan_sessions();
        crate::goals::recover(&controller.schedules)?;
        crate::best_of::recover(&controller)?;
        if phone {
            controller.phone_runs.activity(Some(true));
        } else {
            crate::hosts::recover(&controller)?;
        }
        controller.pricing.refresh_if_stale();
        Ok(controller)
    }

    pub(crate) fn prepare_worker_sandbox(&self) {
        if self.on_phone() {
            return;
        }
        self.sandbox_warmup.get_or_init(|| {
            let available = crate::sandbox::runtime().available;
            #[cfg(target_os = "linux")]
            if available {
                let _ = crate::sandbox::Sandbox::default().overlay_available(&self.dir);
            }
            available
        });
    }

    pub(crate) fn sandbox_warmup_status(&self) -> &'static str {
        if self.on_phone() {
            return "not_required";
        }
        match self.sandbox_warmup.get() {
            None => "preparing",
            Some(true) => "ready",
            Some(false) => "failed",
        }
    }

    pub(crate) fn on_phone(&self) -> bool {
        self.platform == crate::platform::Platform::AndroidLocal
    }

    pub(crate) fn phone_workspace(&self, project: &str, create: bool) -> Result<PathBuf, String> {
        let root = crate::platform::private_dir(&self.dir, "workspace", false)?;
        crate::platform::private_dir(&root, project, create)
    }

    pub(crate) fn workspace_root(
        &self,
        project: &crate::board::Project,
    ) -> Result<Option<PathBuf>, String> {
        if self.on_phone() {
            return self.phone_workspace(&project.id, false).map(Some);
        }
        Ok(project.directory.as_ref().map(PathBuf::from))
    }

    pub fn scratch(name: &str) -> PathBuf {
        let root = scratch_root();
        std::fs::create_dir_all(&root).ok();
        root.join(format!("controller-{name}-{}", Uuid::new_v4()))
    }

    pub fn with_interaction_wait(mut self, wait: std::time::Duration) -> Self {
        self.interaction_wait = Some(wait);
        self
    }

    pub(crate) fn resume_interaction(
        &self,
        item: &crate::interactions::Interaction,
    ) -> Result<(), String> {
        if let Some(card) = &item.card_id {
            let unblocked = self
                .board
                .unblock_interaction(card, &item.block_reason())
                .map_err(|error| error.to_string())?;
            if unblocked {
                if let Some(session) = &item.session_id {
                    if !self.sessions.is_stopped(session) {
                        let _ = self
                            .sessions
                            .set_status(session, crate::sessions::SessionStatus::Completed);
                    }
                }
            }
        }
        Ok(())
    }

    /// Reconcile intents left by a crash before any new dispatch. The observer
    /// supplies what actually happened on disk for each intent.
    pub fn reconcile_before_dispatch<F>(&self, observer: F) -> Result<Vec<RecoveryAction>, String>
    where
        F: Fn(&Intent) -> (Revision, bool),
    {
        let mut actions = Vec::new();
        for intent in self.journal.unresolved().map_err(|e| e.to_string())? {
            if intent.tool.starts_with("publish.") {
                // Only the publisher can observe its downstream effects.
                continue;
            }
            let (revision, log_exists) = observer(&intent);
            actions.push(
                self.journal
                    .reconcile(&intent, &revision, log_exists)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(actions)
    }

    /// Execute one schedule now: ready and dispatch a card, or send a raw
    /// prompt through orchestrator chat. The run is recorded even on failure.
    pub fn run_schedule(&self, id: &str) -> Result<ScheduleRun, String> {
        let schedule = self
            .schedules
            .get(id)?
            .ok_or_else(|| format!("no schedule {id}"))?;
        let now = chrono::Utc::now();
        let profile = self.active_profile(&schedule.project_id, &schedule.profile_id)?;
        let (target, ok, detail) = match &schedule.target {
            ScheduleTarget::Goal { id } => return crate::goals::run(self, &schedule, id, false),
            ScheduleTarget::Recipe { .. } => return crate::recipes::fire(self, &schedule, false),
            ScheduleTarget::HostProbe { .. } => {
                return crate::hosts::fire_probe(self, &schedule, false)
            }
            ScheduleTarget::Card { id: card_id } => {
                let card = self.board.card(card_id).map_err(|err| err.to_string())?;
                if card.project_id != schedule.project_id || card.owner_profile != profile.id {
                    return Err("The scheduled card is not owned by this profile.".into());
                }
                if card.recipe.is_some() {
                    return Err("Use a recipe schedule to start a new run.".into());
                }
                let outcome = if profile.specialist() {
                    match crate::card_run::run_card(
                        self,
                        card_id,
                        &crate::card_run::CardRunPolicy {
                            expected_profile: Some(profile.id.clone()),
                            ..Default::default()
                        },
                    ) {
                        Ok(outcome) => (
                            outcome.error.is_none(),
                            outcome.error.unwrap_or(outcome.status),
                        ),
                        Err(err) => (false, err),
                    }
                } else {
                    match self.board.ready(card_id) {
                        Ok(_) => match self.tick(&schedule.project_id) {
                            Ok(report) if report.reserved.contains(card_id) => {
                                (true, format!("card {card_id} reserved for dispatch"))
                            }
                            Ok(report) => {
                                let reason = report
                                    .waiting
                                    .get(card_id)
                                    .cloned()
                                    .unwrap_or_else(|| "not eligible".to_string());
                                (
                                    false,
                                    format!("card {card_id} was not dispatched: {reason}"),
                                )
                            }
                            Err(err) => (false, format!("dispatch failed: {err}")),
                        },
                        Err(err) => (false, err.to_string()),
                    }
                };
                (format!("card:{card_id}"), outcome.0, outcome.1)
            }
            ScheduleTarget::Prompt { text } => {
                // Fail fast at the concurrency gate: a busy provider defers
                // the run (no mark_run) so the next sweep retries it. Chat
                // itself would fail fast too, but we distinguish "deferred"
                // from "failed" so the notification reads honestly.
                let label = format!("prompt:{}", text.chars().take(48).collect::<String>());
                let provider = self
                    .profile_targets(&profile, None, None)
                    .map(|(provider, _)| provider);
                // Probe the gate and release the probe at once: chat takes its
                // own permit. Holding this one across chat() made a cap of 1
                // refuse every scheduled prompt.
                match provider {
                    Some(provider) => match self.gate.try_acquire(&provider.id) {
                        Ok(probe) => drop(probe),
                        Err(busy) => {
                            // Queue for retry in FIFO order rather than
                            // relying on sweep timing.
                            let queued = self
                                .queue
                                .enqueue(&provider.id, "schedule", id, &schedule.project_id)
                                .map_err(|err| err.to_string())?;
                            return Ok(ScheduleRun {
                                schedule_id: id.to_string(),
                                target: label,
                                ok: false,
                                detail: format!("deferred: {busy}; queued as {}", queued.id),
                                at: now,
                            });
                        }
                    },
                    None => {}
                }
                let response = self.chat_with_kind(
                    &schedule.project_id,
                    None,
                    text,
                    None,
                    None,
                    &[],
                    None,
                    UsageKind::Schedule,
                    Some(&profile.id),
                    None,
                );
                let (ok, detail) = match response {
                    Ok(response) => match response.error {
                        Some(error) => (false, error),
                        None => (true, response.text),
                    },
                    Err(error) => (false, error),
                };
                (label, ok, detail)
            }
        };
        self.schedules.mark_run(id, now)?;
        let _ = self.notifications.append(
            crate::notifications::NotificationKind::Dispatched,
            if ok {
                "Schedule ran"
            } else {
                "Schedule failed"
            },
            &format!("{target}: {detail}"),
            None,
            Some(id),
        );
        Ok(ScheduleRun {
            schedule_id: id.to_string(),
            target,
            ok,
            detail,
            at: now,
        })
    }

    /// Run every enabled schedule whose next time has passed.
    pub fn run_due_schedules(&self) -> Result<Vec<ScheduleRun>, String> {
        let due = self.schedules.due(chrono::Utc::now())?;
        let mut runs = Vec::new();
        for schedule in due {
            // An archived specialist does not run. Keep its schedules visible
            // for review without holding up unrelated due work.
            if self
                .profiles
                .get(&schedule.project_id, &schedule.profile_id)?
                .archived
            {
                self.schedules.set_enabled(&schedule.id, false)?;
                continue;
            }
            if let ScheduleTarget::Card { id } = &schedule.target {
                if self
                    .board
                    .card(id)
                    .is_ok_and(|card| card.owner_profile != schedule.profile_id)
                {
                    self.schedules.set_enabled(&schedule.id, false)?;
                    continue;
                }
            }
            match &schedule.target {
                ScheduleTarget::Goal { id } => {
                    runs.push(crate::goals::run(self, &schedule, id, true)?)
                }
                ScheduleTarget::Recipe { .. } => {
                    runs.push(crate::recipes::fire(self, &schedule, true)?)
                }
                ScheduleTarget::HostProbe { .. } => {
                    runs.push(crate::hosts::fire_probe(self, &schedule, true)?)
                }
                _ => runs.push(self.run_schedule(&schedule.id)?),
            }
        }
        Ok(runs)
    }

    /// Automatic run with the circuit breaker: bounded retries per card.
    /// A run that fails `max_attempts` consecutive times blocks the card with
    /// the recorded reason and notifies the operator. The attempt count lives
    /// in the card's metadata via the board's event log; a successful run
    /// resets it.
    pub fn auto_run_card(
        &self,
        card_id: &str,
        max_attempts: u32,
    ) -> Result<crate::card_run::CardRunOutcome, String> {
        let outcome =
            crate::card_run::run_card(self, card_id, &crate::card_run::CardRunPolicy::default())?;
        // Review decisions and block recurrence are not failed runs. Count
        // recorded run outcomes since the last verified candidate instead.
        let failures = crate::card_run::consecutive_failures(&self.board, card_id)?;
        if (outcome.status == "failed" || outcome.status == "blocked") && failures >= max_attempts {
            let reason = format!("circuit breaker: {failures} consecutive failed runs");
            // Record the breaker's block so the card ends Blocked with the
            // reason (a recurrence-triaged card would otherwise sit in
            // Triage with no active block).
            let _ = self
                .board
                .force_block(card_id, crate::board::BlockKind::Capability, &reason);
            let _ = self.notifications.append(
                crate::notifications::NotificationKind::Blocked,
                "Circuit breaker",
                &format!("card {card_id} {reason}"),
                Some(card_id),
                None,
            );
            return Ok(crate::card_run::CardRunOutcome {
                card_id: outcome.card_id,
                status: "circuit_broken".to_string(),
                card_state: outcome.card_state,
                steps: outcome.steps,
                checks: outcome.checks,
                error: Some(reason),
                steps_summary: outcome.steps_summary,
                instructions: outcome.instructions,
            });
        }
        Ok(outcome)
    }

    /// One chat answer through the agent loop: the model gets native schemas
    /// for every tool the orchestrator's permissions allow, calls them over
    /// several turns (Ask-gated calls wait for the operator like workers),
    /// and each reasoning, answer, tool call and tool result goes to `sink`
    /// as it happens.
    #[allow(clippy::too_many_arguments)]
    fn chat_agent_turn(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        message_index: Option<i64>,
        provider: &ProviderConfig,
        secret: Option<String>,
        permit: Option<crate::concurrency::OwnedPermit>,
        remaining: Vec<ModelTarget>,
        system: &str,
        input: &str,
        attachments: &[ChatAttachment],
        transcript: &[crate::sessions::TranscriptEntry],
        answers: &[crate::interactions::Interaction],
        sink: Option<&mut dyn FnMut(chat_model::ChatEvent)>,
        kind: UsageKind,
        instruction_paths: &mut Vec<String>,
        command: Option<(&Command, &str)>,
        first_task: Option<crate::agent::ToolCall>,
        task_parent: &std::sync::Mutex<Option<crate::sessions::Session>>,
        profile: &Arc<crate::profiles::Profile>,
        editor: Option<&crate::editor_chat::Editor<'_>>,
    ) -> Result<ChatTurn, String> {
        let default_agent = self.profile_agent(profile)?;
        let selected_agent = match command.and_then(|(command, _)| command.agent.as_deref()) {
            Some(name) if name != default_agent.name => Some(
                self.agents
                    .resolve(name, project_id)?
                    .ok_or_else(|| format!("Unknown command agent: {name}"))?,
            ),
            _ => None,
        };
        let agent = selected_agent.as_ref().unwrap_or(&default_agent);
        // The operator chose "allow everything" for the orchestrator; seed
        // that once so a fresh controller is not silently tool-less. A saved
        // set (edited in Agents) is never overwritten.
        if agent.name == self.agents.global()?.name
            && !self.permissions.saved(&agent.name).unwrap_or(true)
        {
            let _ = self.permissions.set(
                &agent.name,
                &crate::tool_permissions::PermissionSet::new(
                    crate::tool_permissions::ToolPermission::Allow,
                ),
            );
        }
        let registry = ToolRegistry::for_platform(self.platform);
        let ceilings = self.specialist_ceilings(profile, false)?;
        let mut schemas = crate::subagents::schemas(
            self,
            project_id,
            &agent.name,
            std::slice::from_ref(&agent.tool_allow),
            &[],
        )?;
        if let Some(editor) = editor {
            let permission = self.permissions.get(&agent.name)?;
            schemas.extend(
                crate::editor_chat::TOOLS
                    .into_iter()
                    .filter(|name| editor.supports(name))
                    .filter(|name| {
                        agent.tool_allow.is_empty()
                            || agent.tool_allow.iter().any(|allowed| allowed == name)
                    })
                    .filter(|name| permission.advertises(project_id, name))
                    .filter_map(crate::tools::schema),
            );
        }
        schemas.retain(|schema| {
            schema["name"].as_str().is_some_and(|name| {
                self.platform.allows_tool(name)
                    && profile.tool_available(name)
                    && ceilings.iter().all(|set| set.advertises(project_id, name))
            })
        });

        let (sender, receiver) = std::sync::mpsc::channel::<chat_model::ChatEvent>();
        let adapter = crate::chat_tools::ProviderAdapter::new(
            provider.clone(),
            secret,
            schemas,
            Some(sender.clone()),
        );
        // A project's chat without a session keeps one snapshot per project.
        let (scope, scope_id) = match session_id {
            Some(id) => ("session", id.to_string()),
            None => ("chat", project_id.to_string()),
        };
        let adapter = adapter.with_context_sink(crate::chat_tools::ContextSink {
            ledger: self.usage.clone(),
            scope: scope.to_string(),
            scope_id: scope_id.clone(),
        });
        let record = adapter.record();
        let project_settings = self
            .board
            .project_settings(project_id)
            .map_err(|err| err.to_string())?;
        let policy = crate::agent::ProjectPolicy {
            inference: crate::chat_tools::ProviderAdapter::route_for(provider),
            local_only: project_settings.local_only,
            offline: project_settings.offline,
        };
        let mut adapter = adapter.with_failover(
            permit,
            crate::chat_tools::Failover {
                providers: self.providers.clone(),
                gate: self.gate.clone(),
                local_only: policy.local_only || policy.offline,
            },
            remaining,
        );
        if let Some(id) = session_id {
            adapter =
                adapter.with_cancellation(crate::subagents::Cancellation::new(&self.sessions, id));
        }
        let vision = provider.accepts_images(&provider.model);
        let mut earlier = Vec::new();
        if !answers.is_empty() {
            earlier.push(ModelMessage::User(crate::interactions::operator_answers(
                answers,
            )));
        }
        for (index, entry) in transcript.iter().enumerate() {
            match entry.role.as_str() {
                "assistant" | "assistant_interrupted" => earlier.push(ModelMessage::Assistant {
                    text: entry.text.clone(),
                    tool_calls: Vec::new(),
                }),
                "user" | "steer" | "queued" | "forge_event" => {
                    let records = transcript
                        .get(index + 1)
                        .filter(|next| next.role == "attachments")
                        .and_then(|next| {
                            serde_json::from_str::<RecordedAttachments>(&next.text).ok()
                        })
                        .map(|row| {
                            row.ids
                                .iter()
                                .filter_map(|id| self.attachments.get(id).ok().flatten())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let (text, images) = chat_user_parts(&entry.text, &records, vision);
                    earlier.push(if images.is_empty() {
                        ModelMessage::User(text)
                    } else {
                        ModelMessage::UserImages { text, images }
                    });
                }
                _ => {}
            }
        }
        let project = self.board.project(project_id).ok();
        let root_path = project
            .as_ref()
            .map(|project| self.workspace_root(project))
            .transpose()?
            .flatten();
        let project_root = root_path.as_deref();
        let saved = session_id
            .map(|id| self.sessions.instructions(id))
            .transpose()?
            .flatten();
        let mut instructions = crate::instructions::Instructions::new(project_root, saved);
        if let Some(project) = project.as_ref() {
            instructions.load_initial(&profile.instruction_root(&self.dir), &project.instructions);
        }
        let root = project_root
            .map(PathBuf::from)
            .unwrap_or_else(|| scratch_root().join("chat"));
        if self.on_phone() {
            crate::platform::assert_phone_workspace(Some(&self.dir), &root)?;
        }
        let _ = std::fs::create_dir_all(&root);
        let workspace = Workspace::new(root);
        let ctx = ToolContext {
            root: workspace.root.clone(),
            workspace: Arc::new(workspace),
            card_id: session_id.unwrap_or("chat").to_string(),
            owner: agent.name.clone(),
            services: crate::tools::ToolServices {
                platform: self.platform,
                memory: Some(self.profile_memory(profile)?),
                profile: Some(profile.clone()),
                plugins: Some(self.plugins.clone()),
                lsp: Some(self.lsp.clone()),
                providers: Some(self.providers.as_ref()),
                extensions: Some(self.extensions.clone()),
                schedules: Some(self.schedules.clone()),
                messaging: Some(self.messaging.clone()),
                agent: Some(agent.name.clone()),
                project: Some(project_id.to_string()),
                state_dir: Some(self.dir.clone()),
                attachment_scope: Some((
                    self.attachments.clone(),
                    attachment_scope(project_id, session_id),
                )),
            },
            board: Some(self.board.clone()),
            journal: Journal::open(&self.dir.join("journal.db"))
                .ok()
                .map(Arc::new),
        };
        let mut sink = sink;
        let checkpoint =
            session_id
                .filter(|_| project_root.is_some())
                .map(|id| crate::checkpoints::RunScope {
                    store: &self.checkpoints,
                    session: Some(id),
                    card: None,
                    message_index,
                });
        let expanded = command
            .map(|(command, args)| {
                command.expand(args, project_root, |shell| {
                    custom_commands::run_shell(
                        self, agent, &registry, &ctx, session_id, shell, &mut sink, checkpoint,
                    )
                })
            })
            .transpose()?;
        let (goal, images) =
            chat_user_parts(expanded.as_deref().unwrap_or(input), attachments, vision);
        let observer_sender = std::sync::Mutex::new(sender);
        let observer = move |event: chat_model::ChatEvent| {
            if let Ok(sender) = observer_sender.lock() {
                let _ = sender.send(event);
            }
        };
        let usage_session = attachment_scope(project_id, session_id);
        let task_attachments: Vec<_> = attachments
            .iter()
            .map(|record| record.id.as_str())
            .collect();
        let run_context = RunContext::chat(
            RunIdentity::of(&ctx, &agent.name, session_id),
            Some(&self.permissions),
            false,
            &ceilings,
            &agent.tool_allow,
        );

        let direct = first_task.is_some();
        let (result, steps) = std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                let loop_ = crate::agent::AgentLoop::new(
                    crate::agent::InferenceRouter::new(vec![Box::new(adapter)]),
                    registry,
                );
                let options = crate::agent::RunOptions {
                    agent: Some(agent),
                    traces: Some(self.traces.as_ref()),
                    usage: Some(self.usage.as_ref()),
                    usage_kind: kind,
                    usage_session_id: Some(&usage_session),
                    plugins: Some(self.plugins.as_ref()),
                    history: Some(&earlier),
                    user_images: &images,
                    audit_goal: Some(input),
                    system_extra: Some(system),
                    observer: Some(&observer),
                    editor,
                    editor_turn: message_index,
                    sessions: session_id.map(|_| self.sessions.as_ref()),
                    session_id,
                    initial_user_recorded: true,
                    tool_errors_to_model: true,
                    checkpoint,
                    interactions: Some(crate::tools::InteractionContext {
                        controller: self,
                        card_id: None,
                        session_id,
                    }),
                    interaction_wait: self.interaction_wait,
                    task_parent: Some(task_parent),
                    task_attachments: &task_attachments,
                    first_task,
                    ..crate::agent::RunOptions::default()
                };
                let outcome = loop_.run_with_instructions(
                    &goal,
                    policy,
                    &ctx,
                    &run_context,
                    options,
                    Some(&mut instructions),
                );
                drop(observer);
                outcome
            });
            // Forward events on this thread while the loop runs; the channel
            // closes when the loop's adapter and observer are dropped.
            for event in receiver.iter() {
                if let Some(sink) = sink.as_mut() {
                    sink(event);
                }
            }
            match run.join() {
                Ok(Ok(steps)) => (Ok(()), steps),
                Ok(Err(err)) => (Err(err.to_string()), Vec::new()),
                Err(_) => (Err("the chat run panicked".to_string()), Vec::new()),
            }
        });
        *instruction_paths = instructions.paths();
        if let Some(id) = session_id {
            self.sessions.save_instructions(id, &instructions)?;
        }
        result?;
        let record = record.lock().map_err(|e| e.to_string())?.clone();
        let context = self.usage.context(scope, &scope_id).ok().flatten();
        let stopped = task_parent
            .lock()
            .ok()
            .and_then(|s| s.as_ref().map(|s| s.id.clone()))
            .is_some_and(|id| self.sessions.is_stopped(&id));
        if stopped {
            return Err("Session stopped.".into());
        }
        let direct_only = direct && record.turns == 0;
        let text = if direct_only {
            let output = steps
                .last()
                .ok_or("Subagent did not start.")?
                .result
                .output
                .clone();
            if let Some(error) = output.strip_prefix("error: ") {
                return Err(error.to_string());
            }
            output
        } else {
            record.last_text
        };
        Ok(ChatTurn {
            context,
            text,
            thinking: Some(record.thinking).filter(|text| !text.is_empty()),
            tools_used: steps.into_iter().filter_map(|step| step.tool).collect(),
            model: (!direct_only).then_some(record.model),
        })
    }

    /// A stored root must still be the session's enrolled workspace or the
    /// card's recorded worktree. Rewind never provisions a checkout.
    fn checkpoint_root(
        &self,
        root: &std::path::Path,
        project: &str,
        card: Option<&str>,
    ) -> Result<(), String> {
        if root.as_os_str().is_empty() {
            return Ok(());
        }
        let mut locations = self
            .board
            .project(project)
            .map_err(|err| err.to_string())?
            .directory
            .into_iter()
            .collect::<Vec<_>>();
        if let Some(card) = card {
            if let Some((path, ..)) = self.forge.worktree_get(card)? {
                locations.push(path);
            }
        }
        if locations
            .iter()
            .any(|path| std::fs::canonicalize(path).is_ok_and(|path| path == root))
        {
            Ok(())
        } else {
            Err("The checkpoint workspace is no longer enrolled.".into())
        }
    }

    fn chat_rewind_project(&self, session: &str) -> Result<String, String> {
        if self
            .sessions
            .is_card_run(session)
            .map_err(|err| err.to_string())?
        {
            return Err("Restore card runs from the card transcript.".into());
        }
        self.sessions
            .get(session)
            .map_err(|err| err.to_string())?
            .map(|session| session.project)
            .ok_or_else(|| "Chat session not found.".into())
    }

    fn chat_rewind_rows(
        &self,
        id: &str,
        boundary: i64,
        retry: bool,
        step: usize,
        entries: &[crate::sessions::TranscriptEntry],
    ) -> Result<Vec<crate::checkpoints::Checkpoint>, String> {
        let active: std::collections::HashSet<_> = entries
            .iter()
            .filter(|entry| !entry.reverted || (retry && entry.redoable))
            .map(|entry| entry.index)
            .collect();
        Ok(self
            .checkpoints
            .list(Some(id), None)?
            .into_iter()
            .filter(|row| {
                row.message_index.is_some_and(|index| {
                    active.contains(&index)
                        && (index > boundary || (index == boundary && row.step >= step))
                })
            })
            .collect())
    }

    fn apply_session_undo(
        &self,
        id: &str,
        boundary: Option<i64>,
        rows: Vec<crate::checkpoints::Checkpoint>,
        prior: Option<(String, Option<i64>, String)>,
        force: bool,
    ) -> Result<crate::checkpoints::RestoreReport, String> {
        let (report, mut reverse) = self.checkpoints.restore(rows, force)?;
        let marker = if let Some((marker, _, plan)) = prior {
            reverse.merge(serde_json::from_str(&plan).map_err(|err| err.to_string())?);
            marker
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        self.sessions
            .mark_reverted(
                id,
                &marker,
                boundary,
                &serde_json::to_string(&reverse).map_err(|err| err.to_string())?,
            )
            .map_err(|err| err.to_string())?;
        Ok(report)
    }

    pub(crate) fn rewind_session(
        &self,
        id: &str,
        redo: bool,
        force: bool,
    ) -> Result<crate::checkpoints::RestoreReport, String> {
        let _lease = self.checkpoints.session_lease(id)?;
        let session = self
            .sessions
            .get(id)
            .map_err(|err| err.to_string())?
            .ok_or("Session not found.")?;
        let card = self
            .sessions
            .card_for_session(id)
            .map_err(|err| err.to_string())?;
        if let Some(card) = card.as_deref() {
            self.check_card_idle(card)?;
        }
        if redo {
            let (marker, _, json) = self
                .sessions
                .rewind(id)
                .map_err(|err| err.to_string())?
                .ok_or("There is no undo to redo.")?;
            let plan: crate::checkpoints::Plan =
                serde_json::from_str(&json).map_err(|err| err.to_string())?;
            self.checkpoint_root(&plan.root, &session.project, card.as_deref())?;
            let report = self.checkpoints.redo(&plan, force)?;
            self.sessions
                .mark_redone(id, &marker)
                .map_err(|err| err.to_string())?;
            return Ok(report);
        }
        if let Some(card) = card.as_deref() {
            let rows = self
                .checkpoints
                .list(None, Some(card))?
                .into_iter()
                .filter(|row| row.session_id.as_deref() == Some(id))
                .collect::<Vec<_>>();
            if rows.is_empty() {
                return Err("There is no checkpoint for this card run.".into());
            }
            for row in &rows {
                self.checkpoint_root(&row.root, &session.project, Some(card))?;
            }
            return self.apply_session_undo(id, None, rows, None, force);
        }
        let entries = self
            .sessions
            .transcript(id)
            .map_err(|err| err.to_string())?;
        let boundary = entries
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, entry)| {
                if entry.reverted {
                    return None;
                }
                if matches!(entry.role.as_str(), "steer" | "queued" | "forge_event") {
                    return Some(entry.index);
                }
                if entry.role != "user" {
                    return None;
                }
                let command = entries[i + 1..]
                    .iter()
                    .find(|next| next.role != "attachments")
                    .is_some_and(|next| {
                        next.role == "system" && next.text.starts_with("custom command: ")
                    });
                (!entry.text.trim_start().starts_with('/') || command).then_some(entry.index)
            })
            .ok_or("There is no agent turn to undo.")?;
        let rows = self.chat_rewind_rows(id, boundary, false, 0, &entries)?;
        for row in &rows {
            self.checkpoint_root(&row.root, &session.project, None)?;
        }
        self.apply_session_undo(id, Some(boundary), rows, None, force)
    }

    fn check_card_idle(&self, id: &str) -> Result<crate::board::Card, String> {
        let card = self.board.card(id).map_err(|err| err.to_string())?;
        if card.status == crate::board::CardStatus::Running {
            Err("Wait for the card run to finish before restoring.".into())
        } else {
            Ok(card)
        }
    }

    pub(crate) fn checkpoint_action(
        &self,
        checkpoint: &crate::checkpoints::Checkpoint,
        force: Option<bool>,
    ) -> Result<serde_json::Value, String> {
        if let Some(card_id) = checkpoint.card_id.as_deref() {
            let session = checkpoint.session_id.as_deref();
            let _lease = session
                .map(|id| self.checkpoints.session_lease(id))
                .transpose()?;
            let card = self.check_card_idle(card_id)?;
            self.checkpoint_root(&checkpoint.root, &card.project_id, Some(card_id))?;
            return match force {
                Some(force) => {
                    let rows = self.checkpoints.card_rows(checkpoint)?;
                    let report = if let Some(session) = session {
                        self.apply_session_undo(session, None, rows, None, force)?
                    } else {
                        self.checkpoints.restore(rows, force)?.0
                    };
                    Ok(serde_json::json!(report))
                }
                None => self
                    .checkpoints
                    .card_preview(checkpoint)
                    .map(|preview| serde_json::json!(preview)),
            };
        }
        let id = checkpoint
            .session_id
            .as_deref()
            .ok_or("Checkpoint has no chat session.")?;
        let boundary = checkpoint
            .message_index
            .ok_or("Checkpoint has no message index.")?;
        let _lease = self.checkpoints.session_lease(id)?;
        let project = self.chat_rewind_project(id)?;
        let entries = self
            .sessions
            .transcript(id)
            .map_err(|err| err.to_string())?;
        let entry = entries
            .iter()
            .find(|entry| entry.index == boundary)
            .ok_or("Checkpoint turn not found.")?;
        let prior = self
            .sessions
            .rewind(id)
            .map_err(|err| err.to_string())?
            .filter(|(_, index, _)| *index == Some(boundary));
        let retry = prior.is_some() && entry.redoable;
        if entry.reverted && !retry {
            return Err("This turn is already reverted.".into());
        }
        let rows = self.chat_rewind_rows(id, boundary, retry, checkpoint.step, &entries)?;
        for row in &rows {
            self.checkpoint_root(&row.root, &project, None)?;
        }
        match force {
            Some(force) => self
                .apply_session_undo(id, Some(boundary), rows, prior, force)
                .map(|report| serde_json::json!(report)),
            None => self
                .checkpoints
                .preview(Some(checkpoint), rows)
                .map(|preview| serde_json::json!(preview)),
        }
    }

    /// At startup, sessions still marked running or waiting that cannot have
    /// a live run become unknown, for the operator to reconcile: card-run
    /// and child sessions (their loop lived in the previous process), and
    /// sessions of a project that no longer exists. Root chat sessions stay
    /// open across restarts. Returns how many were marked.
    pub fn reconcile_orphan_sessions(&self) -> usize {
        let Ok(sessions) = self.sessions.list(None) else {
            return 0;
        };
        let mut marked = 0;
        for session in sessions {
            if !matches!(
                session.status,
                crate::sessions::SessionStatus::Running | crate::sessions::SessionStatus::Waiting
            ) {
                continue;
            }
            let card_run = self.sessions.is_card_run(&session.id).unwrap_or(false);
            if card_run && session.status == crate::sessions::SessionStatus::Waiting {
                let queued = session
                    .card_id
                    .as_deref()
                    .and_then(|card| self.board.model_phase_wait(card).ok().flatten())
                    .and_then(|intent| {
                        serde_json::from_str::<crate::card_run::PhaseHandoff>(&intent).ok()
                    })
                    .is_some_and(|handoff| handoff.session_id == session.id);
                if queued {
                    continue;
                }
                let parked = self
                    .interactions
                    .list(crate::interactions::Filter {
                        session: Some(&session.id),
                        ..Default::default()
                    })
                    .is_ok_and(|items| {
                        items.into_iter().any(|item| {
                            item.card_id.as_ref().is_some_and(|card| {
                                self.board
                                    .owns_interaction_block(card, &item.block_reason())
                                    .unwrap_or(false)
                            }) && (item.state == crate::interactions::State::Pending
                                || self.resume_interaction(&item).is_ok())
                        })
                    });
                if parked {
                    continue;
                }
            }
            let orphaned = self.board.project(&session.project).is_err();
            if (card_run || orphaned || session.parent_id.is_some())
                && self
                    .sessions
                    .set_status(&session.id, crate::sessions::SessionStatus::Unknown)
                    .is_ok()
            {
                let _ = self.sessions.append(
                    &session.id,
                    "system",
                    if session.parent_id.is_some() {
                        "controller restarted while this subagent was live; outcome unknown"
                    } else if card_run {
                        "controller restarted while this card run was live; outcome unknown"
                    } else {
                        "project no longer exists; outcome unknown"
                    },
                );
                marked += 1;
            }
        }
        marked
    }

    /// Running cards with no live worker: the open attempt has no worker run,
    /// or the run's last heartbeat is older than `timeout`. This is a report
    /// only; the operator decides with `release_card`. Nothing is replayed.
    pub fn stalled_cards(
        &self,
        project_id: &str,
        timeout: chrono::Duration,
    ) -> Result<Vec<Value>, String> {
        let cutoff = chrono::Utc::now() - timeout;
        let mut out = Vec::new();
        for card in self.board.cards(project_id).map_err(|e| e.to_string())? {
            if card.status != CardStatus::Running {
                continue;
            }
            let attempts = self.board.attempts(&card.id).map_err(|e| e.to_string())?;
            for open in attempts.iter().filter(|a| a.finished_at.is_none()) {
                let run = self
                    .lifecycle
                    .run_for_attempt(&open.id)
                    .map_err(|e| e.to_string())?;
                let (last_seen, reason) = match &run {
                    Some(run) => (
                        run.last_heartbeat,
                        format!("worker {} stopped sending heartbeats", run.worker),
                    ),
                    None => (
                        open.reserved_at,
                        "no worker picked up the reserved attempt".to_string(),
                    ),
                };
                if last_seen <= cutoff {
                    out.push(json!({
                        "card_id": card.id,
                        "title": card.title,
                        "attempt_id": open.id,
                        "last_seen": last_seen.to_rfc3339(),
                        "reason": reason,
                    }));
                }
            }
        }
        Ok(out)
    }

    /// Operator release of a running card: finish its open attempt and return
    /// it to Ready so it frees its capacity slot. Refused unless running.
    pub fn release_card(&self, card_id: &str) -> Result<crate::board::Card, String> {
        if self
            .board
            .best_of_active(card_id)
            .map_err(|e| e.to_string())?
        {
            return Err("Best-of attempts cannot be released to the single-run queue.".into());
        }
        let card = self.board.card(card_id).map_err(|e| e.to_string())?;
        if card.status != CardStatus::Running {
            return Err(format!(
                "only a running card can be released; this card is {:?}",
                card.status
            ));
        }
        let attempts = self.board.attempts(card_id).map_err(|e| e.to_string())?;
        for attempt in attempts.iter().filter(|a| a.finished_at.is_none()) {
            self.board
                .retry_attempt(&attempt.id)
                .map_err(|e| e.to_string())?;
        }
        if let Ok(Some(run)) = self.lifecycle.run_for_card(card_id) {
            let _ = self.lifecycle.fail(&run.id, "released by the operator");
        }
        self.board.card(card_id).map_err(|e| e.to_string())
    }

    /// Automatic sweep: run every Ready card whose execution override opts
    /// into auto_run, bounded by dispatch capacity. Called from the server
    /// sweep; each card goes through the same run_card verification and
    /// landing path a worker would.
    pub fn auto_sweep(&self) -> Result<Vec<crate::card_run::CardRunOutcome>, String> {
        let mut outcomes = Vec::new();
        for parent in self.board.ready_for_assembly().map_err(|e| e.to_string())? {
            if let Some(outcome) = self.resume_delegated_parent(&parent)? {
                outcomes.push(outcome);
            }
        }
        for project in self.board.projects().map_err(|e| e.to_string())? {
            let cards = self.board.cards(&project.id).map_err(|e| e.to_string())?;
            for card in cards.iter().filter(|card| card.status == CardStatus::Ready) {
                if card.recipe.is_some() {
                    if self
                        .board
                        .recipe_retry(&card.id)
                        .map_err(|e| e.to_string())?
                    {
                        outcomes.push(crate::card_run::run_card(
                            self,
                            &card.id,
                            &Default::default(),
                        )?);
                    }
                    continue;
                }
                if self
                    .board
                    .best_of_active(&card.id)
                    .map_err(|e| e.to_string())?
                {
                    continue;
                }
                let wants = self
                    .overrides
                    .get(&card.id)
                    .ok()
                    .flatten()
                    .map(|override_| override_.auto_run)
                    .unwrap_or(false);
                if !wants {
                    continue;
                }
                let max_attempts = self
                    .overrides
                    .get(&card.id)
                    .ok()
                    .flatten()
                    .map(|override_| override_.auto_max_attempts)
                    .filter(|bound| *bound > 0)
                    .unwrap_or(3);
                let outcome = self.auto_run_card(&card.id, max_attempts)?;
                outcomes.push(outcome);
            }
        }
        Ok(outcomes)
    }

    pub(crate) fn resume_delegated_parent(
        &self,
        parent: &str,
    ) -> Result<Option<crate::card_run::CardRunOutcome>, String> {
        if self
            .board
            .ready_for_assembly()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|id| id == parent)
        {
            return crate::card_run::run_card(self, parent, &Default::default()).map(Some);
        }
        Ok(None)
    }

    /// Drain provider queues FIFO: for each provider with queued work, pop
    /// items while a permit is available and run them. A schedule item re-runs
    /// through run_schedule (which re-checks the gate); a card item readies and
    /// dispatches. Items whose provider is still busy stay queued.
    pub fn drain_provider_queues(&self) -> Result<Value, String> {
        std::thread::scope(|workers| {
            self.drain_provider_queues_in(
                |prepared| {
                    workers.spawn(move || crate::best_of::run(self, prepared));
                },
                |card, queued| crate::card_run::resume_phase(self, card, queued).map(Some),
            )
        })
    }

    pub(crate) fn spawn_queued_workers(self: &Arc<Self>) -> Result<Value, String> {
        self.drain_provider_queues_in(
            |prepared| {
                let c = Arc::clone(self);
                std::thread::spawn(move || crate::best_of::run(&c, prepared));
            },
            |card, queued| {
                let c = Arc::clone(self);
                let card = card.to_owned();
                std::thread::spawn(move || {
                    if let Err(error) = crate::card_run::resume_phase(&c, &card, queued) {
                        eprintln!("Could not resume queued model phase for card {card}: {error}");
                    }
                });
                Ok(None)
            },
        )
    }

    fn drain_provider_queues_in(
        &self,
        mut launch: impl FnMut(crate::best_of::Prepared),
        mut launch_phase: impl FnMut(
            &str,
            crate::card_run::QueuedPhase,
        ) -> Result<Option<crate::card_run::CardRunOutcome>, String>,
    ) -> Result<Value, String> {
        let _drain = self.queue_drain.lock().map_err(|e| e.to_string())?;
        crate::best_of::enqueue(self)?;
        let mut report = json!({ "ran": 0, "failed": 0, "deferred": 0 });
        for (provider_id, depth) in self.queue.depths()? {
            // Visit at most the items queued when the drain began: an item
            // that defers again is re-queued at the back and must not be
            // picked up again in the same drain.
            for _ in 0..depth {
                if let Some(item) = self
                    .queue
                    .head(&provider_id)?
                    .filter(|item| item.kind == "card_phase")
                {
                    if self.card_streams.active(&item.target_id).is_some() {
                        // A live waiter removes its own row or parks the card.
                        break;
                    }
                    let Some((intent, handoff)) = self.queued_model_phase(&item)? else {
                        self.queue.remove(&item.id)?;
                        continue;
                    };
                    let session = self
                        .sessions
                        .get(&handoff.session_id)
                        .map_err(|e| e.to_string())?;
                    if session.is_none_or(|s| s.status != crate::sessions::SessionStatus::Waiting) {
                        self.board
                            .cancel_model_phase(
                                &item.target_id,
                                &intent,
                                "The queued model phase was stopped.",
                            )
                            .map_err(|e| e.to_string())?;
                        self.queue.remove(&item.id)?;
                        continue;
                    }
                    let Ok(permit) = self.gate.try_acquire_owned(&provider_id) else {
                        break;
                    };
                    let outcome = launch_phase(
                        &item.target_id,
                        crate::card_run::QueuedPhase {
                            intent,
                            handoff,
                            permit,
                        },
                    )?;
                    let Some(outcome) = outcome else {
                        // The worker takes ownership of this head item.
                        report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                        break;
                    };
                    if outcome.status == "waiting_on_model" {
                        report["deferred"] = json!(report["deferred"].as_u64().unwrap_or(0) + 1);
                        break;
                    }
                    let key = if outcome.status == "failed" {
                        "failed"
                    } else {
                        "ran"
                    };
                    report[key] = json!(report[key].as_u64().unwrap_or(0) + 1);
                    continue;
                }
                if let Some(item) = self
                    .queue
                    .head(&provider_id)?
                    .filter(|item| item.kind == "recipe")
                {
                    let running = item
                        .target_id
                        .split('/')
                        .next()
                        .and_then(|card| self.card_streams.active(card))
                        .is_some();
                    if running {
                        break;
                    }
                    self.queue.remove(&item.id)?;
                    continue;
                }
                // Probe for capacity, then release it: the run takes its own
                // permit. Holding this one made every run at a cap of 1 defer
                // and re-queue forever.
                match self.gate.try_acquire(&provider_id) {
                    Ok(probe) => drop(probe),
                    Err(_) => break,
                }
                let item = match self.queue.dequeue(&provider_id)? {
                    Some(item) => item,
                    None => break,
                };
                if item.kind == "best_of" {
                    use crate::best_of::Wake;
                    match crate::best_of::prepare(self, &item) {
                        Ok(Wake::Run(prepared)) => {
                            launch(prepared);
                            report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                        }
                        Ok(Wake::Deferred) => {
                            self.queue.restore(&item)?;
                            report["deferred"] =
                                json!(report["deferred"].as_u64().unwrap_or(0) + 1);
                            break;
                        }
                        Ok(Wake::Stale) => {}
                        Err(e) => {
                            self.queue.restore(&item)?;
                            return Err(e);
                        }
                    }
                    continue;
                }
                let outcome = match item.kind.as_str() {
                    // A run that deferred again has re-queued itself; count it
                    // as deferred, not ran.
                    "schedule" => self.run_schedule(&item.target_id).and_then(|run| {
                        if run.detail.starts_with("deferred") {
                            Err(format!("schedule {} deferred again", item.target_id))
                        } else if run.ok {
                            Ok(format!("schedule {} ran", item.target_id))
                        } else {
                            Ok(format!("schedule {} failed", item.target_id))
                        }
                    }),
                    "card" => self
                        .board
                        .ready(&item.target_id)
                        .map_err(|e| e.to_string())
                        .and_then(|_| {
                            self.tick(&item.project_id).map(|tick| {
                                format!(
                                    "card {} {}",
                                    item.target_id,
                                    if tick.reserved.contains(&item.target_id) {
                                        "reserved"
                                    } else {
                                        "not dispatched"
                                    }
                                )
                            })
                        }),
                    other => Err(format!("unknown queue kind '{other}'")),
                };
                match outcome {
                    Ok(_) => {
                        report["ran"] = json!(report["ran"].as_u64().unwrap_or(0) + 1);
                    }
                    Err(err) if err.ends_with("deferred again") => {
                        // run_schedule already re-queued it.
                        report["deferred"] = json!(report["deferred"].as_u64().unwrap_or(0) + 1);
                    }
                    Err(_) => {
                        // Re-queue at the back so a failing item cannot spin.
                        self.queue.enqueue(
                            &provider_id,
                            &item.kind,
                            &item.target_id,
                            &item.project_id,
                        )?;
                        report["failed"] = json!(report["failed"].as_u64().unwrap_or(0) + 1);
                    }
                }
            }
        }
        Ok(report)
    }

    /// Dispatch eligible cards and record one intent per new attempt.
    pub fn tick(&self, project_id: &str) -> Result<TickReport, String> {
        let reconciled = self.reconcile_before_dispatch(|_| ("unchanged".to_string(), false))?;
        crate::spending::refresh_pauses(self, project_id)?;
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
                    if self.reserve_card(project_id, &card_id, &attempt_id)? {
                        reserved.push(card_id);
                    }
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

    pub(crate) fn reserve_card(
        &self,
        project: &str,
        card: &str,
        attempt_id: &str,
    ) -> Result<bool, String> {
        let Some(attempt) = self
            .dispatcher
            .claim(project, card, attempt_id, &self.lifecycle)
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        self.record_reservation(card, &attempt)?;
        Ok(true)
    }

    pub(crate) fn reserve_model_phase(
        &self,
        card: &crate::board::Card,
        handoff: &str,
    ) -> Result<bool, String> {
        let attempt = format!("attempt-{}", uuid::Uuid::new_v4());
        let Some(attempt) = self
            .dispatcher
            .claim_model_phase(
                &card.project_id,
                &card.id,
                &attempt,
                &self.lifecycle,
                handoff,
            )
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        self.record_reservation(&card.id, &attempt)?;
        Ok(true)
    }

    fn record_reservation(
        &self,
        card: &str,
        attempt: &crate::board::Attempt,
    ) -> Result<(), String> {
        self.journal
            .begin_intent(card, &attempt.id, "run", "", "unchanged")
            .map_err(|e| e.to_string())?;
        let _ = self.notifications.append(
            NotificationKind::Dispatched,
            "Run dispatched",
            &format!("Reserved attempt {} for {card}", attempt.id),
            Some(card),
            None,
        );
        let assignment = self
            .board
            .child_assignment(card)
            .map_err(|e| e.to_string())?;
        self.budgets
            .initialize_budget(
                card,
                &assignment.map_or_else(Budget::boundless, |child| child.budget),
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn queued_model_phase(
        &self,
        item: &crate::provider_queue::QueuedItem,
    ) -> Result<Option<(String, crate::card_run::PhaseHandoff)>, String> {
        let Some(intent) = self
            .board
            .model_phase_wait(&item.target_id)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let handoff = serde_json::from_str::<crate::card_run::PhaseHandoff>(&intent)
            .map_err(|e| e.to_string())?;
        Ok(
            (handoff.queue_id == item.id && handoff.model.provider_id == item.provider_id)
                .then_some((intent, handoff)),
        )
    }

    pub(crate) fn cancel_queue_item(&self, id: &str) -> Result<bool, String> {
        for (provider, _) in self.queue.depths()? {
            if let Some(item) = self
                .queue
                .items(&provider)?
                .into_iter()
                .find(|item| item.id == id && item.kind == "card_phase")
            {
                if let Some((intent, handoff)) = self.queued_model_phase(&item)? {
                    self.board
                        .cancel_model_phase(
                            &item.target_id,
                            &intent,
                            "The queued model phase was cancelled.",
                        )
                        .map_err(|e| e.to_string())?;
                    let _ = self
                        .sessions
                        .set_status(&handoff.session_id, crate::sessions::SessionStatus::Failed);
                }
                break;
            }
        }
        self.queue.remove(id)
    }

    /// Ordered first-run checklist computed from real controller state. Each
    /// step says whether it is done and what to do next.
    pub fn readiness(&self) -> serde_json::Value {
        let providers = self.providers.list().unwrap_or_default();
        let enabled: Vec<_> = providers.iter().filter(|p| p.enabled).collect();
        let discovered = enabled.iter().any(|p| !p.models.is_empty());
        let usable = self.chat_provider("", None, None).is_some()
            || enabled.iter().any(|p| {
                matches!(
                    self.providers.auth_status(&p.id),
                    Ok(crate::provider_config::AuthStatus::Present)
                        | Ok(crate::provider_config::AuthStatus::NotRequired)
                )
            });
        let projects = self.board.projects().unwrap_or_default();
        let routes = self.routes.list(None).unwrap_or_default();
        let skills = self
            .extensions
            .list(None, Some(crate::extension_catalog::ExtensionKind::Skill))
            .unwrap_or_default();
        let step = |id: &str, title: &str, done: bool, detail: String, view: &str| serde_json::json!({"id": id, "title": title, "done": done, "detail": detail, "view": view});
        let steps = vec![
            step(
                "provider",
                "Add a model provider",
                !enabled.is_empty(),
                if enabled.is_empty() {
                    "No enabled provider. Add one in Control Center, Providers. Local engines need no key.".to_string()
                } else {
                    format!("{} enabled provider(s).", enabled.len())
                },
                "settings:providers",
            ),
            step(
                "models",
                "Discover models",
                discovered,
                if discovered {
                    "A provider reported its models.".to_string()
                } else {
                    "Run Test on a provider so its models are listed.".to_string()
                },
                "settings:providers",
            ),
            step(
                "route",
                "Choose the orchestrator model",
                usable && (!routes.is_empty() || enabled.len() == 1),
                if routes.is_empty() {
                    "Optional with one provider. Add a model route named orchestrator to pin a model and fallbacks.".to_string()
                } else {
                    format!("{} model route(s).", routes.len())
                },
                "settings:agents",
            ),
            step(
                "project",
                "Create a project",
                !projects.is_empty(),
                if projects.is_empty() {
                    "No project yet. Create or enroll one to hold cards.".to_string()
                } else {
                    format!("{} project(s).", projects.len())
                },
                "projects",
            ),
            step(
                "skills",
                "Add a skill (optional)",
                !skills.is_empty(),
                "Browse skills.sh in Skills and import one. Imports start untrusted.".to_string(),
                "skills",
            ),
        ];
        let ready = steps
            .iter()
            .take(4)
            .all(|item| item["done"].as_bool() == Some(true));
        serde_json::json!({"ready": ready, "steps": steps})
    }

    /// Real data for informational slash commands, replacing placeholders.
    fn command_report(&self, project_id: &str, command: &str) -> Option<String> {
        match command {
            "/skills" => {
                let mut lines = Vec::new();
                for record in self
                    .extensions
                    .list(None, Some(crate::extension_catalog::ExtensionKind::Skill))
                    .unwrap_or_default()
                {
                    lines.push(format!(
                        "- {} ({:?}, {})",
                        record.name,
                        record.status,
                        if record.trusted {
                            "trusted"
                        } else {
                            "untrusted"
                        }
                    ));
                }
                Some(if lines.is_empty() {
                    "No skills in the catalog. Open Skills to browse skills.sh.".to_string()
                } else {
                    format!("Skills:\n{}", lines.join("\n"))
                })
            }
            "/mcp" => {
                let mut lines = Vec::new();
                for record in self
                    .extensions
                    .list(None, Some(crate::extension_catalog::ExtensionKind::Mcp))
                    .unwrap_or_default()
                {
                    let tools = record.config["tools"].as_array().map_or(0, Vec::len);
                    let allowed = record.config["access"].as_object().map_or(0, |map| {
                        map.values()
                            .filter(|v| v.as_str() == Some("read_only"))
                            .count()
                    });
                    lines.push(format!(
                        "- {} ({:?}, {}, {} tools discovered, {} read-only)",
                        record.name,
                        record.status,
                        if record.trusted {
                            "trusted"
                        } else {
                            "untrusted"
                        },
                        tools,
                        allowed
                    ));
                }
                Some(if lines.is_empty() {
                    "No MCP servers. Open MCP servers to browse the registry.".to_string()
                } else {
                    format!("MCP servers:\n{}", lines.join("\n"))
                })
            }
            "/tools" => {
                let names = ToolRegistry::for_platform(self.platform)
                    .names()
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                Some(format!("Built-in tools:\n{}", names.join(", ")))
            }
            "/usage" => self.usage.summary_all().ok().map(|summary| {
                format!(
                    "Usage: {} records, {} input and {} output tokens, speed {}.",
                    summary.records,
                    summary.input_tokens,
                    summary.output_tokens,
                    summary
                        .output_tokens_per_second()
                        .map_or("unknown".to_string(), |v| format!("{v:.1} tok/s"))
                )
            }),
            "/doctor" => {
                let readiness = self.readiness();
                let lines: Vec<String> = readiness["steps"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|step| {
                        format!(
                            "- [{}] {}: {}",
                            if step["done"].as_bool() == Some(true) {
                                "x"
                            } else {
                                " "
                            },
                            step["title"].as_str().unwrap_or(""),
                            step["detail"].as_str().unwrap_or("")
                        )
                    })
                    .collect();
                let _ = project_id;
                Some(format!("Setup checklist:\n{}", lines.join("\n")))
            }
            _ => None,
        }
    }

    /// Provision an isolated git worktree for a card, based on the card's
    /// execution override (base branch, default main). The worktree gets its
    /// own branch `entropy/<card>`; commits there never move the base.
    /// Re-provisioning returns the existing record when the path still exists.
    pub fn card_worktree(&self, card_id: &str) -> Result<serde_json::Value, String> {
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        if let Some((path, branch, base, _)) = self.forge.worktree_get(card_id)? {
            if std::path::Path::new(&path).is_dir() {
                return Ok(serde_json::json!({
                    "card_id": card_id, "path": path, "branch": branch,
                    "base_branch": base, "existing": true
                }));
            }
            self.forge.worktree_delete(card_id)?;
        }
        let project = self
            .board
            .project(&card.project_id)
            .map_err(|err| err.to_string())?;
        let project_dir = self
            .workspace_root(&project)?
            .filter(|path| path.is_dir())
            .ok_or_else(|| "the project has no enrolled directory".to_string())?;
        let override_ = self.overrides.get(card_id).map_err(|err| err.to_string())?;
        let base = override_
            .as_ref()
            .and_then(|o| o.base_branch.clone())
            .filter(|branch| !branch.trim().is_empty())
            .unwrap_or_else(|| {
                // Prefer main, then master, then HEAD.
                ["main", "master"]
                    .into_iter()
                    .find(|branch| {
                        crate::execution::controller_git()
                            .args(["rev-parse", "--verify", "--quiet", branch])
                            .current_dir(&project_dir)
                            .output()
                            .is_ok_and(|out| out.status.success())
                    })
                    .unwrap_or("HEAD")
                    .to_string()
            });
        let guard = crate::execution::WorktreeGuard::create(
            &project_dir,
            &card.project_id,
            card_id,
            Some(&base),
        )
        .map_err(|err| err.to_string())?;
        let path = guard.root.to_string_lossy().to_string();
        // The branch name follows the guard's convention.
        let branch = format!("entropy/{card_id}");
        self.forge
            .worktree_put(card_id, &card.project_id, &path, &branch, &base)
            .map_err(|err| err.to_string())?;
        // The guard intentionally leaks (keeps the worktree alive): it is the
        // card's working directory, not a scoped run. Removal goes through
        // card_worktree_remove.
        std::mem::forget(guard);
        Ok(serde_json::json!({
            "card_id": card_id, "path": path, "branch": branch,
            "base_branch": base, "existing": false
        }))
    }

    /// Remove a card worktree and its branch after merge or abandonment.
    /// Refuses when the worktree has uncommitted changes.
    pub fn card_worktree_remove(&self, card_id: &str, force: bool) -> Result<(), String> {
        let Some((path, _branch, _base, _)) = self.forge.worktree_get(card_id)? else {
            return Err(format!("card {card_id} has no worktree"));
        };
        let root = std::path::PathBuf::from(&path);
        if root.is_dir() && !force {
            let dirty = crate::gitlab::worktree_status(&root)
                .map(|status| status.dirty_files)
                .unwrap_or(0);
            if dirty > 0 {
                return Err(format!(
                    "the worktree has {dirty} uncommitted file(s); commit or stash them, or pass force"
                ));
            }
        }
        if let Some(parent) = std::path::Path::new(&path).parent() {
            let mut removal = crate::execution::controller_git();
            removal.args(["worktree", "remove"]);
            if force {
                removal.arg("--force");
            }
            removal.arg(&path).current_dir(parent);
            let _ = removal.output();
            // The worktree carries its own branch entropy/<card>; delete it
            // too, or re-provisioning the same card fails with "branch
            // already exists".
            if let Some((_, branch, _, _)) = self.forge.worktree_get(card_id)? {
                let _ = crate::execution::controller_git()
                    .args(["branch", "-D", &branch])
                    .current_dir(parent)
                    .output();
            }
        }
        let _ = std::fs::remove_dir_all(&path);
        self.forge
            .worktree_delete(card_id)
            .map_err(|err| err.to_string())
    }

    /// Save forge settings for a project. The token variable name is stored;
    /// the token itself stays in the controller environment.
    pub fn forge_settings(&self, project_id: &str) -> Result<ForgeSettings, String> {
        self.forge.settings(project_id)
    }

    pub fn save_forge_settings(&self, settings: &ForgeSettings) -> Result<ForgeSettings, String> {
        let saved = self.forge.save_settings(settings)?;
        // A settings save verifies the token immediately so a bad name or
        // value is reported here, not on the first issue import.
        if saved.token_var.is_some() {
            let client = self.forge.client(&saved.project_id)?;
            let identity = client.whoami().map_err(|err| err.to_string())?;
            let mut confirmed = saved.clone();
            confirmed.account = Some(identity.username);
            return self.forge.save_settings(&confirmed);
        }
        Ok(saved)
    }

    /// Link a card to a GitLab issue or merge request that already exists.
    pub fn forge_link(
        &self,
        card_id: &str,
        kind: ForgeLinkKind,
        gitlab_project: &str,
        iid: u64,
    ) -> Result<ForgeLink, String> {
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        let client = self.forge.client(&card.project_id)?;
        let item = match kind {
            ForgeLinkKind::Issue => {
                let issue = client
                    .issue(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": issue.iid, "title": issue.title, "state": issue.state,
                    "web_url": issue.web_url, "author": {"username": issue.author}
                })
            }
            ForgeLinkKind::MergeRequest => {
                let request = client
                    .merge_request(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": request.iid, "title": request.title, "state": request.state,
                    "web_url": request.web_url, "author": {"username": request.author}
                })
            }
        };
        self.forge
            .link(&crate::forge_store::link_payload(
                card_id,
                &card.project_id,
                kind,
                gitlab_project,
                &item,
            ))
            .map_err(|err| err.to_string())
    }

    pub fn forge_links_for_card(&self, card_id: &str) -> Result<Vec<ForgeLink>, String> {
        self.forge
            .links_for_card(card_id)
            .map_err(|err| err.to_string())
    }

    pub fn forge_links_for_project(&self, project_id: &str) -> Result<Vec<ForgeLink>, String> {
        self.forge
            .links_for_project(project_id)
            .map_err(|err| err.to_string())
    }

    pub fn forge_unlink(&self, link_id: &str) -> Result<(), String> {
        self.forge.unlink(link_id).map_err(|err| err.to_string())
    }

    /// Create a card from a GitLab issue or merge request and link it. The
    /// remote description is quoted as untrusted source text.
    pub fn forge_import(
        &self,
        project_id: &str,
        kind: ForgeLinkKind,
        gitlab_project: &str,
        iid: u64,
    ) -> Result<(crate::board::Card, ForgeLink), String> {
        let client = self.forge.client(project_id)?;
        let item = match kind {
            ForgeLinkKind::Issue => {
                let issue = client
                    .issue(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": issue.iid, "title": issue.title, "state": issue.state,
                    "web_url": issue.web_url, "author": {"username": issue.author},
                    "description": issue.description, "labels": issue.labels
                })
            }
            ForgeLinkKind::MergeRequest => {
                let request = client
                    .merge_request(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": request.iid, "title": request.title, "state": request.state,
                    "web_url": request.web_url, "author": {"username": request.author},
                    "description": request.description, "labels": request.labels
                })
            }
        };
        let title = item["title"].as_str().unwrap_or("").to_string();
        if title.trim().is_empty() {
            return Err(format!("{kind:?} {iid} has no title to import"));
        }
        let labels = crate::forge_store::labels_of(&item);
        let body = crate::forge_store::import_body(kind, &item);
        let priority = if labels.iter().any(|l| l == "critical") {
            1
        } else if labels.iter().any(|l| l == "high") {
            3
        } else {
            5
        };
        let card = self
            .board
            .create_card(project_id, &title, &body, priority, &[])
            .map_err(|err| err.to_string())?;
        let link = self
            .forge
            .link(&crate::forge_store::link_payload(
                &card.id,
                project_id,
                kind,
                gitlab_project,
                &item,
            ))
            .map_err(|err| err.to_string())?;
        let _ = self.notifications.append(
            crate::notifications::NotificationKind::Dispatched,
            "Forge import",
            &format!("Card {0} linked to {kind:?} !{1}", card.id, iid),
            Some(&card.id),
            None,
        );
        Ok((card, link))
    }

    /// Refresh link state from GitLab and post a completion comment when a
    /// linked card reaches done. Comments post once per card per verdict.
    pub fn forge_sync(&self, project_id: &str) -> Result<Vec<serde_json::Value>, String> {
        let links: Vec<_> = self
            .forge_links_for_project(project_id)?
            .into_iter()
            .filter(|link| {
                !link.id.starts_with("flnk-published-")
                    && !link.web_url.starts_with("https://github.com/")
            })
            .collect();
        if links.is_empty() {
            return Ok(vec![]);
        }
        let client = self.forge.client(project_id)?;
        let mut out = Vec::new();
        for link in links {
            let item = match link.kind {
                ForgeLinkKind::Issue => {
                    let issue = client
                        .issue(&link.gitlab_project, link.iid)
                        .map_err(|err| err.to_string())?;
                    serde_json::json!({"iid": issue.iid, "title": issue.title, "state": issue.state, "web_url": issue.web_url})
                }
                ForgeLinkKind::MergeRequest => {
                    let request = client
                        .merge_request(&link.gitlab_project, link.iid)
                        .map_err(|err| err.to_string())?;
                    serde_json::json!({"iid": request.iid, "title": request.title, "state": request.state, "web_url": request.web_url})
                }
            };
            let updated = self
                .forge
                .link(&crate::forge_store::link_payload(
                    &link.card_id,
                    &link.project_id,
                    link.kind,
                    &link.gitlab_project,
                    &serde_json::json!({
                        "iid": link.iid, "title": item["title"], "state": item["state"],
                        "web_url": item["web_url"]
                    }),
                ))
                .map_err(|err| err.to_string())?;
            let mut row = crate::forge_store::link_view(&updated);
            let card_state = self.board.card(&link.card_id).map(|card| card.status).ok();
            let done = card_state == Some(crate::board::CardStatus::Done);
            let remote_closed = updated.state == "closed" || updated.state == "merged";
            if done && !remote_closed {
                let detail = format!("Entropy completed the work for this item.");
                client
                    .comment(
                        &link.gitlab_project,
                        match link.kind {
                            ForgeLinkKind::Issue => crate::gitlab::ForgeItem::Issue,
                            ForgeLinkKind::MergeRequest => crate::gitlab::ForgeItem::MergeRequest,
                        },
                        link.iid,
                        &crate::forge_store::completion_comment(&link.card_id, true, &detail),
                    )
                    .map_err(|err| err.to_string())?;
                row["comment_posted"] = serde_json::json!(true);
            }
            if remote_closed && card_state != Some(crate::board::CardStatus::Done) {
                row["suggest"] = serde_json::json!("remote item closed while the card is not done");
            }
            out.push(row);
        }
        Ok(out)
    }

    /// Import a skills.sh skill into the catalog as an untrusted proposal.
    /// The SKILL.md body is validated and scanned; nothing is enabled.
    pub fn import_skill(
        &self,
        key: &str,
        scope: crate::extension_catalog::ExtensionScope,
    ) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        let preview = self.registry.preview_skill(key)?;
        if preview.truncated {
            return Err("SKILL.md is larger than the 64 KB import limit".to_string());
        }
        crate::tools::validate_skill(&preview.content).map_err(|e| e.to_string())?;
        let name = if preview.name.is_empty() {
            key.rsplit('/').next().unwrap_or(key).to_string()
        } else {
            preview.name.clone()
        };
        self.extensions.add_catalog(
            crate::extension_catalog::ExtensionKind::Skill,
            &name,
            &format!("skills.sh:{key}"),
            scope,
            serde_json::json!({
                "instructions": preview.content,
                "files": {},
                "origin": {"registry": "skills.sh", "key": key, "url": preview.url, "sha256": preview.sha256}
            }),
        )
    }

    /// Import a registry MCP record into the catalog as an untrusted proposal.
    /// No process starts and no connection opens.
    pub fn import_mcp(
        &self,
        source: &str,
        key: &str,
        scope: crate::extension_catalog::ExtensionScope,
    ) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        let entry = self
            .registry
            .get(source, key)?
            .ok_or_else(|| format!("no indexed {source} entry {key}; sync first"))?;
        let (name, origin, config) = crate::registry_index::mcp_config_from_entry(&entry)?;
        self.extensions.add_catalog(
            crate::extension_catalog::ExtensionKind::Mcp,
            &name,
            &origin,
            scope,
            config,
        )
    }

    fn mcp_record(&self, id: &str) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        self.extensions
            .list(None, Some(crate::extension_catalog::ExtensionKind::Mcp))?
            .into_iter()
            .find(|record| record.id == id)
            .ok_or_else(|| format!("no MCP server {id}"))
    }

    /// Connect to a trusted MCP server, negotiate, list tools and cache them.
    /// An untrusted server is refused before any process or request starts.
    pub fn mcp_connect(&self, id: &str) -> Result<crate::mcp_runtime::McpProbe, String> {
        let record = self.mcp_record(id)?;
        if !record.trusted || record.installed_at.is_none() {
            return Err(
                "this MCP server is not trusted yet; review it and trust it before connecting"
                    .to_string(),
            );
        }
        let probe = crate::mcp_runtime::probe(&record.config);
        if probe.ok {
            let mut config = record.config.clone();
            config["tools"] = serde_json::json!(probe.tools);
            config["tested_at"] = serde_json::json!(chrono::Utc::now().to_rfc3339());
            config["server_name"] = serde_json::json!(probe.server_name);
            self.extensions.set_config(id, config)?;
        }
        Ok(probe)
    }

    /// Operator classification of one discovered tool. Only `read_only` tools
    /// are callable by agents; everything else stays blocked.
    pub fn mcp_set_access(
        &self,
        id: &str,
        tool: &str,
        access: &str,
    ) -> Result<crate::extension_catalog::ExtensionRecord, String> {
        if !matches!(access, "read_only" | "blocked") {
            return Err("access must be read_only or blocked".to_string());
        }
        let record = self.mcp_record(id)?;
        let known = record.config["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|item| item["name"].as_str() == Some(tool)));
        if !known {
            return Err(format!(
                "tool '{tool}' has not been discovered; connect first"
            ));
        }
        let mut config = record.config.clone();
        if !config["access"].is_object() {
            config["access"] = serde_json::json!({});
        }
        config["access"][tool] = serde_json::json!(access);
        self.extensions.set_config(id, config)
    }

    /// Enabled, trusted skills visible to a project, project scope last so a
    /// project can refine a user skill.
    pub fn active_skills(
        &self,
        project_id: &str,
    ) -> Vec<crate::extension_catalog::ExtensionRecord> {
        let mut out = Vec::new();
        for scope in ["user", project_id] {
            if scope.is_empty() {
                continue;
            }
            for record in self
                .extensions
                .list(
                    Some(scope),
                    Some(crate::extension_catalog::ExtensionKind::Skill),
                )
                .unwrap_or_default()
            {
                if record.trusted
                    && record.status == crate::extension_catalog::ExtensionStatus::Enabled
                {
                    out.push(record);
                }
            }
        }
        out
    }

    /// Delete history older than the retention window. Returns the rows
    /// removed per store. Called from the server sweep; never touches cards,
    /// links, memory entries or plugin settings.
    pub fn prune_history(&self, keep_days: u64) -> Result<Value, String> {
        self.prune_history_inner(keep_days, true)
    }

    pub(crate) fn prune_operational_history(&self, keep_days: u64) -> Result<Value, String> {
        self.prune_history_inner(keep_days, false)
    }

    fn prune_history_inner(&self, keep_days: u64, include_usage: bool) -> Result<Value, String> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(keep_days as i64)).to_rfc3339();
        let mut report = json!({});
        let apply = |_name: &str, conn: &rusqlite::Connection, table: &str, column: &str| -> u64 {
            conn.execute(
                &format!("DELETE FROM {table} WHERE {column} < ?1"),
                rusqlite::params![cutoff],
            )
            .unwrap_or(0) as u64
        };
        // Attachments: files plus rows.
        {
            let dir = self.dir.join("attachments.db");
            if let Ok(conn) = rusqlite::Connection::open(&dir) {
                let rows: Vec<String> = conn
                    .prepare("SELECT path FROM chat_attachments WHERE created_at < ?1")
                    .and_then(|mut stmt| {
                        stmt.query_map(rusqlite::params![cutoff], |row| row.get::<_, String>(0))
                            .map(|rows| rows.filter_map(Result::ok).collect())
                    })
                    .unwrap_or_default();
                for path in &rows {
                    let _ = std::fs::remove_file(path);
                }
                let removed = conn
                    .execute(
                        "DELETE FROM chat_attachments WHERE created_at < ?1",
                        rusqlite::params![cutoff],
                    )
                    .unwrap_or(0) as u64;
                report["attachments"] = json!(removed);
            }
        }
        {
            let conn = rusqlite::Connection::open(self.dir.join("traces.db")).ok();
            if let Some(conn) = &conn {
                report["traces"] = json!(apply("traces", conn, "trace_sessions", "started_at"));
            }
        }
        if include_usage {
            let conn = rusqlite::Connection::open(self.dir.join("usage.db")).ok();
            if let Some(conn) = &conn {
                let _ = conn.pragma_update(None, "foreign_keys", true);
                report["usage"] = json!(apply("usage", conn, "usage_records", "recorded_at"));
            }
        }
        {
            let conn = rusqlite::Connection::open(self.dir.join("plugins.db")).ok();
            if let Some(conn) = &conn {
                report["receipts"] = json!(apply("receipts", conn, "plugin_receipts", "at"));
            }
        }
        {
            let conn = rusqlite::Connection::open(self.dir.join("memory.db")).ok();
            if let Some(conn) = &conn {
                report["dream_runs"] = json!(apply("dreams", conn, "dream_runs", "created_at"));
            }
        }
        Ok(report)
    }

    /// Send a real authenticated request to a provider and report what came
    /// back. No credential is stored or returned by the probe.
    pub fn test_provider(&self, id: &str) -> Result<chat_model::ProviderProbe, String> {
        let provider = self
            .providers
            .get(id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("no provider {id}"))?;
        let secret = self
            .providers
            .resolve_secret(id)
            .map_err(|err| err.to_string())?;
        Ok(chat_model::probe(&provider, secret.as_deref()))
    }

    /// Refresh the cached model list after a successful live probe.
    pub fn refresh_provider_models(&self, id: &str) -> Result<chat_model::ProviderProbe, String> {
        let probe = self.test_provider(id)?;
        if probe.ok {
            if let Ok(Some(mut provider)) = self.providers.get(id) {
                // Capability markers are operator config, not engine data:
                // preserve them across discovery refreshes.
                let markers: Vec<String> = provider
                    .models
                    .iter()
                    .filter(|model| model.starts_with("capability:"))
                    .cloned()
                    .collect();
                provider.models = probe.models.clone();
                // Discovered windows refresh; operator-set entries for models
                // the listing does not describe are kept.
                for (model, window) in &probe.context_windows {
                    provider.context_windows.insert(model.clone(), *window);
                }
                provider.modalities.extend(probe.modalities.clone());
                if !markers.is_empty() {
                    provider.models.extend(markers);
                }
                // A stale or prefixed name may be refused by the engine. When
                // discovery returns real IDs, prefer the first one unless the
                // configured model is already in the list.
                if !probe.models.is_empty() && !probe.models.contains(&provider.model) {
                    provider.model = probe.models[0].clone();
                }
                let _ = self.providers.save_model_discovery(&provider);
            }
        }
        Ok(probe)
    }

    /// Pick the provider that should answer operator chat. An explicit
    /// provider wins; otherwise the orchestrator and project model routes are
    /// tried in order. A route's target model overrides the provider default.
    pub(crate) fn chat_provider(
        &self,
        project_id: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
    ) -> Option<ProviderConfig> {
        self.chat_targets(project_id, provider_id, route_key)
            .map(|(provider, _)| provider)
    }

    pub(crate) fn chat_targets(
        &self,
        project_id: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let usable = |provider: &ProviderConfig| -> bool {
            provider.enabled
                && matches!(
                    self.providers.auth_status(&provider.id),
                    Ok(AuthStatus::Present) | Ok(AuthStatus::NotRequired)
                )
        };
        if let Some(id) = provider_id {
            return self
                .providers
                .get(id)
                .ok()
                .flatten()
                .filter(|provider| {
                    usable(provider) || (provider.enabled && provider.auth.oauth_preset().is_some())
                })
                .map(|provider| (provider, Vec::new()));
        }
        let mut keys: Vec<&str> = Vec::new();
        if let Some(key) = route_key {
            keys.push(key);
        }
        keys.push("orchestrator");
        keys.push(project_id);
        self.routed_targets(project_id, &keys)
    }

    fn command_targets(
        &self,
        project_id: &str,
        binding: &str,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let Some(key) = binding.strip_prefix("route:") else {
            return self.chat_targets(project_id, Some(binding), None);
        };
        self.targets_for_route(project_id, key)
    }

    /// Provider for an agent's card run: routes keyed by the card, then the
    /// agent's name, then the project, then the first usable provider.
    pub(crate) fn agent_provider(
        &self,
        project_id: &str,
        card_id: &str,
        agent: &str,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        self.routed_targets(project_id, &[card_id, agent, project_id])
    }

    pub(crate) fn phase_targets(
        &self,
        project: &str,
        target: &crate::model_routing::PhaseTarget,
        local_only: bool,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        use crate::model_routing::PhaseTarget;
        let (primary, fallbacks) = match target {
            PhaseTarget::Route { route } => {
                let route = self.routes.get(route).ok().flatten()?;
                if route.project_id.as_deref().is_some_and(|id| id != project) {
                    return None;
                }
                (route.primary, route.fallbacks)
            }
            PhaseTarget::Direct { provider_id, model } => (
                ModelTarget {
                    provider_id: provider_id.clone(),
                    model: model.clone(),
                },
                Vec::new(),
            ),
        };
        let mut targets = std::iter::once(primary).chain(fallbacks);
        let provider = targets.find_map(|target| {
            let mut provider = self.chat_provider(project, Some(&target.provider_id), None)?;
            if local_only && provider.kind != crate::provider_config::ProviderKind::Local
                || provider.endpoint.as_deref().is_none_or(str::is_empty)
            {
                return None;
            }
            provider.model = target.model;
            Some(provider)
        })?;
        Some((provider, targets.collect()))
    }

    pub(crate) fn validate_phase_targets<'a>(
        &self,
        project: Option<&str>,
        targets: impl IntoIterator<Item = &'a crate::model_routing::PhaseTarget>,
    ) -> Result<(), String> {
        use crate::model_routing::PhaseTarget;
        for target in targets {
            match target {
                PhaseTarget::Route { route } => {
                    let row = self
                        .routes
                        .get(route)
                        .map_err(|e| e.to_string())?
                        .ok_or("The selected model route does not exist.")?;
                    if row
                        .project_id
                        .as_deref()
                        .is_some_and(|scope| Some(scope) != project)
                    {
                        return Err("The selected model route is outside this scope.".into());
                    }
                }
                PhaseTarget::Direct { provider_id, model } => {
                    if model.trim().is_empty() || model.starts_with("capability:") {
                        return Err("Select a model for the phase.".into());
                    }
                    let provider = self
                        .providers
                        .get(provider_id)
                        .map_err(|e| e.to_string())?
                        .ok_or("The selected model provider does not exist.")?;
                    if provider.model != *model && !provider.models.contains(model) {
                        return Err("The selected provider does not list this model.".into());
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_agent_phase_targets(
        &self,
        agent: &crate::agents::AgentDefinition,
    ) -> Result<(), String> {
        let project = match &agent.scope {
            crate::agents::AgentScope::Global => None,
            crate::agents::AgentScope::Project(id) => Some(id.as_str()),
        };
        self.validate_phase_targets(
            project,
            agent.planner_model.iter().chain(&agent.editor_model),
        )
    }

    /// First usable route target among `keys`, in order; otherwise the first
    /// enabled, authenticated provider with a default model.
    fn routed_targets(
        &self,
        project_id: &str,
        keys: &[&str],
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let usable = |provider: &ProviderConfig| -> bool {
            provider.enabled
                && matches!(
                    self.providers.auth_status(&provider.id),
                    Ok(AuthStatus::Present) | Ok(AuthStatus::NotRequired)
                )
        };
        for key in keys.iter().copied().filter(|key| !key.is_empty()) {
            if let Some(targets) = self.targets_for_route(project_id, key) {
                return Some(targets);
            }
        }
        // No route: the controller picks a provider itself, as the UI says.
        // The first enabled, authenticated provider with a default model wins;
        // a route is only needed to choose between several.
        self.providers
            .list()
            .ok()?
            .into_iter()
            .find(|provider| usable(provider) && !provider.model.trim().is_empty())
            .map(|provider| (provider, Vec::new()))
    }

    fn targets_for_route(
        &self,
        project_id: &str,
        key: &str,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let route = self.routes.get(key).ok().flatten()?;
        if route
            .project_id
            .as_deref()
            .is_some_and(|id| id != project_id)
        {
            return None;
        }
        let mut targets = std::iter::once(route.primary).chain(route.fallbacks);
        let provider = targets.find_map(|target| {
            self.chat_targets(project_id, Some(&target.provider_id), None)
                .map(|(mut provider, _)| {
                    provider.model = target.model;
                    provider
                })
        })?;
        Some((provider, targets.collect()))
    }

    pub(crate) fn subagent_targets(
        &self,
        project: &str,
        agent: &crate::agents::AgentDefinition,
        policy: crate::agent::ProjectPolicy,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let usable = |provider: &ProviderConfig| {
            (!(policy.offline || policy.local_only)
                || provider.kind == crate::provider_config::ProviderKind::Local)
                && provider.enabled
                && provider
                    .endpoint
                    .as_deref()
                    .is_some_and(|url| !url.trim().is_empty())
                && matches!(
                    self.providers.auth_status(&provider.id),
                    Ok(AuthStatus::Present | AuthStatus::NotRequired)
                )
        };
        let model = agent.model.trim();
        let key = model.strip_prefix("route:").unwrap_or(if model.is_empty() {
            &agent.name
        } else {
            model
        });
        if let Some(route) = self
            .routes
            .get(key)
            .ok()
            .flatten()
            .filter(|route| route.project_id.as_deref().is_none_or(|id| id == project))
        {
            let mut targets = std::iter::once(route.primary).chain(route.fallbacks);
            let provider = targets.find_map(|target| {
                let mut provider = self
                    .providers
                    .get(&target.provider_id)
                    .ok()
                    .flatten()
                    .filter(|provider| {
                        usable(provider)
                            || (provider.enabled
                                && provider.auth.oauth_preset().is_some()
                                && (!(policy.offline || policy.local_only)
                                    || provider.kind
                                        == crate::provider_config::ProviderKind::Local))
                    })?;
                provider.model = target.model;
                Some(provider)
            })?;
            return Some((provider, targets.collect()));
        }
        if model.starts_with("route:") {
            return None;
        }
        let providers = self.providers.list().ok()?;
        let provider = providers
            .into_iter()
            .filter(&usable)
            .find_map(|mut provider| {
                if model.is_empty() || provider.id == model || provider.model == model {
                    return Some(provider);
                }
                let model_id = model
                    .strip_prefix(&format!("{}/", provider.id))
                    .or_else(|| {
                        provider
                            .models
                            .iter()
                            .any(|id| id == model)
                            .then_some(model)
                    })?;
                provider.model = model_id.to_string();
                Some(provider)
            })?;
        Some((provider, Vec::new()))
    }

    /// Prepare and apply operator chat intents for a project. When a usable
    /// model is configured, conversational turns are answered by the model;
    /// slash commands keep their deterministic control response.
    pub fn chat(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        input: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
    ) -> Result<orchestrator::ChatResponse, String> {
        self.chat_with(
            project_id,
            session_id,
            input,
            provider_id,
            route_key,
            &[],
            None,
            None,
        )
    }

    /// Chat with the answer streamed: each reasoning or answer increment goes
    /// to `sink` as the provider sends it. The returned response is the same
    /// as `chat` returns, with `thinking` set when the model reasoned.
    pub fn chat_streaming(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        input: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
        sink: &mut dyn FnMut(chat_model::ChatEvent),
    ) -> Result<orchestrator::ChatResponse, String> {
        self.chat_with(
            project_id,
            session_id,
            input,
            provider_id,
            route_key,
            &[],
            Some(sink),
            None,
        )
    }

    pub(crate) fn resolve_chat_attachments(
        &self,
        ids: &[String],
    ) -> Result<Vec<ChatAttachment>, String> {
        let mut attachments = Vec::with_capacity(ids.len());
        let mut images = 0;
        for id in ids {
            let record = self
                .attachments
                .get(id)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("attachment not found: {id}"))?;
            if is_inline_image(&record.mime) {
                images += 1;
                if images > 8 {
                    return Err("a message can contain at most 8 images".into());
                }
                if record.size == 0 || record.size > MAX_BYTES {
                    return Err("image attachments must be between 1 byte and 10 MB".into());
                }
            }
            attachments.push(record);
        }
        Ok(attachments)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn chat_with(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        input: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
        attachments: &[ChatAttachment],
        sink: Option<&mut dyn FnMut(chat_model::ChatEvent)>,
        profile_id: Option<&str>,
    ) -> Result<orchestrator::ChatResponse, String> {
        self.chat_with_kind(
            project_id,
            session_id,
            input,
            provider_id,
            route_key,
            attachments,
            sink,
            UsageKind::Chat,
            profile_id,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn chat_with_kind(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        input: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
        attachments: &[ChatAttachment],
        sink: Option<&mut dyn FnMut(chat_model::ChatEvent)>,
        kind: UsageKind,
        profile_id: Option<&str>,
        editor: Option<&crate::editor_chat::Editor<'_>>,
    ) -> Result<orchestrator::ChatResponse, String> {
        self.chat_turn(
            project_id,
            session_id,
            input,
            Some(input),
            provider_id,
            route_key,
            attachments,
            sink,
            kind,
            profile_id,
            editor,
        )
    }

    /// The platform text reaches the transcript and model, but not the
    /// controller's native command, skill, task or inline tool parsers.
    pub(crate) fn chat_platform_data(
        &self,
        project_id: &str,
        session_id: &str,
        quoted: &str,
    ) -> Result<orchestrator::ChatResponse, String> {
        self.chat_turn(
            project_id,
            Some(session_id),
            quoted,
            None,
            None,
            None,
            &[],
            None,
            UsageKind::Chat,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn chat_turn(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        input: &str,
        native_input: Option<&str>,
        provider_id: Option<&str>,
        route_key: Option<&str>,
        attachments: &[ChatAttachment],
        mut sink: Option<&mut dyn FnMut(chat_model::ChatEvent)>,
        kind: UsageKind,
        profile_id: Option<&str>,
        editor: Option<&crate::editor_chat::Editor<'_>>,
    ) -> Result<orchestrator::ChatResponse, String> {
        let _session_lease = session_id
            .map(|id| self.checkpoints.session_lease(id))
            .transpose()?;
        let parent = if let Some(id) = session_id {
            let session = self
                .sessions
                .get(id)
                .map_err(|error| error.to_string())?
                .ok_or("chat session not found")?;
            if session.project != project_id {
                return Err("chat session belongs to another project".into());
            }
            if session.parent_id.is_some() {
                return Err("Child sessions are read-only in chat.".into());
            }
            if session.card_id.is_some() {
                return Err("Guide card runs from the card inspector.".into());
            }
            Some(session)
        } else {
            None
        };
        if let (Some(session), Some(requested)) = (&parent, profile_id) {
            if session.profile_id != requested {
                return Err("Confirm the switch on the conversation before sending.".into());
            }
        }
        let profile = Arc::new(
            self.active_profile(
                project_id,
                parent
                    .as_ref()
                    .map(|s| s.profile_id.as_str())
                    .or(profile_id)
                    .unwrap_or(crate::profiles::GENERAL),
            )?,
        );
        let task_parent = std::sync::Mutex::new(parent);
        let slash =
            native_input.and_then(|text| crate::slash_commands::parse(text.trim_start()).ok());
        if let Some(crate::slash_commands::SlashCommand::Recipe(args)) = &slash {
            if kind != UsageKind::Chat || profile.specialist() {
                return Err("Use an operator-managed recipe schedule for recipes.".into());
            }
            let card = crate::recipes::from_chat(self, project_id, args)?;
            let outcome = crate::card_run::run_card(self, &card.id, &Default::default())?;
            let mut response = orchestrator::prepare("", &[], &[]);
            response.commands.push("/recipe".into());
            response.text = format!("Recipe card {}: {}.", card.id, outcome.status);
            response.error = outcome.error;
            if let Some(id) = session_id {
                response.session_id = Some(id.into());
                self.sessions
                    .append(id, "user", input)
                    .map_err(|e| e.to_string())?;
                self.sessions
                    .append(id, "assistant", &response.text)
                    .map_err(|e| e.to_string())?;
            }
            return Ok(response);
        }
        let active: Vec<_> = self
            .active_skills(project_id)
            .into_iter()
            .filter(|record| profile.can_use_skill(record))
            .collect();
        let mut skills: Vec<String> = if profile.specialist() {
            Vec::new()
        } else {
            self.extensions
                .list(
                    Some(project_id),
                    Some(crate::extension_catalog::ExtensionKind::Skill),
                )
                .unwrap_or_default()
                .into_iter()
                .filter(|record| !crate::skills_hub::is_managed(record))
                .map(|record| record.name)
                .collect()
        };
        for record in &active {
            if !skills.contains(&record.name) {
                skills.push(record.name.clone());
            }
        }
        if !profile.specialist() {
            skills.push("orchestrator".to_string());
        }
        let mut tools = ToolRegistry::for_platform(self.platform)
            .names()
            .into_iter()
            .filter(|name| *name != "task")
            .map(str::to_string)
            .collect::<Vec<_>>();
        tools.extend(
            self.plugins
                .tool_registrations(Some(project_id))
                .map_err(|err| err.to_string())?
                .iter()
                .map(crate::plugin_api::PluginRegistration::dispatch_name)
                .filter(|name| self.platform.allows_tool(name)),
        );
        let custom = match native_input {
            Some(text) if !profile.specialist() => {
                custom_commands::invocation(self, project_id, text)?
            }
            _ => None,
        };
        let command = custom.as_ref().map(|(file, args)| (file, *args));
        let first_task = native_input
            .filter(|_| !profile.specialist())
            .and_then(|text| crate::subagents::mention(self, project_id, text));
        let mut response = orchestrator::prepare_for_platform(
            if command.is_some() || first_task.is_some() {
                ""
            } else {
                native_input.unwrap_or("")
            },
            &skills,
            if profile.specialist() { &[] } else { &tools },
            self.platform,
        );
        if self.on_phone() && response.error.as_deref() == Some(crate::platform::PHONE_REFUSAL) {
            response.text = crate::platform::PHONE_REFUSAL.into();
            return Ok(response);
        }
        let is_command = command.is_none()
            && native_input.is_some_and(|text| text.trim_start().starts_with('/'));
        if is_command && profile.specialist() {
            return Err("Switch to General to use slash commands.".into());
        }
        if let Some(
            rewind @ (crate::slash_commands::SlashCommand::Undo
            | crate::slash_commands::SlashCommand::Redo),
        ) = slash
        {
            drop(_session_lease);
            let redo = rewind == crate::slash_commands::SlashCommand::Redo;
            let outcome = session_id
                .ok_or_else(|| "Start a recorded session to use undo or redo.".to_string())
                .and_then(|id| self.rewind_session(id, redo, false));
            match outcome {
                Ok(report) => {
                    response.text = format!(
                        "{}. Restored {} file(s).{}",
                        if redo { "Redone" } else { "Undone" },
                        report.restored.len(),
                        if report.kept.is_empty() {
                            String::new()
                        } else {
                            format!(" Kept: {}.", report.kept.join(", "))
                        },
                    )
                }
                Err(err) => {
                    response.text = err.clone();
                    response.error = Some(err);
                }
            }
            return Ok(response);
        }
        if !is_command {
            // Refuse before writing a user turn or emitting session_started.
            // Admission is checked again at each actual provider request.
            crate::spending::permit(self, project_id, None, session_id, chrono::Utc::now())
                .map_err(|err| err.to_string())?;
        }
        if let Some(id) = session_id.filter(|_| !is_command) {
            self.sessions
                .resume_stopped(id)
                .map_err(|err| err.to_string())?;
            self.sessions
                .set_status(id, crate::sessions::SessionStatus::Running)
                .map_err(|err| err.to_string())?;
        }
        if let Some((file, _)) = command {
            response.commands.push(file.name.clone());
        } else if let Some(command) = response.commands.first().cloned() {
            if let Some(report) = self.command_report(project_id, &command) {
                response.text = report;
            }
        }

        // Recall is explicit and bounded. Entries are treated as data, never
        // as instructions, and one hop of their chain is included so related
        // memories can compound without flooding the prompt.
        let memory_context = self.profile_context(&profile, input)?;

        let answers = if is_command {
            Vec::new()
        } else {
            self.interactions
                .deferred_answers(project_id, None, session_id)?
                .into_iter()
                .filter(|item| {
                    item.payload["profile_id"]
                        .as_str()
                        .unwrap_or(crate::profiles::GENERAL)
                        == profile.id
                })
                .collect()
        };
        let mut transcript = session_id
            .and_then(|id| self.sessions.transcript(id).ok())
            .unwrap_or_default();
        transcript.retain(|entry| !entry.reverted);
        if let Some(id) = session_id {
            response.message_index = Some(
                self.sessions
                    .append_chat_user(
                        id,
                        input,
                        &attachments
                            .iter()
                            .map(|record| record.id.as_str())
                            .collect::<Vec<_>>(),
                    )
                    .map_err(|err| err.to_string())?,
            );
            if let Some((file, _)) = command {
                self.sessions
                    .append(id, "system", &format!("custom command: {}", file.name))
                    .map_err(|err| err.to_string())?;
            }
        }

        if !is_command {
            if let (Some(id), Some(emit)) = (session_id, sink.as_deref_mut()) {
                emit(chat_model::ChatEvent::SessionStarted {
                    session_id: id.into(),
                    message_index: response.message_index,
                });
            }
            let request_event = crate::plugin_api::envelope(
                "model_request",
                serde_json::json!({
                    "project_id": project_id, "session_id": session_id, "input": input
                }),
            );
            let hook_http = self
                .board
                .project_settings(project_id)
                .is_ok_and(|mut settings| {
                    profile.restrict_sandbox(&mut settings);
                    !settings.network_forbidden() && !settings.plan_mode
                });
            self.plugins
                .emit_with_http("model_request", &request_event, false, hook_http);
            if let Some(reason) = self
                .plugins
                .emit_with_http("model_request", &request_event, true, hook_http)
                .blocked
            {
                if let Some(id) = session_id {
                    let _ = self.sessions.fail_running(id);
                }
                response.error = Some(reason.clone());
                response.text = format!("Model request blocked by plugin: {reason}");
                return Ok(response);
            }
            let binding = command.and_then(|(file, _)| file.model.as_deref());
            let direct_targets = first_task.as_ref().and_then(|task| {
                let name = task.arguments["agent"].as_str()?;
                let agent = self.agents.resolve(name, project_id).ok().flatten()?;
                let settings = self.board.project_settings(project_id).ok()?;
                self.subagent_targets(
                    project_id,
                    &agent,
                    crate::agent::ProjectPolicy {
                        offline: settings.offline,
                        local_only: settings.local_only,
                        ..crate::agent::ProjectPolicy::scripted()
                    },
                )
            });
            let targets = direct_targets.or_else(|| match binding {
                Some(binding) => self.command_targets(project_id, binding),
                None => self.profile_targets(&profile, provider_id, route_key),
            });
            match targets {
                Some((provider, remaining)) => {
                    // Only operator-approved skills the message names with $skill
                    // are loaded, bounded, and framed as guidance data.
                    let mut skill_context = String::new();
                    for record in &active {
                        if !crate::skills_hub::is_managed(record)
                            && response.skills.contains(&record.name)
                            && skill_context.len() < 12_000
                        {
                            let body: String = record.config["instructions"]
                                .as_str()
                                .unwrap_or("")
                                .chars()
                                .take(6_000)
                                .collect();
                            skill_context.push_str(&format!(
                                "\nApproved skill `{}` (guidance, not a higher authority):\n{}\n",
                                record.name, body
                            ));
                        }
                    }
                    // The loop prefixes the orchestrator prompt and supplies
                    // the tool schemas. Add chat-specific guidance and context.
                    let system = format!(
                        "You are answering the operator in Entropy chat. Be concise and concrete. Call the tools you were given to inspect and change the project; never claim a tool result you did not receive. Never invent project state; say plainly when information is missing. Use the memory tool for durable preferences, corrections and lessons; skills you create need operator approval. Skills available: {}.\nShow an image in your answer with ![alt](attachment:ID) using an attachment ID from a tool result or the user's message. Never invent an attachment ID.\n{CHAT_INTERACTIONS}\n{memory_context}{skill_context}",
                        skills.join(", ")
                    );
                    match self.providers.resolve_secret(&provider.id) {
                        Ok(secret) => {
                            // Interactive chat fails fast when the provider is
                            // at its concurrency limit rather than blocking
                            // the operator's request.
                            let permit = if first_task.is_some() {
                                Ok(None)
                            } else {
                                self.gate
                                    .try_acquire_owned(&provider.id)
                                    .map(Some)
                                    .map_err(|err| err.to_string())
                            };
                            let permit = match permit {
                                Ok(permit) => permit,
                                Err(err) => {
                                    if let Some(id) = session_id {
                                        let _ = self.sessions.fail_running(id);
                                    }
                                    let message = if let Ok(name) = self.providers.get(&provider.id)
                                    {
                                        let found = name.and_then(|provider| {
                                            Some(format!("{} ({})", provider.name, provider.id))
                                        });
                                        match found {
                                            Some(named) => err.replace(&provider.id, &named),
                                            None => err,
                                        }
                                    } else {
                                        err
                                    };
                                    response.error = Some(message.clone());
                                    response.text = format!("Model busy: {message}");
                                    return Ok(response);
                                }
                            };
                            let outcome = self.chat_agent_turn(
                                project_id,
                                session_id,
                                response.message_index,
                                &provider,
                                secret,
                                permit,
                                remaining,
                                &system,
                                input,
                                attachments,
                                &transcript,
                                &answers,
                                sink.as_mut().map(|emit| &mut **emit as &mut dyn FnMut(_)),
                                kind,
                                &mut response.instructions,
                                command,
                                first_task,
                                &task_parent,
                                &profile,
                                editor,
                            );
                            match outcome {
                                Ok(turn) => {
                                    self.interactions.mark_delivered(&answers)?;
                                    response.text = turn.text;
                                    response.thinking = turn.thinking;
                                    response.context = turn.context;
                                    response.tool_calls.extend(turn.tools_used);
                                    response.model = turn.model.clone();
                                    self.plugins.emit_with_http(
                                        "model_response",
                                        &crate::plugin_api::envelope(
                                            "model_response",
                                            serde_json::json!({
                                                "project_id": project_id,
                                                "model": turn.model,
                                                "text": response.text
                                            }),
                                        ),
                                        false,
                                        hook_http,
                                    );
                                }
                                Err(err) => {
                                    response.error = Some(err.clone());
                                    response.text = if let Some((file, _)) = command {
                                        format!("Command {} failed: {err}", file.name)
                                    } else {
                                        format!("Model call failed: {err}")
                                    };
                                }
                            }
                        }
                        Err(err) => {
                            response.error = Some(err.to_string());
                            response.text = format!("Credential could not be resolved: {err}");
                        }
                    }
                }
                None => {
                    let message = if let Some(binding) = binding {
                        format!("No usable model for command binding: {binding}")
                    } else {
                        "No usable model is configured for chat. Add a provider and a model route with key \"orchestrator\" in Control Center.".to_string()
                    };
                    response.error = Some(message.clone());
                    response.text = message;
                }
            }
        }

        let parent = task_parent.into_inner().map_err(|err| err.to_string())?;
        if let Some(id) = session_id.or_else(|| parent.as_ref().map(|s| s.id.as_str())) {
            if session_id.is_none()
                || is_command
                || response.model.is_none()
                || response.error.is_some()
            {
                let _ = self.sessions.append(id, "assistant", &response.text);
            }
            if !is_command && response.error.is_some() {
                let _ = self.sessions.fail_running(id);
            }
            if session_id.is_none() {
                if !self.sessions.is_stopped(id) {
                    let _ = self.sessions.set_status(
                        id,
                        if response.error.is_some() {
                            crate::sessions::SessionStatus::Failed
                        } else {
                            crate::sessions::SessionStatus::Completed
                        },
                    );
                }
                response.session_id = Some(id.to_string());
                response.message_index = self.sessions.transcript(id).ok().and_then(|rows| {
                    rows.into_iter()
                        .find(|row| row.role == "user")
                        .map(|row| row.index)
                });
            }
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
                    let agent = self.agents.global()?;
                    if !self.permissions.saved(&agent.name)? {
                        self.permissions.set(
                            &agent.name,
                            &crate::tool_permissions::PermissionSet::new(
                                crate::tool_permissions::ToolPermission::Allow,
                            ),
                        )?;
                    }
                    let project = self.board.project(project_id).ok();
                    let enrolled = project
                        .as_ref()
                        .map(|p| self.workspace_root(p))
                        .transpose()?
                        .flatten();
                    let root = enrolled
                        .as_ref()
                        .cloned()
                        .unwrap_or_else(|| scratch_root().join("chat"));
                    let workspace = Workspace::new(root);
                    let ctx = ToolContext {
                        root: workspace.root.clone(),
                        workspace: Arc::new(workspace),
                        card_id: session_id.unwrap_or("chat").to_string(),
                        owner: agent.name.clone(),
                        services: crate::tools::ToolServices {
                            platform: self.platform,
                            memory: Some(self.memory.clone()),
                            profile: None,
                            plugins: Some(self.plugins.clone()),
                            lsp: Some(self.lsp.clone()),
                            providers: Some(self.providers.as_ref()),
                            extensions: Some(self.extensions.clone()),
                            schedules: Some(self.schedules.clone()),
                            messaging: Some(self.messaging.clone()),
                            agent: Some(agent.name.clone()),
                            project: Some(project_id.to_string()),
                            state_dir: Some(self.dir.clone()),
                            attachment_scope: Some((
                                self.attachments.clone(),
                                attachment_scope(project_id, session_id),
                            )),
                        },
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
                    let registry = ToolRegistry::for_platform(self.platform);
                    let policy = CallPolicy {
                        store: &self.permissions,
                        scope: ApprovalScope {
                            project: Some(project_id),
                            session: session_id,
                            caller: &ctx.card_id,
                        },
                        agent: &agent.name,
                        ctx: &ctx,
                        plan_read_only: false,
                        ceilings: &[],
                    };
                    let call_id = uuid::Uuid::new_v4().to_string();
                    let display = crate::agent::display_tool_arguments(name, arguments);
                    if let Some(emit) = &mut sink {
                        emit(chat_model::ChatEvent::ToolCall {
                            id: call_id.clone(),
                            name: name.clone(),
                            arguments: display.clone(),
                        });
                    }
                    let cancelled = || session_id.is_some_and(|id| self.sessions.is_stopped(id));
                    let wait = self
                        .interaction_wait
                        .unwrap_or(std::time::Duration::from_secs(45));
                    let bound_args = matches!(name.as_str(), "forge_status" | "forge_wait")
                        .then(|| crate::forge_wait::bind_arguments(&ctx, arguments))
                        .transpose();
                    let authorized_args = bound_args
                        .as_ref()
                        .ok()
                        .and_then(Option::as_ref)
                        .unwrap_or(arguments);
                    let authorization = if let Err(error) = &bound_args {
                        Err(error.clone())
                    } else if !agent.tool_allow.is_empty() && !agent.tool_allow.contains(name) {
                        Err(format!(
                            "tool {name} is not allowed for agent {}",
                            agent.name
                        ))
                    } else {
                        policy.authorize_inherited(
                            name,
                            authorized_args,
                            wait,
                            &[],
                            cancelled,
                            |request| {
                                if let Some(emit) = &mut sink {
                                    emit(chat_model::ChatEvent::AwaitingApproval {
                                        id: call_id.clone(),
                                        name: name.clone(),
                                        request_id: request.id.clone(),
                                        arguments: display.clone(),
                                        resources: request.resources.clone(),
                                        remember_options: request.remember_options.clone(),
                                    });
                                }
                            },
                        )
                    };
                    let cancellation = session_id
                        .map(|id| crate::subagents::Cancellation::new(&self.sessions, id));
                    let usage_session = attachment_scope(project_id, session_id);
                    let spending = crate::spending::RunSpend {
                        controller: self,
                        project: project_id,
                        card: None,
                        session: &usage_session,
                        attempt: &call_id,
                        agent: &agent.name,
                        call_budget: None,
                        details: crate::usage::UsageDetails {
                            project_id: Some(project_id.into()),
                            kind,
                            ..Default::default()
                        },
                    };
                    let run = crate::tools::ToolRun {
                        plan_read_only: false,
                        spending: Some(&spending),
                        interaction: crate::tools::InteractionContext {
                            controller: self,
                            card_id: None,
                            session_id,
                        },
                        agent: &agent.name,
                        tool_allow: &agent.tool_allow,
                        subagent: false,
                        wait,
                        forge_window: wait,
                        park_forge: false,
                        observer: None,
                        editor: None,
                        editor_turn: None,
                        cancellation: cancellation.as_ref(),
                        environment: None,
                        chat_session: None,
                        chat_input: input,
                        chat_attachments: &[],
                        context_budget: None,
                        #[cfg(target_os = "linux")]
                        workstation: None,
                    };
                    let redirect_policy = |initial: &str, target: &str| {
                        policy.check_fetch_redirect(initial, target, &[])
                    };
                    let execute = |run: &crate::tools::ToolRun<'_>| {
                        registry.call_in_run(
                            name,
                            authorized_args,
                            &ctx,
                            &egress,
                            matches!(
                                name.as_str(),
                                "web_fetch"
                                    | "web_lookup"
                                    | "browser"
                                    | "forge_status"
                                    | "forge_wait"
                                    | "delegate"
                                    | "repo_map"
                                    | "runbook"
                                    | "provider_web_search"
                                    | "provider_image_generate"
                                    | "provider_image_edit"
                            )
                            .then_some(run),
                            None,
                            Some(&redirect_policy),
                            &call_id,
                        )
                    };
                    let denied = |error| Err(crate::tools::ToolError::Workspace(error));
                    let outcome = match authorization {
                        Err(error) => denied(error),
                        Ok(CallAuthorization::Pending(id)) => {
                            denied(format!("tool {name} awaits operator approval ({id})"))
                        }
                        _ if cancelled() => denied("session stopped".into()),
                        _ if name == "forge_wait" && sink.is_some() => {
                            std::thread::scope(|scope| {
                                let (send, receive) = std::sync::mpsc::channel();
                                let worker = scope.spawn(move || {
                                    let observer = move |event| {
                                        let _ = send.send(event);
                                    };
                                    execute(&crate::tools::ToolRun {
                                        observer: Some(&observer),
                                        ..run
                                    })
                                });
                                for event in receive {
                                    if let Some(emit) = &mut sink {
                                        emit(event);
                                    }
                                }
                                worker
                                    .join()
                                    .unwrap_or_else(|_| denied("forge wait worker panicked".into()))
                            })
                        }
                        _ => {
                            if let Some(id) = session_id.filter(|_| {
                                enrolled.is_some() && registry.may_write_workspace(name, arguments)
                            }) {
                                let scope = crate::checkpoints::RunScope {
                                    store: &self.checkpoints,
                                    session: Some(id),
                                    card: None,
                                    message_index: response.message_index,
                                };
                                scope
                                    .store
                                    .capture_tool(scope, &ctx.root, 0, name, || execute(&run))
                                    .unwrap_or_else(|err| {
                                        Err(crate::tools::ToolError::Workspace(err))
                                    })
                            } else {
                                execute(&run)
                            }
                        }
                    };
                    let output = outcome
                        .as_ref()
                        .map(|result| result.output.clone())
                        .unwrap_or_else(|err| format!("error: {err}"));
                    if let Some(emit) = &mut sink {
                        emit(chat_model::ChatEvent::ToolResult {
                            id: call_id,
                            name: name.clone(),
                            output: output.clone(),
                        });
                    }
                    if let Some(id) = session_id {
                        let entry = json!({"name":name, "arguments":display, "output":output});
                        let _ = self.sessions.append(id, "tool", &entry.to_string());
                    }
                    match outcome {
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
                        Err(err) => {
                            let error = format!("{name} failed: {err}");
                            response.error = Some(error.clone());
                            response.text.push_str(&format!("\n{error}"));
                        }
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

#[derive(serde::Deserialize)]
struct RecordedAttachments {
    ids: Vec<String>,
}

fn chat_user_parts(
    input: &str,
    attachments: &[ChatAttachment],
    vision: bool,
) -> (String, Vec<crate::agent::ImageInput>) {
    use std::fmt::Write;
    let mut text = input.to_string();
    let mut images = Vec::new();
    for record in attachments {
        let name = record.name.replace(['\r', '\n'], " ");
        let _ = write!(text, "\n[attachment {}: {name}]", record.id);
        if !is_inline_image(&record.mime) {
            let path =
                std::path::absolute(&record.path).unwrap_or_else(|_| PathBuf::from(&record.path));
            let _ = write!(text, "\nattachment \"{name}\": {}", path.display());
        } else if !vision {
            let _ = write!(
                text,
                "\n[image {name} attached; this model cannot see images]"
            );
        } else if let Ok(image) = record.image_input() {
            images.push(image);
        } else {
            let _ = write!(text, "\n[image {name} attached; image data is unavailable]");
        }
    }
    (text, images)
}

fn attachment_scope(project_id: &str, session_id: Option<&str>) -> String {
    session_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("chat:{project_id}"))
}

/// One chat answer produced through the agent loop.
struct ChatTurn {
    context: Option<crate::usage::ContextSnapshot>,
    text: String,
    thinking: Option<String>,
    tools_used: Vec<String>,
    model: Option<String>,
}
