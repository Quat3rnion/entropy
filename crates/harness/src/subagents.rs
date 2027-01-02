//! Child runs start with a new prompt, but keep the parent's project and policy.
use crate::agent::{AgentError, AgentLoop, InferenceRouter, ProjectPolicy, RunOptions, ToolCall};
use crate::agents::AgentDefinition;
use crate::chat_model::ChatEvent;
use crate::chat_tools::{ContextSink, Failover, ProviderAdapter};
use crate::controller::Controller;
use crate::lifecycle::Lifecycle;
use crate::run_context::{RunContext, RunKind};
use crate::sessions::{Session, SessionRegistry};
use crate::tools::{ToolContext, ToolError, ToolRegistry, ToolResult};
use crate::types::excerpt as bounded;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_DEPTH: usize = 3;
pub(crate) const MAX_RUNNING: i64 = 4;
const MAX_PROMPT_BYTES: usize = 16_000;
const MAX_DESCRIPTION_BYTES: usize = 120;
const MAX_RESULT_BYTES: usize = 8192;
type Observer<'a> = &'a (dyn Fn(ChatEvent) + Sync);

/// A wall-clock limit on one run and the reason shown when it passes.
#[derive(Clone, Copy, Debug)]
pub struct Deadline {
    pub(crate) at: Instant,
    pub(crate) reason: &'static str,
}

impl Deadline {
    const CARD_BUDGET: &'static str = "Card budget: duration limit reached";

    /// The limit of a delegated card's budget.
    pub(crate) fn card_budget(at: Instant) -> Self {
        Self {
            at,
            reason: Self::CARD_BUDGET,
        }
    }

    pub(crate) fn reached(&self) -> bool {
        Instant::now() >= self.at
    }

    /// The limit that passes first.
    pub(crate) fn earliest(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) => Some(if b.at < a.at { b } else { a }),
            (a, b) => a.or(b),
        }
    }
}

#[derive(Clone)]
pub struct Cancellation(
    Arc<crate::sessions::SessionSignals>,
    Option<u64>,
    Option<Deadline>,
);

impl Cancellation {
    pub(crate) fn new(registry: &SessionRegistry, id: &str) -> Self {
        Self(registry.cancellation(id), None, None)
    }

    /// A token that is not tied to a recorded session, for a run that has
    /// none (a scheduled prompt). It starts not stopped.
    pub(crate) fn detached() -> Self {
        Self(
            Arc::new(crate::sessions::SessionSignals {
                stopped: std::sync::atomic::AtomicBool::new(false),
                steering: std::sync::atomic::AtomicBool::new(false),
                generation: std::sync::atomic::AtomicU64::new(0),
            }),
            None,
            None,
        )
    }

    /// A detached token over caller-held signals, for a test that must flip
    /// the stop flag while a run is in flight.
    #[cfg(windows)]
    pub(crate) fn detached_with(signals: Arc<crate::sessions::SessionSignals>) -> Self {
        Self(signals, None, None)
    }

    /// A detached token plus the signals that stop it, for a caller that
    /// manages its own cancellation without a session registry (the remote
    /// helper's job runner).
    pub(crate) fn detached_controlled() -> (Self, Arc<crate::sessions::SessionSignals>) {
        let signals = Arc::new(crate::sessions::SessionSignals {
            stopped: std::sync::atomic::AtomicBool::new(false),
            steering: std::sync::atomic::AtomicBool::new(false),
            generation: std::sync::atomic::AtomicU64::new(0),
        });
        (Self(signals.clone(), None, None), signals)
    }

    pub(crate) fn with_deadline(mut self, deadline: Option<Deadline>) -> Self {
        self.2 = deadline;
        self
    }

    pub(crate) fn stopped(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
    }

    pub(crate) fn steering(&self) -> bool {
        self.0.steering.load(Ordering::Acquire)
            || self
                .1
                .is_some_and(|seen| self.0.generation.load(Ordering::Acquire) != seen)
    }

    pub(crate) fn for_operation(&self) -> Self {
        Self(
            self.0.clone(),
            Some(self.0.generation.load(Ordering::Acquire)),
            self.2,
        )
    }

    pub(crate) fn reason(&self) -> Option<&'static str> {
        if self.stopped() {
            Some("session stopped")
        } else if let Some(deadline) = self.2.filter(Deadline::reached) {
            Some(deadline.reason)
        } else if self.steering() {
            Some("interrupted by the operator")
        } else {
            None
        }
    }

    /// A detached token already stopped, for a worker test that must observe
    /// the cancel path without a session registry.
    #[cfg(windows)]
    pub(crate) fn stopped_for_test() -> Self {
        let token = Self::detached();
        token.0.stopped.store(true, Ordering::SeqCst);
        token
    }

    pub(crate) fn block_on<T>(
        token: Option<&Self>,
        future: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        use std::task::Poll;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| err.to_string())?;
        let result = rt.block_on(async {
            let Some(token) = token else {
                return future.await;
            };
            let mut future = std::pin::pin!(future);
            let mut wake = tokio::time::interval(Duration::from_millis(50));
            std::future::poll_fn(|cx| {
                if let Some(reason) = token.reason() {
                    return Poll::Ready(Err(reason.into()));
                }
                while wake.poll_tick(cx).is_ready() {}
                future.as_mut().poll(cx)
            })
            .await
        });
        // Blocking DNS may not be cancellable. The HTTP future has been
        // dropped; a DNS task must not keep the live turn waiting for it.
        rt.shutdown_background();
        result
    }
}

/// Restrictions carried forward at every delegation.
pub struct SubagentRun<'a> {
    pub(crate) parent_session_id: &'a str,
    pub(crate) maintain_guidance: bool,
    #[cfg(target_os = "linux")]
    pub(crate) workstation: Option<&'a crate::workstation::Run>,
}

pub(crate) fn schemas(
    controller: &Controller,
    run: &RunContext<'_>,
    editor: Option<&crate::editor_chat::Editor<'_>>,
    advertise_ceilings: bool,
    narrow_plan_schemas: bool,
) -> Result<Vec<Value>, String> {
    let project = run.project().unwrap_or_default();
    let ancestors = run.ancestors();
    let agents: Vec<_> = controller
        .agents
        .list_for_project(project)?
        .into_iter()
        .map(|a| a.name)
        .collect();
    let registry = ToolRegistry::for_platform(controller.platform);
    let mut schemas: Vec<_> = registry
        .names()
        .into_iter()
        .filter_map(|name| {
            let mut schema = crate::tools::schema(name)?;
            if name == "delegate" && !ancestors.is_empty() {
                return None;
            }
            if name == "task" {
                if agents.is_empty() || ancestors.len() >= MAX_DEPTH {
                    return None;
                }
                schema["description"] = json!(format!(
                    "{} Available agents: {}.",
                    schema["description"].as_str()?,
                    agents.join(", ")
                ));
                schema["input_schema"]["properties"]["agent"]["enum"] = json!(agents);
            }
            Some(schema)
        })
        .collect();
    // agent_create stays a native recorded-turn tool. agent_edit and
    // agent_delete are shown by default in chat under the policy the agent
    // runs with; card and child runs need an explicit Allow rule. The skill
    // proposal tools follow the same exposure rules.
    if crate::chat_agent_create::supports(run) {
        schemas.push(crate::chat_agent_create::schema());
    }
    if editor.is_none() && crate::sandbox_install::supports(run) {
        schemas.push(crate::sandbox_install::schema());
    }
    for name in crate::agent_change_tool::TOOLS {
        if crate::agent_change_tool::supports(run, name)? {
            schemas.push(crate::agent_change_tool::schema(name));
        }
    }
    for name in crate::extension_change_tool::TOOLS {
        if crate::agent_change_tool::supports(run, name)? {
            schemas.push(crate::extension_change_tool::schema(name));
        }
    }
    for reg in controller
        .plugins
        .tool_registrations(Some(project))
        .map_err(|err| err.to_string())?
    {
        schemas.push(reg.tool_schema());
    }
    if editor.is_some() {
        schemas.extend(
            crate::editor_chat::TOOLS
                .into_iter()
                .filter_map(crate::tools::schema),
        );
    }
    crate::tool_call_policy::visible_tools(
        run,
        schemas,
        editor,
        advertise_ceilings,
        narrow_plan_schemas,
    )
}

/// Leading mentions invoke `task` directly; a name in ordinary prose does not.
pub(crate) fn mention(controller: &Controller, project: &str, input: &str) -> Option<ToolCall> {
    let (agent, prompt) = mentioned_agent(controller, project, input).ok().flatten()?;
    Some(ToolCall {
        id: format!("task-{}", uuid::Uuid::new_v4()),
        name: "task".into(),
        arguments: json!({"agent":agent,"prompt":prompt,"description":"Operator request"}),
    })
}

pub(crate) fn mentioned_agent<'a>(
    controller: &Controller,
    project: &str,
    input: &'a str,
) -> Result<Option<(String, &'a str)>, String> {
    let Some(text) = input.trim_start().strip_prefix('@') else {
        return Ok(None);
    };
    let agent = controller
        .agents
        .list_for_project(project)?
        .into_iter()
        .filter(|agent| {
            text.strip_prefix(&agent.name)
                .is_some_and(|tail| tail.chars().next().is_none_or(char::is_whitespace))
        })
        .max_by_key(|agent| agent.name.len());
    Ok(agent.map(|agent| {
        let prompt = text[agent.name.len()..].trim();
        (agent.name, prompt)
    }))
}

pub(crate) struct Tasks<'a> {
    pub recorded_calls: &'a Mutex<std::collections::HashSet<String>>,
    pub controller: &'a Controller,
    pub ctx: &'a ToolContext<'a>,
    pub policy: ProjectPolicy,
    pub options: &'a RunOptions<'a>,
    pub context: &'a RunContext<'a>,
    pub parent_agent: &'a str,
    pub observer: Option<Observer<'a>>,
    pub parent: &'a Mutex<Option<Session>>,
    pub instruction_root: Option<&'a Path>,
    #[cfg(target_os = "linux")]
    pub workstation: Option<&'a crate::workstation::Run>,
}

fn emit(observer: Option<Observer<'_>>, event: ChatEvent) {
    if let Some(observer) = observer {
        observer(event);
    }
}

impl Tasks<'_> {
    pub(crate) fn call(
        &self,
        call: &ToolCall,
        goal: &str,
        inline_head: Option<&str>,
    ) -> Result<ToolResult, ToolError> {
        let err = ToolError::Workspace;
        let bad = ToolError::BadArguments;
        let depth = self.context.ancestors().len() + 1;
        if depth > MAX_DEPTH {
            return Err(err(format!("subagent depth limit is {MAX_DEPTH}")));
        }
        let arg = |key, max| {
            call.arguments[key]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= max)
                .ok_or_else(|| bad(format!("{key} must be non-empty and at most {max} bytes")))
        };
        let name = arg("agent", MAX_DESCRIPTION_BYTES)?;
        let prompt = arg("prompt", MAX_PROMPT_BYTES)?;
        let description = arg("description", MAX_DESCRIPTION_BYTES)?;
        let project = self
            .ctx
            .services
            .project
            .as_deref()
            .ok_or_else(|| err("task requires a project".into()))?;
        let (agent, _agent_use) = self
            .controller
            .agents
            .pin_agent_use(project, || {
                let agent = self
                    .controller
                    .agents
                    .resolve(name, project)?
                    .ok_or_else(|| format!("unknown subagent: {name}"))?;
                Ok((agent, name.into()))
            })
            .map_err(err)?;
        let parent = self
            .controller
            .sessions
            .ensure_chat(
                self.parent,
                self.parent_agent,
                project,
                goal,
                self.options.task_attachments,
                self.ctx
                    .services
                    .profile
                    .as_deref()
                    .map_or(crate::profiles::GENERAL, |p| &p.id),
            )
            .map_err(|e| err(e.to_string()))?;
        let card = self
            .context
            .wiring()
            .interactions
            .and_then(|scope| scope.card_id);
        let (child, transcript_index) = self
            .controller
            .sessions
            .create_child(name, &parent, prompt, card, &call.id, description)
            .map_err(|e| err(e.to_string()))?;
        emit(
            self.observer,
            ChatEvent::SubagentStarted(json!({
                "id":call.id, "parent_session":parent.id, "session_id":child.id,
                "agent":name, "description":description, "depth":depth,
            })),
        );
        let (result, thinking, instructions) =
            self.run_child(&agent, &parent, &child, card, &call.id, prompt, inline_head);
        let cancellation = Cancellation::new(&self.controller.sessions, &child.id);
        let pending = !cancellation.stopped()
            && matches!(
                result,
                Err(AgentError::InteractionPending(_) | AgentError::ForgePending(_))
            );
        let status = if cancellation.stopped() {
            "stopped"
        } else if pending {
            "waiting"
        } else if result.is_ok() {
            "done"
        } else {
            "error"
        };
        let error_message = result.as_ref().err().map(ToString::to_string);
        let message = match &result {
            Ok(text) if status == "done" => text,
            _ if status == "stopped" => "Subagent stopped.",
            Err(_) => error_message.as_deref().unwrap_or_default(),
            Ok(_) => unreachable!(),
        };
        let excerpt = bounded(message, 2048);
        let usage = self
            .controller
            .usage
            .summary_for_session(&child.id)
            .unwrap_or_default();
        let mut usage_json = json!({
            "tokens": usage.input_tokens + usage.output_tokens + usage.cache_read_tokens + usage.cache_write_tokens,
            "cost": usage.cost,
        });
        if usage.estimated {
            usage_json["estimated"] = json!(true);
        }
        let data =
            json!({"id":call.id,"status":status,"result_excerpt":excerpt,"usage":usage_json});
        let mut entry = data.clone();
        entry["session_id"] = json!(child.id);
        entry["agent"] = json!(name);
        entry["description"] = json!(description);
        let next_status = if status == "error" {
            Some(crate::sessions::SessionStatus::Failed)
        } else if pending {
            Some(crate::sessions::SessionStatus::Waiting)
        } else {
            None
        };
        self.controller
            .sessions
            .finish_subagent(
                &parent.id,
                transcript_index,
                &entry.to_string(),
                &child,
                &thinking,
                instructions.as_ref(),
                next_status,
            )
            .map_err(|e| err(e.to_string()))?;
        if let Ok(mut recorded) = self.recorded_calls.lock() {
            recorded.insert(call.id.clone());
        }
        emit(self.observer, ChatEvent::SubagentFinished(data));
        let link = format!("\n\nfull transcript: session {}", child.id);
        let prefix = if status == "done" { "" } else { "subagent: " };
        let output = format!(
            "{prefix}{}{link}",
            bounded(message, MAX_RESULT_BYTES - link.len() - prefix.len())
        );
        if status == "done" {
            Ok(ToolResult {
                output,
                log_handle: None,
                revision: None,
            })
        } else if pending {
            Err(map_pending_child_result(result).unwrap_err())
        } else if let Err(AgentError::SpendingPaused(reason)) = result {
            Err(ToolError::SpendingPaused(reason))
        } else {
            Err(err(output))
        }
    }

    fn run_child(
        &self,
        agent: &AgentDefinition,
        parent: &Session,
        child: &Session,
        card: Option<&str>,
        call_id: &str,
        prompt: &str,
        inline_head: Option<&str>,
    ) -> (
        Result<String, AgentError>,
        String,
        Option<crate::instructions::Instructions>,
    ) {
        let run = || -> Result<_, String> {
            let settings = self
                .controller
                .board
                .project_settings(&parent.project)
                .map_err(|e| e.to_string())?;
            let policy = ProjectPolicy {
                offline: self.policy.offline || settings.offline,
                local_only: self.policy.local_only || settings.local_only,
                ..self.policy
            };
            let (provider, remaining) = self
                .controller
                .subagent_targets(&parent.project, agent, policy)
                .ok_or_else(|| format!("No usable model for subagent {}.", agent.name))?;
            let board = self.controller.board.clone();
            let project = parent.project.clone();
            let credential = self
                .controller
                .providers
                .admit_model_credential(&provider, true)
                .map_err(|err| err.to_string())?;
            let run_context = self
                .context
                .child(
                    &agent.name,
                    &child.id,
                    &parent.id,
                    &agent.tool_allow,
                    &self.controller.permissions,
                )
                .with_inherited_services(&self.ctx.services)
                .with_wiring(
                    self.context
                        .wiring()
                        .child(self.controller, card, &child.id),
                );
            let schemas = schemas(self.controller, &run_context, None, false, false)?;
            // A subagent of a card run (or of a scheduled prompt) is part of
            // that run: it ends at the parent's deadline and shares its turn
            // count. A subagent started from chat has no limit, like chat.
            let meter = self.options.run_meter.clone();
            let deadline = self.options.deadline;
            let cancellation =
                Cancellation::new(&self.controller.sessions, &child.id).with_deadline(deadline);
            let (sender, receiver) = mpsc::channel();
            let policy = ProjectPolicy {
                inference: ProviderAdapter::route_for(&provider),
                ..policy
            };
            // This child is part of the running inline item, not another
            // drainable queue item. It may wait for capacity, not for that
            // queue to advance while the parent waits for its result.
            let inline_provider = inline_head.map(|_| provider.id.clone());
            let adapter =
                ProviderAdapter::new_admitted(provider, credential, schemas, Some(sender.clone()))
                    .with_failover(
                        None,
                        Failover {
                            providers: self.controller.providers.clone(),
                            gate: self.controller.gate.clone(),
                            queue: self.controller.queue.clone(),
                            local_only: policy.local_only || policy.offline,
                        },
                        remaining,
                    )
                    .with_inline_queue_provider(inline_provider.as_deref())
                    .with_send_validation(move || {
                        crate::chat_tools::live_project_inference(&board, &project, &settings)
                    })
                    .with_cancellation(cancellation.clone())
                    .with_context_sink(ContextSink {
                        ledger: self.controller.usage.clone(),
                        scope: "session".into(),
                        scope_id: child.id.clone(),
                    });
            let adapter = match meter.clone() {
                Some(meter) => adapter.with_run_meter(meter),
                None => adapter,
            };
            let record = adapter.record();
            let ctx = ToolContext {
                root: self.ctx.root.clone(),
                workspace: self.ctx.workspace.clone(),
                card_id: card.unwrap_or(&child.id).to_string(),
                owner: agent.name.clone(),
                services: self.controller.tool_services(&run_context)?,
                board: self.ctx.board.clone(),
                journal: self.ctx.journal.clone(),
            };
            // Recipe steps already require an enrolled checkout. Their
            // children can still read its guidance, but do not maintain it.
            // Do not use ctx.root as a fallback for chat's scratch workspace.
            let root = self.instruction_root.or_else(|| {
                (self.context.kind() == RunKind::RecipeStep).then_some(ctx.root.as_path())
            });
            let maintain_guidance = self.instruction_root.is_some()
                && self
                    .options
                    .subagent
                    .as_ref()
                    .is_none_or(|child| child.maintain_guidance);
            let mut instructions = crate::instructions::Instructions::new(root, None);
            let project = self
                .controller
                .board
                .project(&parent.project)
                .map_err(|e| e.to_string())?;
            let instruction_root = self.ctx.services.profile.as_deref().map_or_else(
                || self.controller.dir.clone(),
                |p| p.instruction_root(&self.controller.dir),
            );
            instructions.load_initial(&instruction_root, &project.instructions);
            let mut context_blocks = Vec::new();
            if let Some(profile) = ctx.services.profile.as_deref().filter(|p| p.specialist()) {
                let memory_context = self.controller.profile_context(profile, prompt)?;
                if !memory_context.is_empty() {
                    context_blocks.push(crate::agent::ContextBlock {
                        text: memory_context,
                        durable: false,
                    });
                }
                context_blocks.extend(self.controller.profile_skill_blocks(profile, prompt));
            }
            let observer = move |event| {
                let _ = sender.send(event);
            };
            let result = std::thread::scope(|scope| {
                let run = scope.spawn(|| {
                    let loop_ = AgentLoop::new(
                        InferenceRouter::new(vec![Box::new(adapter)]),
                        ToolRegistry::for_platform(self.controller.platform),
                    );
                    let options = RunOptions {
                        agent: Some(agent),
                        context_blocks: &context_blocks,
                        environment: self.options.environment,
                        observer: Some(&observer),
                        deadline,
                        run_meter: meter,
                        tool_errors_to_model: self.options.tool_errors_to_model,
                        checkpoint: project.directory.is_some().then_some(
                            crate::checkpoints::RunScope {
                                store: &self.controller.checkpoints,
                                session: Some(&child.id),
                                card: self.options.checkpoint.and_then(|cp| cp.card),
                                message_index: None,
                            },
                        ),
                        subagent: Some(SubagentRun {
                            parent_session_id: &parent.id,
                            maintain_guidance,
                            #[cfg(target_os = "linux")]
                            workstation: (agent.name == self.parent_agent)
                                .then_some(self.workstation)
                                .flatten(),
                        }),
                        ..RunOptions::default()
                    };
                    let result = loop_.run_with_instructions(
                        prompt,
                        policy,
                        &ctx,
                        &run_context,
                        options,
                        Some(&mut instructions),
                    );
                    drop(observer);
                    result
                });
                forward(
                    receiver,
                    self.observer,
                    call_id,
                    &cancellation,
                    self.context
                        .wiring()
                        .lifecycle
                        .zip(self.context.wiring().run_id),
                );
                run.join()
                    .map_err(|_| "subagent thread panicked".to_string())
            })?;
            #[cfg(target_os = "linux")]
            let _ = crate::terminal::end_run(&self.controller.dir, &child.id);
            let record = record.lock().map_err(|err| err.to_string())?;
            Ok((
                result.map(|_| record.last_text.clone()),
                record.thinking.clone(),
                Some(instructions),
            ))
        };
        run().unwrap_or_else(|err| (Err(AgentError::Tool(err)), String::new(), None))
    }
}

/// Coalesce consecutive text fragments at 100 ms intervals. Do not delay
/// approvals, tool boundaries or the final flush behind text throttling.
fn forward(
    receiver: mpsc::Receiver<ChatEvent>,
    observer: Option<Observer<'_>>,
    id: &str,
    cancellation: &Cancellation,
    heartbeat: Option<(&Lifecycle, &str)>,
) {
    fn terminal(event: &ChatEvent) -> bool {
        match event {
            ChatEvent::SubagentFinished(_) => true,
            ChatEvent::SubagentEvent { event, .. } => terminal(event),
            _ => false,
        }
    }
    let send = |event| {
        if !cancellation.stopped() || terminal(&event) {
            emit(
                observer,
                ChatEvent::SubagentEvent {
                    id: id.to_string(),
                    event: Box::new(event),
                },
            );
        }
    };
    let mut pending: Option<ChatEvent> = None;
    let interval = Duration::from_millis(100);
    let mut flush_at = Instant::now() + interval;
    let mut next_heartbeat = Instant::now();
    loop {
        match receiver.recv_timeout(flush_at.saturating_duration_since(Instant::now())) {
            Ok(next) => match (&mut pending, next) {
                (Some(ChatEvent::Thinking(text)), ChatEvent::Thinking(next))
                | (Some(ChatEvent::Delta(text)), ChatEvent::Delta(next)) => text.push_str(&next),
                (_, next) => {
                    if let Some(event) = pending.take() {
                        send(event);
                    }
                    if matches!(next, ChatEvent::Thinking(_) | ChatEvent::Delta(_)) {
                        pending = Some(next);
                    } else {
                        send(next);
                    }
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(event) = pending.take() {
                    send(event);
                }
                return;
            }
        }
        if Instant::now() >= flush_at {
            if let Some(event) = pending.take() {
                send(event);
            }
            flush_at = Instant::now() + interval;
        }
        if let Some((lifecycle, run_id)) = heartbeat.filter(|_| Instant::now() >= next_heartbeat) {
            let _ = lifecycle.heartbeat(run_id, "waiting for a subagent", None);
            next_heartbeat = Instant::now() + Duration::from_secs(15);
        }
    }
}

fn map_pending_child_result(
    result: Result<String, AgentError>,
) -> Result<Result<String, AgentError>, ToolError> {
    match result {
        Err(AgentError::InteractionPending(id)) => Err(ToolError::InteractionPending(id)),
        Err(AgentError::ForgePending(wait)) => Err(ToolError::ForgePending(wait)),
        other => Ok(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_interaction_pending_and_forge_pending_propagate_to_parent() {
        let mapped = map_pending_child_result(Err(AgentError::InteractionPending("int-1".into())));
        assert!(matches!(mapped, Err(ToolError::InteractionPending(id)) if id == "int-1"));

        let parked = crate::forge_wait::Parked::publication(
            crate::forge::Pull {
                pr: 7,
                url: "https://github.com/o/r/pull/7".into(),
                host: "github.com".into(),
                path: "o/r".into(),
                branch: "main".into(),
                kind: crate::forge::ForgeKind::GitHub,
            },
            chrono::Utc::now() + chrono::Duration::minutes(5),
            None,
        );
        let mapped = map_pending_child_result(Err(AgentError::ForgePending(Box::new(parked))));
        assert!(matches!(mapped, Err(ToolError::ForgePending(wait)) if wait.summary()["pr"] == 7));
    }
}
