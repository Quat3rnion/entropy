use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn drive(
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
pub(super) enum TurnEnd {
    /// The agent answered the prompt; carries the stop reason.
    Completed(String),
    /// The turn failed; carries the reason.
    Failed(String),
    /// The connection stopped without a result.
    Stopped(String),
}

/// Bounded wait for the agent process to exit after its stdin closed.
pub(super) const TEARDOWN_WAIT: Duration = Duration::from_secs(2);

/// The worker child is a std process on Unix and a confined-process shim on
/// Windows; both expose `try_wait`, so the loop is identical.
#[cfg(not(windows))]
pub(super) fn wait_for_exit(child: &mut std::process::Child, wait: Duration) -> bool {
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
pub(super) fn wait_for_exit(
    child: &mut crate::windows_isolation::ConfinedChild,
    wait: Duration,
) -> bool {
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

pub(super) fn emit(sink: &mut Option<&mut dyn FnMut(ChatEvent)>, event: ChatEvent) {
    if let Some(sink) = sink {
        sink(event);
    }
}

// ---------------------------------------------------------------------------
// Connection task (SDK client role on the bridged stdio)
// ---------------------------------------------------------------------------

pub(super) type AgentConnection = agent_client_protocol::v1::ConnectionTo<Agent>;

#[derive(Debug)]
pub(super) enum DriverMsg {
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
pub(super) struct PendingPermission {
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
pub(super) enum PermissionDecision {
    /// Select the offered option with this id.
    Selected(String),
    /// Fail closed: cancel the request without a selection.
    Cancelled,
}

pub(super) fn connection_task(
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

pub(super) fn internal(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::INTERNAL_ERROR, message.into())
}

pub(super) fn pending_permission(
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

pub(super) fn serde_tag<T: serde::Serialize>(value: &T) -> Option<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
}

pub(super) fn stop_reason_name(reason: agent_client_protocol::v1::schema::StopReason) -> String {
    serde_tag(&reason).unwrap_or_else(|| "other".to_string())
}

// ---------------------------------------------------------------------------
// Update capture and approval decisions (driver thread)
// ---------------------------------------------------------------------------

pub(super) struct TurnState<'a> {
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
pub(super) struct HeldMessage {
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
pub(super) fn text_of(block: agent_client_protocol::v1::schema::ContentBlock) -> Option<String> {
    match block {
        agent_client_protocol::v1::schema::ContentBlock::Text(text) => Some(text.text),
        _ => None,
    }
}

pub(super) fn tool_output_text(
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
pub(super) fn decide_permission(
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
pub(super) struct StdinWriter {
    pub(super) tx: Sender<Option<String>>,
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
