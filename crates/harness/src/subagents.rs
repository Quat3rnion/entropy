//! Child runs start with a new prompt, but keep the parent's project and policy.
use crate::agent::{AgentError, AgentLoop, InferenceRouter, ProjectPolicy, RunOptions, ToolCall};
use crate::agents::AgentDefinition;
use crate::chat_model::ChatEvent;
use crate::chat_tools::{ContextSink, Failover, ProviderAdapter};
use crate::controller::Controller;
use crate::lifecycle::Lifecycle;
use crate::sessions::{Session, SessionRegistry};
use crate::tools::{InteractionContext, ToolContext, ToolError, ToolRegistry, ToolResult};
use crate::types::excerpt as bounded;
use crate::usage::UsageKind;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_DEPTH: usize = 3;
pub(crate) const MAX_RUNNING: i64 = 4;
const MAX_PROMPT_BYTES: usize = 16_000;
const MAX_DESCRIPTION_BYTES: usize = 120;
const MAX_RESULT_BYTES: usize = 8192;
type Observer<'a> = &'a (dyn Fn(ChatEvent) + Sync);

#[derive(Clone)]
pub struct Cancellation(
    Arc<crate::sessions::SessionSignals>,
    Option<u64>,
    Option<Instant>,
);

impl Cancellation {
    pub(crate) fn new(registry: &SessionRegistry, id: &str) -> Self {
        Self(registry.cancellation(id), None, None)
    }

    pub(crate) fn with_deadline(mut self, deadline: Option<Instant>) -> Self {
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
        } else if self.2.is_some_and(|deadline| Instant::now() >= deadline) {
            Some("Card budget: duration limit reached")
        } else if self.steering() {
            Some("interrupted by the operator")
        } else {
            None
        }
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
    pub(crate) ancestors: Vec<String>,
    pub(crate) allowlists: Vec<Vec<String>>,
    pub(crate) parent_session_id: &'a str,
    pub(crate) approval_session_id: &'a str,
    #[cfg(target_os = "linux")]
    pub(crate) workstation: Option<&'a crate::workstation::Run>,
}

pub(crate) fn schemas(
    controller: &Controller,
    project: &str,
    agent: &str,
    allowlists: &[Vec<String>],
    ancestors: &[String],
) -> Result<Vec<Value>, String> {
    let mut sets = vec![controller.permissions.get(agent)?];
    for ancestor in ancestors {
        sets.push(controller.permissions.get(ancestor)?);
    }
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
        .filter(|name| {
            allowlists
                .iter()
                .all(|allow| allow.is_empty() || allow.iter().any(|entry| entry == name))
                && sets.iter().all(|set| set.advertises(project, name))
        })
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
    for reg in controller
        .plugins
        .tool_registrations(Some(project))
        .map_err(|err| err.to_string())?
    {
        let name = reg.dispatch_name();
        if controller.platform.allows_tool(&name)
            && allowlists
                .iter()
                .all(|allow| allow.is_empty() || allow.contains(&name))
            && sets.iter().all(|set| set.advertises(project, &name))
        {
            schemas.push(reg.tool_schema());
        }
    }
    Ok(schemas)
}

/// Leading mentions invoke `task` directly; a name in ordinary prose does not.
pub(crate) fn mention(controller: &Controller, project: &str, input: &str) -> Option<ToolCall> {
    let text = input.trim_start().strip_prefix('@')?;
    let agent = controller
        .agents
        .list_for_project(project)
        .ok()?
        .into_iter()
        .filter(|agent| {
            text.strip_prefix(&agent.name)
                .is_some_and(|tail| tail.chars().next().is_none_or(char::is_whitespace))
        })
        .max_by_key(|agent| agent.name.len())?;
    let prompt = text[agent.name.len()..].trim();
    Some(ToolCall {
        id: format!("task-{}", uuid::Uuid::new_v4()),
        name: "task".into(),
        arguments: json!({"agent":agent.name,"prompt":prompt,"description":"Operator request"}),
    })
}

pub(crate) struct Tasks<'a> {
    pub controller: &'a Controller,
    pub ctx: &'a ToolContext<'a>,
    pub policy: ProjectPolicy,
    pub options: &'a RunOptions<'a>,
    pub parent_agent: &'a str,
    pub observer: Option<Observer<'a>>,
    pub parent: &'a Mutex<Option<Session>>,
    #[cfg(target_os = "linux")]
    pub workstation: Option<&'a crate::workstation::Run>,
}

fn emit(observer: Option<Observer<'_>>, event: ChatEvent) {
    if let Some(observer) = observer {
        observer(event);
    }
}

impl Tasks<'_> {
    pub(crate) fn call(&self, call: &ToolCall, goal: &str) -> Result<ToolResult, ToolError> {
        let err = ToolError::Workspace;
        let bad = ToolError::BadArguments;
        let inherited = self.options.subagent.as_ref();
        let depth = inherited.map_or(1, |run| run.ancestors.len() + 1);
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
        let agent = self
            .controller
            .agents
            .resolve(name, project)
            .map_err(err)?
            .ok_or_else(|| err(format!("unknown subagent: {name}")))?;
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
        let card = self.options.interactions.and_then(|scope| scope.card_id);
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
            self.run_child(&agent, &parent, &child, card, &call.id, prompt);
        let cancellation = Cancellation::new(&self.controller.sessions, &child.id);
        let status = if cancellation.stopped() {
            "stopped"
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
        self.controller
            .sessions
            .finish_subagent(
                &parent.id,
                transcript_index,
                &entry.to_string(),
                &child,
                &thinking,
                instructions.as_ref(),
                status == "error",
            )
            .map_err(|e| err(e.to_string()))?;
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
    ) -> (
        Result<String, AgentError>,
        String,
        Option<crate::instructions::Instructions>,
    ) {
        let run = || -> Result<_, String> {
            let (provider, remaining) = self
                .controller
                .subagent_targets(&parent.project, agent, self.policy)
                .ok_or_else(|| format!("No usable model for subagent {}.", agent.name))?;
            let secret = self
                .controller
                .providers
                .resolve_secret(&provider.id)
                .map_err(|err| err.to_string())?;
            let inherited = self.options.subagent.as_ref();
            let mut ancestors = inherited.map_or_else(Vec::new, |run| run.ancestors.clone());
            let mut allowlists = inherited.map_or_else(Vec::new, |run| run.allowlists.clone());
            ancestors.push(self.parent_agent.to_string());
            if let Some(parent) = self.options.agent {
                allowlists.push(parent.tool_allow.clone());
            }
            let mut advertised = allowlists.clone();
            advertised.push(agent.tool_allow.clone());
            let mut schemas = schemas(
                self.controller,
                &parent.project,
                &agent.name,
                &advertised,
                &ancestors,
            )?;
            if let Some(profile) = &self.ctx.services.profile {
                schemas.retain(|schema| {
                    schema["name"]
                        .as_str()
                        .is_some_and(|name| profile.tool_available(name))
                });
            }
            let cancellation = Cancellation::new(&self.controller.sessions, &child.id);
            let (sender, receiver) = mpsc::channel();
            let policy = ProjectPolicy {
                inference: ProviderAdapter::route_for(&provider),
                ..self.policy
            };
            let adapter = ProviderAdapter::new(provider, secret, schemas, Some(sender.clone()))
                .with_failover(
                    None,
                    Failover {
                        providers: self.controller.providers.clone(),
                        gate: self.controller.gate.clone(),
                        local_only: policy.local_only || policy.offline,
                    },
                    remaining,
                )
                .with_cancellation(cancellation.clone())
                .with_context_sink(ContextSink {
                    ledger: self.controller.usage.clone(),
                    scope: "session".into(),
                    scope_id: child.id.clone(),
                });
            let record = adapter.record();
            let ctx = ToolContext {
                root: self.ctx.root.clone(),
                workspace: self.ctx.workspace.clone(),
                card_id: card.unwrap_or(&child.id).to_string(),
                owner: agent.name.clone(),
                services: crate::tools::ToolServices {
                    platform: self.controller.platform,
                    agent: Some(agent.name.clone()),
                    attachment_scope: Some((self.controller.attachments.clone(), child.id.clone())),
                    ..self.ctx.services.clone()
                },
                board: self.ctx.board.clone(),
                journal: self.ctx.journal.clone(),
            };
            let mut instructions = crate::instructions::Instructions::new(Some(&ctx.root), None);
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
            let context =
                if let Some(profile) = ctx.services.profile.as_deref().filter(|p| p.specialist()) {
                    let mut context = self.controller.profile_context(profile, prompt)?;
                    self.controller
                        .append_profile_skills(profile, prompt, &mut context);
                    context
                } else {
                    String::new()
                };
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
                        sessions: Some(&self.controller.sessions),
                        session_id: Some(&child.id),
                        traces: Some(&self.controller.traces),
                        usage: Some(&self.controller.usage),
                        usage_kind: UsageKind::Subagent,
                        permissions: Some(&self.controller.permissions),
                        permission_ceilings: self.options.permission_ceilings,
                        system_extra: (!context.is_empty()).then_some(context.as_str()),
                        plugins: Some(&self.controller.plugins),
                        approval_wait: self.options.approval_wait,
                        interaction_wait: self.options.interaction_wait,
                        environment: self.options.environment,
                        interactions: Some(InteractionContext {
                            controller: self.controller,
                            card_id: card,
                            session_id: Some(&child.id),
                        }),
                        observer: Some(&observer),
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
                            ancestors,
                            allowlists,
                            parent_session_id: &parent.id,
                            approval_session_id: inherited
                                .map_or(&parent.id, |run| run.approval_session_id),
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
                    self.options.lifecycle.zip(self.options.run_id),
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
