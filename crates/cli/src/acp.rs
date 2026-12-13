//! ACP v1 over stdio: translate controller SSE and delegate all agent work.
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::{schema::*, ConnectionTo};
use agent_client_protocol::{Agent, Client as Editor, Error, Responder, Stdio, V1};
use entropy_client::{
    Auth, Chat, ChatEvent, Client, EditorCapabilities, EditorOperation, EditorRequest,
    EditorResult, NewSession, SessionStatus,
};
use harness::tool_text;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

const HTTP_WAIT: Duration = Duration::from_secs(15);

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    url: Option<String>,
    token: Option<String>,
    project: Option<String>,
    profile: Option<String>,
    provider: Option<String>,
}

impl Config {
    fn load(path: Option<&Path>) -> Result<Self, String> {
        let mut config: Self = if let Some(path) = path {
            let text = std::fs::read(path).map_err(|_| "could not read ACP configuration")?;
            serde_json::from_slice(&text).map_err(|_| "invalid ACP configuration JSON")?
        } else {
            Self::default()
        };
        for (key, field) in [
            ("ENTROPY_URL", &mut config.url),
            ("ENTROPY_TOKEN", &mut config.token),
            ("ENTROPY_ACP_PROJECT", &mut config.project),
            ("ENTROPY_ACP_PROFILE", &mut config.profile),
            ("ENTROPY_ACP_PROVIDER", &mut config.provider),
        ] {
            if let Ok(value) = std::env::var(key) {
                *field = (!value.is_empty()).then_some(value);
            }
        }
        Ok(config)
    }
}

#[derive(Clone)]
struct Session {
    project: String,
    cwd: PathBuf,
    active: Option<watch::Sender<bool>>,
    turns: u64,
}

#[derive(Default)]
struct Connection {
    fs: Option<FileSystemCapabilities>,
    sessions: HashMap<SessionId, Session>,
}

struct Bridge {
    http: Client,
    project: Option<String>,
    profile: String,
    provider: Option<String>,
    state: Mutex<Connection>,
}

fn invalid(message: &str) -> Error {
    Error::invalid_params().data(json!({"detail": message}))
}

fn failed(message: impl ToString) -> Error {
    Error::internal_error().data(json!({"detail":message.to_string()}))
}

async fn control<T>(
    request: impl Future<Output = Result<T, entropy_client::Error>>,
) -> Result<T, Error> {
    tokio::time::timeout(HTTP_WAIT, request)
        .await
        .map_err(|_| failed("controller request timed out"))?
        .map_err(failed)
}

pub(super) fn run(config: Option<&Path>) -> Result<(), String> {
    let Config {
        url,
        token,
        project,
        profile,
        provider,
    } = Config::load(config)?;
    let http = Client::new(
        url.as_deref().unwrap_or("http://127.0.0.1:8080"),
        token.as_deref().map_or(Auth::None, Auth::Bearer),
    )
    .map_err(|error| error.to_string())?;
    let bridge = Arc::new(Bridge {
        http,
        project,
        profile: profile.unwrap_or_else(|| "general".into()),
        provider,
        state: Mutex::new(Connection::default()),
    });
    let init = bridge.clone();
    let new = bridge.clone();
    let prompt = bridge.clone();
    let cancel = bridge;
    // The SDK drives both directions. Prompt work must be spawned, not
    // awaited in the dispatch callback: cancel and editor replies use it too.
    let agent = Agent
        .v1()
        .name("entropy")
        .on_receive_request(
            async move |req: InitializeRequest, responder: Responder<InitializeResponse, V1>, _| {
                let mut state = init.state.lock().unwrap();
                if state.fs.is_some() {
                    return responder
                        .respond_with_error(invalid("connection is already initialized"));
                }
                if req.protocol_version == ProtocolVersion::V1 {
                    state.fs = Some(req.client_capabilities.fs);
                }
                responder.respond(
                    InitializeResponse::new(ProtocolVersion::V1)
                        .agent_info(Implementation::new("entropy", env!("CARGO_PKG_VERSION"))),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: NewSessionRequest, responder: Responder<NewSessionResponse, V1>, _| {
                responder.respond_with_result(new.new_session(req).await)
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: PromptRequest,
                        responder: Responder<PromptResponse, V1>,
                        cx: ConnectionTo<Editor>| {
                let bridge = prompt.clone();
                let (session, rx, fs) = match bridge.begin(&req.session_id) {
                    Ok(active) => active,
                    Err(error) => return responder.respond_with_error(error),
                };
                let connection = cx.clone();
                cx.spawn(async move {
                    let result = bridge.turn(&connection, &req, session, rx, fs).await;
                    bridge
                        .state
                        .lock()
                        .unwrap()
                        .sessions
                        .get_mut(&req.session_id)
                        .unwrap()
                        .active = None;
                    responder.respond_with_result(result.map(PromptResponse::new))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |req: CancelNotification, _| {
                if let Some(active) = cancel
                    .state
                    .lock()
                    .unwrap()
                    .sessions
                    .get(&req.session_id)
                    .and_then(|session| session.active.as_ref())
                {
                    active.send_replace(true);
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "could not start ACP runtime")?
        .block_on(agent.connect_to(Stdio::new()))
        .map_err(|_| "stdio protocol connection failed".into())
}

impl Bridge {
    async fn new_session(&self, req: NewSessionRequest) -> Result<NewSessionResponse, Error> {
        if self.state.lock().unwrap().fs.is_none() {
            return Err(invalid("initialize first"));
        }
        if !req.cwd.is_absolute()
            || req
                .cwd
                .components()
                .any(|part| part == Component::ParentDir)
        {
            return Err(invalid("an absolute working directory is required"));
        }
        if !req.mcp_servers.is_empty() || req.system_prompt.is_some() {
            return Err(invalid(
                "configure MCP and system prompts on the controller",
            ));
        }
        let projects = control(self.http.projects()).await?;
        let mut matches = projects
            .into_iter()
            .filter(|project| match self.project.as_deref() {
                Some(id) => project.id == id,
                None => project
                    .directory
                    .as_deref()
                    .is_some_and(|dir| Path::new(dir) == req.cwd),
            });
        let project = matches.next().filter(|_| matches.next().is_none()).ok_or_else(|| {
            invalid("select one enrolled project with ENTROPY_ACP_PROJECT or match its checkout to the editor folder")
        })?;
        let result = control(self.http.new_session(&NewSession {
            project: &project.id,
            goal: "Editor chat",
            profile_id: &self.profile,
        }))
        .await?;
        let id = SessionId::new(result.id);
        self.state.lock().unwrap().sessions.insert(
            id.clone(),
            Session {
                project: project.id,
                cwd: req.cwd,
                active: None,
                turns: 0,
            },
        );
        Ok(NewSessionResponse::new(id))
    }

    fn begin(
        &self,
        id: &SessionId,
    ) -> Result<(Session, watch::Receiver<bool>, FileSystemCapabilities), Error> {
        let mut state = self.state.lock().unwrap();
        let fs = state
            .fs
            .clone()
            .ok_or_else(|| invalid("initialize first"))?;
        let session = state
            .sessions
            .get_mut(id)
            .ok_or_else(|| invalid("unknown session"))?;
        if session.active.is_some() {
            return Err(invalid("the session already has an active prompt"));
        }
        let (tx, rx) = watch::channel(false);
        let mut turn = session.clone();
        session.active = Some(tx);
        session.turns += 1;
        turn.turns = session.turns;
        Ok((turn, rx, fs))
    }

    async fn turn(
        &self,
        cx: &ConnectionTo<Editor>,
        req: &PromptRequest,
        session: Session,
        mut cancel: watch::Receiver<bool>,
        fs: FileSystemCapabilities,
    ) -> Result<StopReason, Error> {
        let id = &req.session_id;
        let mut text = Vec::new();
        for block in &req.prompt {
            match block {
                ContentBlock::Text(block) => text.push(block.text.as_str()),
                _ => return Err(invalid("only text prompts are supported")),
            }
        }
        let input = text.join("\n");
        if input.trim().is_empty() {
            return Err(invalid("a prompt is required"));
        }
        if *cancel.borrow() {
            return Ok(StopReason::Cancelled);
        }
        let mut stream = control(self.http.chat(&Chat {
            project_id: &session.project,
            input: &input,
            session_id: Some(&id.0),
            provider_id: self.provider.as_deref(),
            editor: Some(EditorCapabilities {
                read: fs.read_text_file,
                write: fs.write_text_file,
            }),
            ..Chat::default()
        }))
        .await?;
        let mut started = false;
        let mut stopped = false;
        let mut updates = Updates {
            cx,
            session: id,
            turn: session.turns,
            tools: HashMap::new(),
            ordinal: 0,
        };
        let mut saw_text = false;
        let mut saw_thought = false;
        let result = loop {
            if started && !stopped && *cancel.borrow() {
                let receipt = control(self.http.stop(&id.0, &session.project)).await?;
                if let Some(cleanup) = receipt.cleanup.filter(|c| c.state == "failed") {
                    // The stop is committed; keep the cleanup warning visible
                    // instead of repeating the request.
                    eprintln!(
                        "entropy: stop committed; resource cleanup failed: {}",
                        cleanup.error.unwrap_or_else(|| "unknown reason".into())
                    );
                }
                stopped = true;
            }
            let next = if started && !stopped {
                tokio::select! {
                    biased;
                    _ = wait_cancel(&mut cancel) => continue,
                    event = stream.next() => event,
                }
            } else {
                stream.next().await
            };
            let event = match next {
                Ok(Some(event)) => event,
                _ if stopped => break Ok(StopReason::Cancelled),
                Err(error) => break Err(failed(error)),
                Ok(None) => break Err(failed("chat did not return a result")),
            };
            match event {
                ChatEvent::Started | ChatEvent::SessionStarted { .. } => started = true,
                // No new tool consent or file operations after Stop.
                ChatEvent::Approval(_) | ChatEvent::Editor(_) if *cancel.borrow() => continue,
                ChatEvent::Thinking(text) => {
                    saw_thought = true;
                    updates.chunk(text, true)?;
                }
                ChatEvent::Delta(text) => {
                    saw_text = true;
                    updates.chunk(text, false)?;
                }
                ChatEvent::ToolCall(call) => {
                    updates.start(&call.id, &call.name, call.arguments)?;
                    saw_text = false;
                }
                ChatEvent::ToolProgress { id } => {
                    if let Some(call) = updates.tools.get(&id) {
                        updates.status(call, ToolCallStatus::InProgress, None)?;
                    }
                }
                ChatEvent::ToolResult(result) => {
                    let call = updates.start(&result.id, &result.name, Value::Null)?;
                    let status = if result
                        .output
                        .trim_start()
                        .to_ascii_lowercase()
                        .starts_with("error:")
                        || result.output.contains(" blocked by plugin:")
                        || result.output.ends_with("awaits operator approval")
                    {
                        ToolCallStatus::Failed
                    } else {
                        ToolCallStatus::Completed
                    };
                    let preview = tool_text::model(&result.name, &result.output).into_owned();
                    updates.status(&call, status, Some(preview))?;
                    updates.tools.remove(&result.id);
                }
                ChatEvent::Approval(approval) => {
                    let call =
                        updates.start(&approval.id, &approval.name, approval.arguments.clone())?;
                    // An exact-preview approval binds to a reviewed hash the
                    // client cannot produce, so "Allow once" here is unusable.
                    // Route it to the Control Center; keep Deny working.
                    let exact_preview =
                        harness::tool_permissions::requires_approval_preview(&approval.name);
                    let title = if exact_preview {
                        format!(
                            "Review {} in Control Center?",
                            tool_title(&approval.name, &approval.arguments)
                        )
                    } else {
                        format!("Allow {}?", tool_title(&approval.name, &approval.arguments))
                    };
                    let mut options = vec![PermissionOption::new(
                        "deny",
                        "Deny",
                        PermissionOptionKind::RejectOnce,
                    )];
                    if !exact_preview {
                        options.insert(
                            0,
                            PermissionOption::new(
                                "allow",
                                "Allow once",
                                PermissionOptionKind::AllowOnce,
                            ),
                        );
                    }
                    if exact_preview {
                        updates.chunk(
                            "This change needs its exact preview: review it in Control Center > Permissions.\n".to_string(),
                            false,
                        )?;
                    }
                    let permission = cx.send_request(RequestPermissionRequest::new(
                        id.clone(),
                        ToolCallUpdate::new(
                            call,
                            ToolCallUpdateFields::new()
                                .title(title)
                                .content(vec![tool_content(&approval.arguments.to_string())]),
                        ),
                        options,
                    ));
                    tokio::select! {
                        biased;
                        _ = wait_cancel(&mut cancel) => {},
                        response = permission.block_task() => {
                            let allow = response.is_ok_and(|response| {
                                matches!(response.outcome, RequestPermissionOutcome::Selected(choice) if choice.option_id.0.as_ref() == "allow")
                            });
                            // A simultaneous decision in the web UI can settle the same ask.
                            match control(self.http.decide_approval(&approval.request_id, allow)).await {
                                Ok(()) => {},
                                Err(error) => updates.chunk(format!("Could not send the tool decision: {}", error.data.unwrap_or_default()), false)?,
                            }
                        }
                    }
                }
                ChatEvent::Interaction(item) => {
                    // Generic questions, rendered pages and secret entry are not
                    // authorizations. Leave them in the controller's interaction inbox.
                    updates.chunk(
                        format!(
                            "\nThe controller needs input in its interaction inbox ({}).\n",
                            item.kind
                        ),
                        false,
                    )?;
                }
                ChatEvent::Plan(entries) => {
                    let entries: Vec<PlanEntry> = serde_json::from_value(Value::Array(entries.into_iter()
                        .map(|entry| json!({"content":entry.content,"priority":entry.priority,"status":entry.status})).collect()))
                        .map_err(|_| failed("invalid controller plan"))?;
                    updates.send(SessionUpdate::Plan(Plan::new(entries)))?;
                }
                ChatEvent::Editor(request) => {
                    self.file(cx, id, &session.cwd, &fs, request, &mut cancel)
                        .await?
                }
                ChatEvent::Done(response) => {
                    if stopped || *cancel.borrow() {
                        break Ok(StopReason::Cancelled);
                    }
                    if let Some(error) = response.error {
                        break Err(failed(error));
                    }
                    if !saw_thought {
                        if let Some(text) = response.thinking.filter(|text| !text.is_empty()) {
                            updates.chunk(text, true)?;
                        }
                    }
                    if !saw_text && !response.text.is_empty() {
                        updates.chunk(response.text, false)?;
                    }
                    // A Stop from the controller UI also ends this ACP turn.
                    let session = control(self.http.session(&id.0)).await?;
                    break Ok(if session.status == SessionStatus::Stopped {
                        StopReason::Cancelled
                    } else {
                        StopReason::EndTurn
                    });
                }
                ChatEvent::Error(error) => {
                    break if stopped || *cancel.borrow() {
                        Ok(StopReason::Cancelled)
                    } else {
                        Err(failed(error))
                    }
                }
                _ => {}
            }
        };
        for call in updates.tools.values() {
            updates.status(call, ToolCallStatus::Failed, None)?;
        }
        result
    }

    async fn file(
        &self,
        cx: &ConnectionTo<Editor>,
        id: &SessionId,
        cwd: &Path,
        fs: &FileSystemCapabilities,
        request: EditorRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), Error> {
        let path = Path::new(&request.path);
        let run = async {
            if request.path.is_empty()
                || request.path.contains(['\\', ':'])
                || !path
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
            {
                return None;
            }
            let absolute = cwd.join(path);
            // Catch resolved paths outside the root as well as lexical traversal.
            // The editor remains responsible for its own time-of-use check.
            let mut resolved = None;
            for parent in absolute.ancestors() {
                match parent.symlink_metadata() {
                    Ok(_) => {
                        resolved = Some(parent.canonicalize().ok()?);
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
            let resolved = resolved?;
            if !resolved.starts_with(cwd.canonicalize().ok()?) {
                return None;
            }
            match request.operation {
                EditorOperation::Read { line, limit } if fs.read_text_file => {
                    let response = cx
                        .send_request(
                            ReadTextFileRequest::new(id.clone(), absolute)
                                .line(line)
                                .limit(limit),
                        )
                        .block_task()
                        .await
                        .ok()?;
                    Some(Some(response.content))
                }
                EditorOperation::Write { content } if fs.write_text_file => {
                    cx.send_request(WriteTextFileRequest::new(id.clone(), absolute, content))
                        .block_task()
                        .await
                        .ok()?;
                    Some(None)
                }
                _ => None,
            }
        };
        let result = tokio::select! {
            biased;
            _ = wait_cancel(cancel) => return Ok(()),
            result = tokio::time::timeout(Duration::from_secs(45), run) => result.ok().flatten(),
        };
        control(self.http.editor_result(
            &request.request_id,
            &match &result {
                Some(Some(content)) if content.len() <= 1_000_000 => EditorResult::Content(content),
                Some(None) => EditorResult::Written,
                _ => EditorResult::Declined,
            },
        ))
        .await
    }
}

async fn wait_cancel(cancel: &mut watch::Receiver<bool>) {
    let _ = cancel.wait_for(|value| *value).await;
}

fn text_block(text: String) -> ContentBlock {
    ContentBlock::Text(TextContent::new(text))
}

fn tool_content(text: &str) -> ToolCallContent {
    ToolCallContent::from(text_block(tool_text::exact(text).into_owned()))
}

fn tool_title(name: &str, args: &Value) -> String {
    let title = match (name, args["path"].as_str()) {
        ("editor_read", Some(path)) => format!("Read editor buffer: {path}"),
        ("editor_write", Some(path)) => format!("Write editor buffer: {path}"),
        (_, Some(path)) => format!("{name}: {path}"),
        _ => return tool_text::exact(name).into_owned(),
    };
    tool_text::exact(&title).into_owned()
}

struct Updates<'a> {
    cx: &'a ConnectionTo<Editor>,
    session: &'a SessionId,
    turn: u64,
    tools: HashMap<String, ToolCallId>,
    ordinal: u64,
}

impl Updates<'_> {
    fn send(&self, update: SessionUpdate) -> Result<(), Error> {
        self.cx
            .send_notification(SessionNotification::new(self.session.clone(), update))
    }

    fn chunk(&self, text: String, thought: bool) -> Result<(), Error> {
        let chunk = ContentChunk::new(text_block(text));
        self.send(if thought {
            SessionUpdate::AgentThoughtChunk(chunk)
        } else {
            SessionUpdate::AgentMessageChunk(chunk)
        })
    }

    fn start(&mut self, id: &str, name: &str, args: Value) -> Result<ToolCallId, Error> {
        if let Some(found) = self.tools.get(id) {
            return Ok(found.clone());
        }
        self.ordinal += 1;
        let acp_id = ToolCallId::new(format!("{}:{}", self.turn, self.ordinal));
        let kind = match name {
            "read" | "editor_read" => ToolKind::Read,
            "attributed_edit" | "editor_write" => ToolKind::Edit,
            "managed_shell" | "tests" => ToolKind::Execute,
            "glob" | "grep" => ToolKind::Search,
            _ => ToolKind::Other,
        };
        self.send(SessionUpdate::ToolCall(
            ToolCall::new(acp_id.clone(), tool_title(name, &args))
                .name(name.to_owned())
                .kind(kind)
                .raw_input(args),
        ))?;
        self.tools.insert(id.into(), acp_id.clone());
        Ok(acp_id)
    }

    fn status(
        &self,
        id: &ToolCallId,
        status: ToolCallStatus,
        output: Option<String>,
    ) -> Result<(), Error> {
        let fields = ToolCallUpdateFields::new().status(status);
        let fields = match output {
            Some(text) => fields.content(vec![tool_content(&text)]),
            None => fields,
        };
        self.send(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            id.clone(),
            fields,
        )))
    }
}
