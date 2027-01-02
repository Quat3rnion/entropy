use super::*;

impl Controller {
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
        credential: crate::provider_config::AdmittedCredential,
        permit: Option<crate::concurrency::OwnedPermit>,
        remaining: Vec<ModelTarget>,
        skills: &[String],
        include_interactions: bool,
        context_blocks: &[crate::agent::ContextBlock],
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
        agent: &crate::agents::AgentDefinition,
        editor: Option<&crate::editor_chat::Editor<'_>>,
        native_operator_turn: bool,
        inline_queue_provider: Option<&str>,
        drawn: bool,
    ) -> Result<ChatTurn, String> {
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
        let project_settings = self
            .board
            .project_settings(project_id)
            .map_err(|err| err.to_string())?;
        let run_context = RunContext::chat(
            RunIdentity {
                project: Some(project_id.into()),
                session: session_id.map(str::to_owned),
                profile: Some(profile.clone()),
                platform: self.platform,
                agent: agent.name.clone(),
                caller: session_id.unwrap_or("chat").into(),
            },
            Some(&self.permissions),
            project_settings.plan_mode,
            &ceilings,
            &agent.tool_allow,
        )
        .with_agent_creation_message(message_index.filter(|_| {
            native_operator_turn
                && kind == UsageKind::Chat
                && sink.is_some()
                && !profile.specialist()
                && command.is_none()
                && first_task.is_none()
                && editor.is_none()
        }));
        let usage_session = attachment_scope(project_id, session_id);
        let run_context =
            run_context.with_wiring(RunWiring::chat(self, session_id, kind, &usage_session));
        let schemas = crate::subagents::schemas(self, &run_context, editor, true, true)?;
        let visible_tools: BTreeSet<String> = schemas
            .iter()
            .filter_map(|schema| schema["name"].as_str().map(str::to_owned))
            .collect();
        let has_guide = !agent.system_prompt.contains(ENTROPY_GUIDE_MARK);
        let guide = if has_guide {
            entropy_guide(&visible_tools, project_settings.offline)
        } else {
            String::new()
        };
        let memory_tip = if has_guide {
            ""
        } else if profile.event_memory()
            && visible_tools
                .iter()
                .any(|name| name.starts_with("event_memory_"))
        {
            "Use the event-log memory tools to retrieve earlier work."
        } else if !profile.event_memory() && visible_tools.contains("memory") {
            "Use the memory tool for durable preferences, corrections, and lessons."
        } else {
            ""
        };
        let skills_approval = if !has_guide
            && (visible_tools.contains("skill_manage") || visible_tools.contains("skill_create"))
        {
            " Skills you create need operator approval."
        } else {
            ""
        };
        let skills_line = if skills.is_empty() {
            String::new()
        } else {
            format!(" Skills available: {}.", skills.join(", "))
        };
        let interactions = if include_interactions {
            format!("\n{}", chat_interactions(&visible_tools))
        } else {
            String::new()
        };
        let mut intro = String::from(
            "You are answering the operator in Entropy chat. Be concise and concrete. Call the tools you were given to inspect and change the project; never claim a tool result you did not receive. Never invent project state; say plainly when information is missing.",
        );
        if !memory_tip.is_empty() {
            intro.push(' ');
            intro.push_str(memory_tip);
        }
        intro.push_str(skills_approval);
        intro.push_str(&skills_line);
        let system = format!(
            "{intro}\n{guide}\nShow an image in your answer with ![alt](attachment:ID) using an attachment ID from a tool result or the user's message. Never invent an attachment ID.{interactions}"
        );

        let (sender, receiver) = std::sync::mpsc::channel::<chat_model::ChatEvent>();
        let adapter = crate::chat_tools::ProviderAdapter::new_admitted(
            provider.clone(),
            credential,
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
        let policy = crate::agent::ProjectPolicy {
            inference: crate::chat_tools::ProviderAdapter::route_for(provider),
            local_only: project_settings.local_only,
            offline: project_settings.offline,
        };
        // A scheduled prompt is an unattended run: it uses the project's run
        // budget (turns, minutes, cost). Interactive chat has no limit.
        let scheduled_budget = (kind == UsageKind::Schedule)
            .then(|| crate::run_budget::RunBudget::from_settings(&project_settings));
        let run_meter = scheduled_budget.map(crate::run_budget::RunMeter::new);
        let run_deadline =
            scheduled_budget.and_then(|budget| budget.deadline(std::time::Instant::now()));
        let mut adapter = adapter
            .with_failover(
                permit,
                crate::chat_tools::Failover {
                    providers: self.providers.clone(),
                    gate: self.gate.clone(),
                    queue: self.queue.clone(),
                    local_only: policy.local_only || policy.offline,
                },
                remaining,
            )
            .with_inline_queue_provider(inline_queue_provider);
        if let Some(meter) = run_meter.clone() {
            adapter = adapter.with_run_meter(meter);
        }
        let board = self.board.clone();
        let project = project_id.to_owned();
        adapter = adapter.with_send_validation(move || {
            crate::chat_tools::live_project_inference(&board, &project, &project_settings)
        });
        if let Some(cancel) =
            self.chat_cancellation(session_id, scheduled_budget.is_some(), run_deadline)
        {
            adapter = adapter.with_cancellation(cancel);
        }
        let vision = provider.accepts_images(&provider.model);
        let mut earlier = Vec::new();
        if !answers.is_empty() {
            earlier.push(ModelMessage::User(crate::interactions::operator_answers(
                answers,
            )));
        }
        // Where the profile of this session last changed. When that is not
        // known, no earlier tool row goes to the model.
        let boundary = session_id.map_or(0, |id| {
            self.sessions.profile_boundary(id).unwrap_or(i64::MAX)
        });
        earlier.extend(crate::history::rebuild(
            transcript,
            crate::history::limit(
                provider.context_window(&provider.model),
                run_context.self_managed_context(),
            ),
            provider.plain_call_history(),
            boundary,
            |index, entry| {
                let records = transcript
                    .get(index + 1)
                    .filter(|next| next.role == "attachments")
                    .and_then(|next| serde_json::from_str::<RecordedAttachments>(&next.text).ok())
                    .map(|row| {
                        row.ids
                            .iter()
                            .filter_map(|id| self.attachments.get(id).ok().flatten())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let (text, images) = chat_user_parts(&entry.text, &records, vision);
                if images.is_empty() {
                    ModelMessage::User(text)
                } else {
                    ModelMessage::UserImages { text, images }
                }
            },
        ));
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
            services: ToolServices {
                resource_owner: sessionless_resource_owner(session_id),
                ..self.tool_services(&run_context)?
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
                        &run_context,
                        &registry,
                        &ctx,
                        shell,
                        &mut sink,
                        checkpoint,
                        &self.sessions,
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
        let task_attachments: Vec<_> = attachments
            .iter()
            .map(|record| record.id.as_str())
            .collect();
        let direct = first_task.is_some();
        // The reply to end the turn with when a correction request failed.
        let uncorrected = std::sync::Mutex::new(None);
        let (result, steps) = std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                let loop_ = crate::agent::AgentLoop::new(
                    crate::agent::InferenceRouter::new(vec![Box::new(adapter)]),
                    registry,
                );
                let options = crate::agent::RunOptions {
                    agent: Some(agent),
                    history: Some(&earlier),
                    user_images: &images,
                    audit_goal: Some(input),
                    system_extra: Some(&system),
                    context_blocks,
                    observer: Some(&observer),
                    editor,
                    editor_turn: message_index,
                    initial_user_recorded: true,
                    tool_errors_to_model: true,
                    checkpoint,
                    task_parent: Some(task_parent),
                    task_attachments: &task_attachments,
                    first_task,
                    deadline: run_deadline,
                    run_meter: run_meter.clone(),
                    correct_blocks: (drawn && session_id.is_some() && editor.is_none())
                        .then_some(&uncorrected),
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
            uncorrected
                .lock()
                .map_err(|e| e.to_string())?
                .take()
                .unwrap_or(record.last_text)
        };
        Ok(ChatTurn {
            context,
            text,
            thinking: Some(record.thinking).filter(|text| !text.is_empty()),
            tools_used: steps.into_iter().filter_map(|step| step.tool).collect(),
            model: (!direct_only).then_some(record.model),
        })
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
            ChatSelection {
                provider_id,
                route_key,
                ..Default::default()
            },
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
            ChatSelection {
                provider_id,
                route_key,
                ..Default::default()
            },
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
        selection: ChatSelection<'_>,
        attachments: &[ChatAttachment],
        sink: Option<&mut dyn FnMut(chat_model::ChatEvent)>,
        profile_id: Option<&str>,
    ) -> Result<orchestrator::ChatResponse, String> {
        self.chat_with_kind(
            project_id,
            session_id,
            input,
            selection,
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
        selection: ChatSelection<'_>,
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
            selection,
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
            ChatSelection::default(),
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
        selection: ChatSelection<'_>,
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
            if session.is_auto_review() {
                return Err(crate::sessions::AUTO_REVIEW_READ_ONLY.into());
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
        if matches!(slash, Some(crate::slash_commands::SlashCommand::Dispatch))
            && (kind != UsageKind::Chat || profile.specialist())
        {
            return Err("Only an operator in General chat can use /dispatch.".into());
        }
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
                    .set_chat_draft(id, project_id, None, Some(Some(input)))
                    .map_err(|_| "could not consume chat draft")?;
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
        // Only names skill_view can open are advertised. The orchestrator
        // guidance is the agent's own prompt, not a skill record.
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
                    if let Some(id) = session_id {
                        self.sessions
                            .set_chat_draft(id, project_id, None, Some(Some(input)))
                            .map_err(|_| "could not consume chat draft")?;
                    }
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
        let mut running_guard = RunningSessionGuard {
            sessions: self.sessions.as_ref(),
            id: None,
            status: crate::sessions::SessionStatus::Failed,
        };
        if let Some(id) = session_id.filter(|_| !is_command) {
            self.sessions
                .resume_stopped(id)
                .map_err(|err| err.to_string())?;
            self.sessions
                .set_status(id, crate::sessions::SessionStatus::Running)
                .map_err(|err| err.to_string())?;
            running_guard.id = Some(id);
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
        let first_user_turn = !transcript.iter().any(|entry| entry.role == "user");
        transcript.retain(|entry| !entry.reverted && entry.role != crate::harness_notice::ROLE);
        if let Some(id) = session_id {
            response.message_index = Some(
                self.sessions
                    .append_chat_turn(
                        id,
                        input,
                        &attachments
                            .iter()
                            .map(|record| record.id.as_str())
                            .collect::<Vec<_>>(),
                        native_input.is_some(),
                    )
                    .map_err(|err| err.to_string())?,
            );
            if let Some((file, _)) = command {
                self.sessions
                    .append(id, "system", &format!("custom command: {}", file.name))
                    .map_err(|err| err.to_string())?;
            }
            if first_user_turn && kind == UsageKind::Chat && editor.is_none() && !is_command {
                if let Some(text) = native_input {
                    self.maybe_spawn_session_naming(id, text);
                }
            }
        }

        if !is_command {
            if let (Some(id), Some(emit)) = (session_id, sink.as_deref_mut()) {
                emit(chat_model::ChatEvent::SessionStarted {
                    session_id: id.into(),
                    message_index: response.message_index,
                });
            }
            use crate::harness_notice::{record, PluginHook};
            let notice_scope = session_id.map(|id| (self.sessions.as_ref(), id));
            let request_hook = PluginHook::ModelRequest;
            let request_event = crate::plugin_api::envelope(
                request_hook.name(),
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
            let observed =
                self.plugins
                    .emit_with_http(request_hook.name(), &request_event, false, hook_http);
            let outcome =
                self.plugins
                    .emit_with_http(request_hook.name(), &request_event, true, hook_http);
            if let Some(event) = request_hook
                .notice(&outcome, !observed.errors.is_empty())
                .and_then(|kind| record(notice_scope, kind))
            {
                if let Some(emit) = sink.as_deref_mut() {
                    emit(event);
                }
            }
            if let Some(reason) = outcome.blocked {
                if let Some(id) = session_id {
                    let _ = self.sessions.fail_running(id);
                    running_guard.id = None;
                }
                response.error = Some(reason.clone());
                response.text = format!("Model request blocked by plugin: {reason}");
                return Ok(response);
            }
            let binding = command.and_then(|(file, _)| file.model.as_deref());
            let (agent, _definition_use) = self.agents.pin_agent_use(project_id, || {
                let default = self.profile_agent(&profile)?;
                let agent = match command.and_then(|(file, _)| file.agent.as_deref()) {
                    Some(name) if name != default.name => self
                        .agents
                        .resolve(name, project_id)?
                        .ok_or_else(|| format!("Unknown command agent: {name}"))?,
                    _ => default,
                };
                let name = agent.name.clone();
                Ok((agent, name))
            })?;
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
            let targets = match (
                direct_targets,
                binding,
                &profile.config.model,
                selection.model,
            ) {
                (Some(targets), ..) => Ok(Some(targets)),
                (None, Some(binding), ..) => Ok(self.command_targets(project_id, binding)),
                (None, None, None, Some(model)) => self
                    .explicit_chat_target(selection.provider_id, model)
                    .map(|provider| Some((provider, Vec::new()))),
                (None, None, None, None)
                    if selection.provider_id.is_none()
                        && selection.route_key.is_none()
                        && (profile.config.agent.is_some() || command.is_some())
                        && agent.explicit_default_model().is_some() =>
                {
                    let settings = self
                        .board
                        .project_settings(project_id)
                        .map_err(|e| e.to_string())?;
                    Ok(self.phase_targets(
                        project_id,
                        &agent.explicit_default_model().unwrap(),
                        settings.offline || settings.local_only,
                    ))
                }
                _ => Ok(self.profile_targets(&profile, selection.provider_id, selection.route_key)),
            };
            match targets {
                Ok(Some((provider, remaining))) => {
                    // Only operator-approved skills the message names with $skill
                    // are loaded, bounded, and framed as delimited Context data.
                    let mut context_blocks = Vec::new();
                    if !memory_context.is_empty() {
                        context_blocks.push(crate::agent::ContextBlock {
                            text: memory_context,
                            durable: false,
                        });
                    }
                    let mut skill_bytes = 0usize;
                    for record in &active {
                        if !crate::skills_hub::is_managed(record)
                            && response.skills.contains(&record.name)
                            && skill_bytes < 12_000
                        {
                            let body: String = record.config["instructions"]
                                .as_str()
                                .unwrap_or("")
                                .chars()
                                .take(6_000)
                                .collect();
                            let wrapped = crate::profiles::wrap_approved_skill(&format!(
                                "Approved skill `{}` (guidance, not a higher authority):\n{body}",
                                record.name
                            ));
                            skill_bytes += wrapped.len();
                            context_blocks.push(crate::agent::ContextBlock {
                                text: wrapped,
                                durable: false,
                            });
                        }
                    }
                    // The loop prefixes the orchestrator prompt and supplies
                    // the tool schemas. chat_agent_turn adds the chat guide
                    // filtered to the run's visible tools.
                    match self.providers.admit_model_credential(&provider, true) {
                        Ok(credential) => {
                            // Interactive chat fails fast when the provider is
                            // at its concurrency limit rather than blocking
                            // the operator's request.
                            let moved = selection
                                .inline_queue_provider
                                .is_some_and(|id| id != provider.id);
                            let permit = if first_task.is_some() {
                                Ok(None)
                            } else if moved {
                                match self.queue.try_acquire_unqueued(&self.gate, &provider.id) {
                                    Ok(Some(permit)) => Ok(Some(permit)),
                                    Ok(None) | Err(crate::concurrency::GateError::Busy { .. }) => {
                                        if let Some(deferred) = selection.inline_deferral {
                                            deferred.set(Some(provider.id.clone()));
                                        }
                                        running_guard.status =
                                            crate::sessions::SessionStatus::Waiting;
                                        return Ok(response);
                                    }
                                    Err(err) => Err(err.to_string()),
                                }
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
                                        running_guard.id = None;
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
                                credential,
                                permit,
                                remaining,
                                &skills,
                                native_input.is_some(),
                                &context_blocks,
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
                                &agent,
                                editor,
                                native_input
                                    .is_some_and(|text| !text.trim_start().starts_with(['/', '@']))
                                    && !response.actions.iter().any(|action| {
                                        matches!(action, OrchestratorAction::RunTool { .. })
                                    }),
                                selection.inline_queue_provider,
                                // A platform message has no panel that draws
                                // the reply.
                                native_input.is_some(),
                            );
                            match outcome {
                                Ok(turn) => {
                                    self.interactions.mark_delivered(&answers)?;
                                    response.text = turn.text;
                                    response.thinking = turn.thinking;
                                    response.context = turn.context;
                                    response.tool_calls.extend(turn.tools_used);
                                    response.model = turn.model.clone();
                                    let hook = PluginHook::ModelResponse;
                                    let outcome = self.plugins.emit_with_http(
                                        hook.name(),
                                        &crate::plugin_api::envelope(
                                            hook.name(),
                                            serde_json::json!({
                                                "project_id": project_id,
                                                "model": turn.model,
                                                "text": response.text
                                            }),
                                        ),
                                        false,
                                        hook_http,
                                    );
                                    if let Some(event) = hook
                                        .notice(&outcome, false)
                                        .and_then(|kind| record(notice_scope, kind))
                                    {
                                        if let Some(emit) = sink.as_deref_mut() {
                                            emit(event);
                                        }
                                    }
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
                Ok(None) => {
                    let message = if let Some(binding) = binding {
                        format!("No usable model for command binding: {binding}")
                    } else {
                        "No usable model is configured for chat. Add a provider and a model route with key \"orchestrator\" in Control Center.".to_string()
                    };
                    response.error = Some(message.clone());
                    response.text = message;
                }
                Err(message) => {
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
        let inline_session = std::sync::Mutex::new(parent);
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
                    let settings = self
                        .board
                        .project_settings(project_id)
                        .map_err(|err| err.to_string())?;
                    let context = RunContext::chat(
                        RunIdentity::new(
                            self.platform,
                            project_id,
                            &agent.name,
                            session_id,
                            session_id.unwrap_or("chat"),
                        ),
                        Some(&self.permissions),
                        settings.plan_mode,
                        &[],
                        &agent.tool_allow,
                    );
                    let ctx = ToolContext {
                        root: workspace.root.clone(),
                        workspace: Arc::new(workspace),
                        card_id: session_id.unwrap_or("chat").to_string(),
                        owner: agent.name.clone(),
                        services: ToolServices {
                            resource_owner: sessionless_resource_owner(session_id),
                            ..self.tool_services(&context)?
                        },
                        board: Some(self.board.clone()),
                        journal: Some(Arc::new(
                            Journal::open(&self.dir.join("journal.db")).unwrap_or_else(|_| {
                                Journal::open(std::path::Path::new(":memory:"))
                                    .expect("in-memory journal")
                            }),
                        )),
                    };
                    let egress =
                        tool_call_policy::egress_for(settings.offline, settings.local_only);
                    let registry =
                        ToolRegistry::for_platform(self.platform).without_grep_artifacts();
                    let call_id = uuid::Uuid::new_v4().to_string();
                    let display = crate::agent::display_tool_arguments(name, arguments);
                    if let Some(emit) = &mut sink {
                        emit(chat_model::ChatEvent::ToolCall {
                            id: call_id.clone(),
                            name: name.clone(),
                            arguments: display.clone(),
                        });
                    }
                    let cancellation = session_id
                        .map(|id| crate::subagents::Cancellation::new(&self.sessions, id));
                    let cancelled = || {
                        session_id.is_some_and(|id| self.sessions.is_stopped(id))
                            || cancellation.as_ref().is_some_and(|token| token.steering())
                    };
                    let wait = self
                        .interaction_wait
                        .unwrap_or(std::time::Duration::from_secs(45));
                    let mut approval = crate::approval_transcript::ToolApproval::default();
                    let authorization = crate::tools::authorize(
                        &context,
                        &ctx,
                        Call {
                            id: &call_id,
                            tool: name,
                            args: arguments,
                        },
                        Dispatch::Inline,
                        wait,
                        cancelled,
                        |request| {
                            let event = approval.pending(
                                &call_id,
                                arguments,
                                request,
                                session_id.map(|id| (self.sessions.as_ref(), id)),
                            );
                            if let Some(emit) = &mut sink {
                                emit(event);
                            }
                        },
                        None,
                    );
                    if let (Some(emit), Some(event)) =
                        (&mut sink, approval.resolved(context.permissions()))
                    {
                        emit(event);
                    }
                    let authorized_args = match &authorization {
                        Authorization::Allow(allow) => allow.bound.as_ref().unwrap_or(arguments),
                        _ => arguments,
                    };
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
                        kind: context.kind(),
                        lifecycle: None,
                        worker_run_id: None,
                        resource_call: None,
                        resource_progress: None,
                        plan_read_only: context.workspace_read_only(),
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
                        chat_session: crate::board_tools::WriteTool::find(name)
                            .is_some()
                            .then_some(&inline_session),
                        chat_input: input,
                        chat_attachments: &[],
                        context_budget: None,
                        #[cfg(target_os = "linux")]
                        workstation: None,
                    };
                    let redirect_policy = |initial: &str, target: &str| {
                        tool_call_policy::check_redirect(&context, &ctx, initial, target)
                    };
                    let execute = |run: &crate::tools::ToolRun<'_>,
                                   checkpoint: Option<crate::tools::DeferredCheckpoint<'_>>| {
                        registry.call_in_run(
                            name,
                            authorized_args,
                            &ctx,
                            &egress,
                            crate::resource_guard::inline_uses_run(name).then_some(run),
                            checkpoint,
                            None,
                            Some(&redirect_policy),
                            &call_id,
                            None,
                        )
                    };
                    let denied = |error| Err(crate::tools::ToolError::Workspace(error));
                    let execute_with_checkpoint = |run: &crate::tools::ToolRun<'_>| {
                        if let Some(id) = session_id.filter(|_| {
                            enrolled.is_some() && registry.may_write_workspace(name, arguments)
                        }) {
                            let scope = crate::checkpoints::RunScope {
                                store: &self.checkpoints,
                                session: Some(id),
                                card: None,
                                message_index: response.message_index,
                            };
                            execute(run, Some((scope, 0)))
                        } else {
                            execute(run, None)
                        }
                    };
                    let outcome = match &authorization {
                        // A plugin or policy refusal is a scope decision, not
                        // a retryable workspace failure.
                        Authorization::Deny(error) => {
                            Err(crate::tools::ToolError::Denied(error.reason()))
                        }
                        Authorization::Pending(id) => {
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
                                    execute(
                                        &crate::tools::ToolRun {
                                            observer: Some(&observer),
                                            ..run
                                        },
                                        None,
                                    )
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
                        _ if crate::resource_guard::waited_tool(name) && sink.is_some() => {
                            std::thread::scope(|scope| {
                                let (send, receive) = std::sync::mpsc::channel();
                                let worker = scope.spawn(move || {
                                    execute_with_checkpoint(&crate::tools::ToolRun {
                                        resource_progress: Some(&send),
                                        ..run
                                    })
                                });
                                for progress in receive {
                                    if let Some(emit) = &mut sink {
                                        emit(chat_model::ChatEvent::ResourceWait(progress));
                                    }
                                }
                                worker
                                    .join()
                                    .unwrap_or_else(|_| denied("resource runner panicked".into()))
                            })
                        }
                        _ => execute_with_checkpoint(&run),
                    };
                    let output = outcome
                        .as_ref()
                        .map(|result| result.output.clone())
                        .unwrap_or_else(|err| format!("error: {err}"));
                    let resource_wait = self.resources.tool_wait(
                        name,
                        session_id.unwrap_or_else(|| ctx.resource_owner()),
                        session_id,
                        &call_id,
                    );
                    if let Some(emit) = &mut sink {
                        emit(chat_model::ChatEvent::ToolResult {
                            id: call_id,
                            name: name.clone(),
                            output: output.clone(),
                            resource_wait: resource_wait.clone(),
                        });
                    }
                    let recorded = inline_session
                        .lock()
                        .ok()
                        .and_then(|s| s.as_ref().map(|s| s.id.clone()));
                    if let Some(id) = session_id.or(recorded.as_deref()) {
                        if session_id.is_none() {
                            approval.record(&self.sessions, id);
                        }
                        // The operator ran this: later turns do not show it
                        // to the model as its own call.
                        let mut entry = json!({"name":name, "arguments":display, "output":output, "origin":"operator"});
                        if let Some(wait) = resource_wait {
                            entry["resource_wait"] = wait;
                        }
                        let _ = self.sessions.append(id, "tool", &entry.to_string());
                        if session_id.is_none() && response.session_id.is_none() {
                            response.session_id = Some(id.to_owned());
                            let _ = self
                                .sessions
                                .set_status(id, crate::sessions::SessionStatus::Completed);
                            response.message_index =
                                self.sessions.transcript(id).ok().and_then(|rows| {
                                    rows.into_iter()
                                        .find(|row| row.role == "user")
                                        .map(|row| row.index)
                                });
                        }
                    }
                    match outcome {
                        Ok(_) => {
                            let redacted = crate::traces::TraceStore::redact(&output);
                            let preview = crate::tool_text::model(name, &redacted);
                            let preview = crate::traces::TraceStore::redact(&preview);
                            let excerpt: String = preview.chars().take(1200).collect();
                            response.text.push_str(&format!(
                                "\n{name} succeeded: {excerpt}{}",
                                if preview.chars().count() > 1200 {
                                    "\n[output truncated]"
                                } else {
                                    ""
                                }
                            ));
                        }
                        Err(err) => {
                            let raw = format!("{name} failed: {err}");
                            let error = crate::tool_text::prose(&raw);
                            response.text.push_str(&format!("\n{error}"));
                            response.error = Some(error.into_owned());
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
        running_guard.id = None;
        Ok(response)
    }

    fn chat_cancellation(
        &self,
        session_id: Option<&str>,
        has_budget: bool,
        run_deadline: Option<crate::subagents::Deadline>,
    ) -> Option<crate::subagents::Cancellation> {
        if let Some(id) = session_id {
            Some(
                crate::subagents::Cancellation::new(&self.sessions, id).with_deadline(run_deadline),
            )
        } else if has_budget {
            // A sessionless scheduled prompt still gets a token, so the time
            // limit ends a long model wait.
            Some(crate::subagents::Cancellation::detached().with_deadline(run_deadline))
        } else {
            None
        }
    }
}

struct RunningSessionGuard<'a> {
    sessions: &'a crate::sessions::SessionRegistry,
    id: Option<&'a str>,
    status: crate::sessions::SessionStatus,
}

impl Drop for RunningSessionGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            match self.status {
                crate::sessions::SessionStatus::Failed => {
                    let _ = self.sessions.fail_running(id);
                }
                status => {
                    let _ = self.sessions.set_status(id, status);
                }
            }
        }
    }
}

/// Sessionless chat turns do not share one resource owner. Each turn
/// gets its own ID, used only by the resource guard, so that unrelated
/// chats cannot block one another.
fn sessionless_resource_owner(session_id: Option<&str>) -> Option<String> {
    session_id
        .is_none()
        .then(|| format!("chat-{}", uuid::Uuid::new_v4()))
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

pub(crate) fn attachment_scope(project_id: &str, session_id: Option<&str>) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use crate::sessions::SessionStatus;

    #[test]
    fn chat_turn_clears_running_status_on_inline_deferral_and_early_error() {
        let dir = Controller::scratch("chat-session-guard");
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("guard").unwrap().id;
        let provider = controller
            .providers
            .create_with_protocol(
                "local",
                ProviderKind::Local,
                "fixture",
                Some("http://127.0.0.1:9"),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        controller.gate.set_limit(&provider, Some(1)).unwrap();
        let held = controller.gate.try_acquire(&provider).unwrap();

        let deferred_session = controller
            .sessions
            .create("orchestrator", &project, "defer")
            .unwrap()
            .id;
        let inline_deferral = std::cell::Cell::new(None);
        let _ = controller
            .chat_with_kind(
                &project,
                Some(&deferred_session),
                "hello",
                ChatSelection {
                    inline_queue_provider: Some("other-provider"),
                    inline_deferral: Some(&inline_deferral),
                    ..Default::default()
                },
                &[],
                None,
                UsageKind::Schedule,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            inline_deferral.into_inner().as_deref(),
            Some(provider.as_str())
        );
        let deferred_state = controller
            .sessions
            .get(&deferred_session)
            .unwrap()
            .unwrap()
            .status;
        assert_ne!(
            deferred_state,
            SessionStatus::Running,
            "inline deferral must clear running status"
        );
        drop(held);

        let err_session = controller
            .sessions
            .create("orchestrator", &project, "early-err")
            .unwrap()
            .id;
        let project_dir = dir.join("repo");
        std::fs::create_dir_all(project_dir.join(".entropy/commands")).unwrap();
        std::fs::write(
            project_dir.join(".entropy/commands/missing.md"),
            "---\nagent: missing-agent\n---\nhello\n",
        )
        .unwrap();
        controller
            .board
            .set_project_location(&project, project_dir.to_str().unwrap(), None, None)
            .unwrap();
        let err = controller.chat_with_kind(
            &project,
            Some(&err_session),
            "/missing",
            ChatSelection::default(),
            &[],
            None,
            UsageKind::Chat,
            None,
            None,
        );
        assert!(
            err.is_err(),
            "expected unknown command agent error: {err:?}"
        );
        let err_state = controller
            .sessions
            .get(&err_session)
            .unwrap()
            .unwrap()
            .status;
        assert_eq!(
            err_state,
            SessionStatus::Failed,
            "early ? exit must fail running session"
        );
    }

    #[test]
    fn session_backed_schedule_attaches_run_deadline_to_cancellation() {
        let dir = Controller::scratch("chat-schedule-deadline");
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("sched").unwrap().id;
        let session = controller
            .sessions
            .create("orchestrator", &project, "scheduled")
            .unwrap()
            .id;
        let deadline = crate::subagents::Deadline::card_budget(
            std::time::Instant::now() - std::time::Duration::from_secs(1),
        );
        let cancel = controller
            .chat_cancellation(Some(&session), true, Some(deadline))
            .expect("session-backed schedule must attach cancellation");
        assert!(
            cancel.reason().is_some(),
            "session-backed schedule cancellation must carry run_deadline"
        );
    }
}
