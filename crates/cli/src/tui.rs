use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
};
use entropy_client::{
    Access, ApprovalScope, Card, CardStatus, Chat, ChatEvent, Client, Guidance, InteractionRequest,
    PendingInteraction, Project, Role, Session, Spend, StopReceipt,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

mod approval;
mod display;
mod forge_credentials;
#[cfg(test)]
mod tests;
mod updates;
mod view;

pub(super) use display::Overrides;
#[cfg(test)]
pub(super) use display::{ColorMode, Theme};
use display::{Display, Tone};
use forge_credentials::ForgeCredentials;
use updates::Updates;
use view::{Activity, HELP};

const COLUMNS: &[(CardStatus, &str, Tone)] = &[
    (CardStatus::Draft, "Draft", Tone::Muted),
    (CardStatus::Triage, "Triage", Tone::Muted),
    (CardStatus::Todo, "Todo", Tone::Text),
    (CardStatus::Ready, "Ready", Tone::Accent),
    (CardStatus::PlanReady, "Plan ready", Tone::Review),
    (CardStatus::Running, "Running", Tone::Info),
    (CardStatus::Paused, "Paused", Tone::Warn),
    (CardStatus::Blocked, "Blocked", Tone::Bad),
    (CardStatus::Review, "Review", Tone::Review),
    (CardStatus::Done, "Done", Tone::Ok),
    (CardStatus::Canceled, "Canceled", Tone::Muted),
    (CardStatus::Archived, "Archived", Tone::Muted),
    (CardStatus::Unknown, "Unknown", Tone::Muted),
];

#[derive(Clone, Copy)]
enum Page {
    Board,
    Chat,
    Sessions,
    Projects,
    Inbox,
    ForgeCredentials,
}

#[derive(Default)]
enum Help {
    #[default]
    Closed,
    Keyboard,
    Updates,
}

enum Row {
    Text(String),
    User(String),
    Reply(String),
    Thinking(String),
    Tool {
        id: String,
        name: String,
        detail: String,
        state: ToolState,
    },
}

enum ToolState {
    Running,
    Done,
    Failed,
    Recorded,
    NoResult,
}

enum Ask {
    Approval {
        id: String,
        name: String,
        arguments: Value,
        resources: Vec<Value>,
        remember_project: bool,
    },
    Interaction {
        item: InteractionRequest,
        answers: Vec<String>,
    },
}

struct ChatState {
    id: Option<String>,
    profile: Option<String>,
    model: Option<String>,
    live: bool,
    status: String,
    visit: Vec<Row>,
    context: Option<Value>,
    spend: Option<Spend>,
    spend_refresh: Option<oneshot::Receiver<Option<Spend>>>,
    stream: Option<mpsc::Receiver<Result<ChatEvent, entropy_client::Error>>>,
    job: Option<tokio::task::JoinHandle<()>>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            id: None,
            profile: None,
            model: None,
            live: false,
            status: "Idle".into(),
            visit: vec![],
            context: None,
            spend: None,
            spend_refresh: None,
            stream: None,
            job: None,
        }
    }
}

struct CardInspector {
    summary: Vec<String>,
    spend: Option<Spend>,
}

/// A key-triggered controller request that must not block the key loop.
/// `drain()` applies each result only while its scope still holds; a late
/// result for a changed selection is dropped instead of replacing it.
enum InFlight {
    Cards {
        project: String,
        rx: oneshot::Receiver<Result<Vec<Card>, String>>,
    },
    Sessions {
        rx: oneshot::Receiver<Result<Vec<Session>, String>>,
    },
    Asks {
        project: Option<String>,
        rx: oneshot::Receiver<Result<Vec<PendingInteraction>, String>>,
    },
    Inspect {
        card: String,
        rx: oneshot::Receiver<Result<CardInspector, String>>,
    },
    Open {
        session: String,
        rx: oneshot::Receiver<Result<ChatState, String>>,
    },
    Decide {
        ask: String,
        rx: oneshot::Receiver<Result<(), String>>,
    },
    Stop {
        rx: oneshot::Receiver<Result<StopReceipt, String>>,
    },
    Inject {
        notice: &'static str,
        restore: String,
        rx: oneshot::Receiver<Result<(), String>>,
    },
    Answer {
        item: String,
        restore: String,
        rx: oneshot::Receiver<Result<(), String>>,
    },
}

/// The selection a result is only valid for when it arrives late.
enum Scope {
    None,
    Cards(Option<String>),
    Asks(Option<String>),
    Inspect(String),
    Open(String),
    Decide(String),
    Answer(String, String),
    Inject(&'static str, String),
}

/// The outcome of one completed controller request.
enum Reply {
    Cards(Result<Vec<Card>, String>),
    Sessions(Result<Vec<Session>, String>),
    Asks(Result<Vec<PendingInteraction>, String>),
    Inspect(Result<CardInspector, String>),
    Open(Result<ChatState, String>),
    Sent(Result<(), String>),
    Stop(Result<StopReceipt, String>),
}

/// Run one controller request in the background. The key loop stays
/// responsive and the result arrives through the returned receiver. A
/// request is sent exactly once; nothing is retried automatically.
fn request<T, F>(future: F) -> oneshot::Receiver<Result<T, String>>
where
    F: std::future::Future<Output = Result<T, entropy_client::Error>> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let _ = tx.send(future.await.map_err(|error| error.to_string()));
    });
    rx
}

pub(super) struct App {
    client: Client,
    access: Access,
    display: Display,
    activity: Activity,
    page: Page,
    previous: Page,
    projects: Vec<Project>,
    project: usize,
    cards: Vec<Card>,
    column: usize,
    row: usize,
    inspector: Option<CardInspector>,
    sessions: Vec<Session>,
    filter: String,
    searching: bool,
    chat: ChatState,
    asks: Vec<Ask>,
    ask: usize,
    typing: bool,
    draft: String,
    forge_credentials: ForgeCredentials,
    help: Help,
    updates: Updates,
    thinking: bool,
    confirm_stop: bool,
    pub(super) notice: String,
    quit: bool,
    scrollback: usize,
    in_flight: Vec<InFlight>,
}

impl App {
    #[cfg(test)]
    pub(super) async fn connect(
        client: Client,
        theme: Theme,
        colors: ColorMode,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::open(client, Display::testing(theme, colors)).await
    }

    async fn open(client: Client, display: Display) -> Result<Self, Box<dyn std::error::Error>> {
        let access = client.access().await?;
        if access.required && access.principal.is_none() {
            return Err("Sign in with ENTROPY_TOKEN or ENTROPY_SESSION_COOKIE.".into());
        }
        let mut app = Self {
            projects: client.projects().await?,
            client,
            access,
            display,
            activity: Activity::default(),
            page: Page::Board,
            previous: Page::Board,
            project: 0,
            cards: vec![],
            column: 0,
            row: 0,
            inspector: None,
            sessions: vec![],
            filter: String::new(),
            searching: false,
            chat: ChatState::default(),
            asks: vec![],
            ask: 0,
            typing: false,
            draft: String::new(),
            forge_credentials: ForgeCredentials::default(),
            help: Help::Closed,
            updates: Updates::default(),
            thinking: false,
            confirm_stop: false,
            notice: String::new(),
            quit: false,
            scrollback: 0,
            in_flight: vec![],
        };
        app.load_board().await;
        app.updates.start(&app.client, false);
        Ok(app)
    }

    fn operator(&self) -> bool {
        !self.access.required
            || self
                .access
                .principal
                .as_ref()
                .is_some_and(|p| matches!(p.role, Role::Operator | Role::Admin | Role::Owner))
    }

    fn project_id(&self) -> Option<&str> {
        self.projects.get(self.project).map(|p| p.id.as_str())
    }

    fn column_cards(&self, column: usize) -> impl Iterator<Item = &Card> {
        self.cards
            .iter()
            .filter(move |card| card.status == COLUMNS[column].0)
    }

    async fn load_board(&mut self) {
        if let Some(project) = self.project_id() {
            match self.client.cards(project).await {
                Ok(cards) => {
                    self.cards = cards;
                    if self.column_cards(self.column).next().is_none() {
                        self.column = (0..COLUMNS.len())
                            .find(|i| self.column_cards(*i).next().is_some())
                            .unwrap_or(0);
                    }
                    self.clamp_row();
                }
                Err(error) => self.notice = error.to_string(),
            }
        }
    }

    /// Load the board in the background for the current project. Repeated
    /// presses while a load is pending do not send a second request.
    fn request_board(&mut self) {
        let Some(project) = self.project_id().map(str::to_owned) else {
            return;
        };
        if self.in_flight.iter().any(|request| {
            matches!(request, InFlight::Cards { project: known, .. } if *known == project)
        }) {
            return;
        }
        let client = self.client.clone();
        let requested = project.clone();
        let rx = request(async move { client.cards(&requested).await });
        self.in_flight.push(InFlight::Cards { project, rx });
    }

    fn request_sessions(&mut self) {
        if self
            .in_flight
            .iter()
            .any(|request| matches!(request, InFlight::Sessions { .. }))
        {
            return;
        }
        let client = self.client.clone();
        let rx = request(async move { client.sessions().await });
        self.in_flight.push(InFlight::Sessions { rx });
    }

    fn request_asks(&mut self) {
        if self
            .in_flight
            .iter()
            .any(|request| matches!(request, InFlight::Asks { .. }))
        {
            return;
        }
        let client = self.client.clone();
        let project = self.project_id().map(str::to_owned);
        let rx = request(async move { client.pending_interactions().await });
        self.in_flight.push(InFlight::Asks { project, rx });
    }

    /// Inspect the selected card in the background. The result is only shown
    /// while that card is still the selection.
    fn request_inspect(&mut self) {
        let Some(id) = self
            .column_cards(self.column)
            .nth(self.row)
            .map(|card| card.id.clone())
        else {
            return;
        };
        if self
            .in_flight
            .iter()
            .any(|request| matches!(request, InFlight::Inspect { card, .. } if *card == id))
        {
            return;
        }
        let client = self.client.clone();
        let requested = id.clone();
        let rx = request(async move {
            let card = client.card(&requested).await?;
            let checks = match client.checks(&requested).await {
                Ok(checks) if checks.is_empty() => "Verification: not_run".into(),
                Ok(checks) => format!(
                    "Verification: {}",
                    checks
                        .iter()
                        .map(|check| format!(
                            "{}: {}",
                            check.name,
                            if check.passed { "passed" } else { "failed" }
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Err(error) => format!("Verification unavailable: {error}"),
            };
            Ok(CardInspector {
                summary: vec![
                    card.title,
                    card_summary(&card.status, card.priority, card.dependencies.len()),
                    checks,
                    card.body,
                ],
                spend: client.card_spend(&requested).await.ok().flatten(),
            })
        });
        self.in_flight.push(InFlight::Inspect { card: id, rx });
    }

    /// Open the selected session in the background. The transcript replaces
    /// the chat only while that session is still the selection.
    fn request_open_session(&mut self) {
        if self.chat.live {
            self.notice = "Finish or stop the current turn before opening another session.".into();
            return;
        }
        let Some(session) = self.session_options().nth(self.row) else {
            return;
        };
        let id = session.id.clone();
        if self
            .in_flight
            .iter()
            .any(|request| matches!(request, InFlight::Open { session: known, .. } if *known == id))
        {
            return;
        }
        let card = session.card_id.clone();
        let profile = session.profile_id.clone();
        let can_continue = session.card_id.is_none()
            && !matches!(
                session.status,
                entropy_client::SessionStatus::Running | entropy_client::SessionStatus::Unknown
            );
        let client = self.client.clone();
        let requested = id.clone();
        let rx = request(async move {
            let entries = client.transcript(&requested).await?;
            let spend = match card.as_deref() {
                Some(card) => client.card_spend(card).await,
                None => client.session_spend(&requested).await,
            }
            .ok()
            .flatten();
            Ok(ChatState {
                id: Some(requested.clone()),
                profile: Some(profile),
                spend,
                status: if can_continue {
                    "Idle"
                } else {
                    "Read-only transcript"
                }
                .into(),
                visit: entries
                    .into_iter()
                    .filter(|e| !e.reverted)
                    .map(|e| match e.role.as_str() {
                        "user" => Row::User(e.text),
                        "assistant" | "assistant_progress" => Row::Reply(e.text),
                        "thinking" => Row::Thinking(e.text),
                        "tool" => {
                            let data: Value = serde_json::from_str(&e.text).unwrap_or(Value::Null);
                            Row::Tool {
                                id: String::new(),
                                name: data["name"].as_str().unwrap_or("Tool").into(),
                                detail: data
                                    .get("arguments")
                                    .map(Value::to_string)
                                    .unwrap_or_default(),
                                state: ToolState::Recorded,
                            }
                        }
                        _ => Row::Text(format!("{}: {}", e.role, e.text)),
                    })
                    .collect(),
                ..Default::default()
            })
        });
        self.in_flight.push(InFlight::Open { session: id, rx });
    }

    fn drain_requests(&mut self) -> bool {
        let mut changed = false;
        let mut index = 0;
        while index < self.in_flight.len() {
            let reply = match &mut self.in_flight[index] {
                InFlight::Cards { rx, .. } => rx.try_recv().map(Reply::Cards),
                InFlight::Sessions { rx } => rx.try_recv().map(Reply::Sessions),
                InFlight::Asks { rx, .. } => rx.try_recv().map(Reply::Asks),
                InFlight::Inspect { rx, .. } => rx.try_recv().map(Reply::Inspect),
                InFlight::Open { rx, .. } => rx.try_recv().map(Reply::Open),
                InFlight::Decide { rx, .. }
                | InFlight::Inject { rx, .. }
                | InFlight::Answer { rx, .. } => rx.try_recv().map(Reply::Sent),
                InFlight::Stop { rx } => rx.try_recv().map(Reply::Stop),
            };
            match reply {
                Err(oneshot::error::TryRecvError::Empty) => index += 1,
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.in_flight.remove(index);
                    self.notice = "The controller did not answer the request.".into();
                    changed = true;
                }
                Ok(reply) => {
                    let scope = match &self.in_flight[index] {
                        InFlight::Cards { project, .. } => Scope::Cards(Some(project.clone())),
                        InFlight::Sessions { .. } | InFlight::Stop { .. } => Scope::None,
                        InFlight::Asks { project, .. } => Scope::Asks(project.clone()),
                        InFlight::Inspect { card, .. } => Scope::Inspect(card.clone()),
                        InFlight::Open { session, .. } => Scope::Open(session.clone()),
                        InFlight::Decide { ask, .. } => Scope::Decide(ask.clone()),
                        InFlight::Inject {
                            notice, restore, ..
                        } => Scope::Inject(notice, restore.clone()),
                        InFlight::Answer { item, restore, .. } => {
                            Scope::Answer(item.clone(), restore.clone())
                        }
                    };
                    self.in_flight.remove(index);
                    changed |= self.apply_request(reply, scope);
                }
            }
        }
        changed
    }

    fn apply_request(&mut self, reply: Reply, scope: Scope) -> bool {
        match (reply, scope) {
            (Reply::Cards(result), Scope::Cards(project)) => match result {
                Ok(cards) => {
                    if self.project_id() == project.as_deref() {
                        self.cards = cards;
                        if self.column_cards(self.column).next().is_none() {
                            self.column = (0..COLUMNS.len())
                                .find(|i| self.column_cards(*i).next().is_some())
                                .unwrap_or(0);
                        }
                        self.clamp_row();
                        true
                    } else {
                        false
                    }
                }
                Err(error) => {
                    self.notice = error;
                    true
                }
            },
            (Reply::Sessions(result), Scope::None) => match result {
                Ok(sessions) => {
                    self.sessions = sessions.into_iter().rev().collect();
                    self.clamp_row();
                    true
                }
                Err(error) => {
                    self.notice = error;
                    true
                }
            },
            (Reply::Asks(result), Scope::Asks(project)) => match result {
                Ok(items) => {
                    if project.is_some() && self.project_id() == project.as_deref() {
                        for pending in items {
                            if self.project_id() == Some(&pending.project_id) {
                                self.add_interaction(pending.request);
                            }
                        }
                        true
                    } else {
                        false
                    }
                }
                Err(error) => {
                    self.notice = error;
                    true
                }
            },
            (Reply::Inspect(result), Scope::Inspect(card)) => match result {
                Ok(inspector) => {
                    let selected = matches!(self.page, Page::Board)
                        && self
                            .column_cards(self.column)
                            .nth(self.row)
                            .map(|selected| selected.id.as_str())
                            == Some(card.as_str());
                    if selected {
                        self.inspector = Some(inspector);
                        true
                    } else {
                        false
                    }
                }
                Err(error) => {
                    self.notice = error;
                    true
                }
            },
            (Reply::Open(result), Scope::Open(session)) => match result {
                Ok(chat) => {
                    let selected = matches!(self.page, Page::Sessions)
                        && !self.chat.live
                        && self
                            .session_options()
                            .nth(self.row)
                            .map(|selected| selected.id.as_str())
                            == Some(session.as_str());
                    if selected {
                        self.chat = chat;
                        self.page = Page::Chat;
                        self.scrollback = 0;
                        true
                    } else {
                        false
                    }
                }
                Err(error) => {
                    self.notice = error;
                    true
                }
            },
            (Reply::Sent(result), Scope::Decide(id)) => match result {
                Ok(()) => {
                    if self.remove_ask(&id) {
                        self.notice = "Response sent.".into();
                    }
                    true
                }
                Err(error) => {
                    self.notice = error;
                    true
                }
            },
            (Reply::Sent(result), Scope::Inject(notice, restore)) => match result {
                Ok(()) => {
                    self.notice = notice.into();
                    true
                }
                Err(error) => {
                    self.notice = error;
                    if self.draft.is_empty() {
                        self.draft = restore;
                        self.typing = true;
                    }
                    true
                }
            },
            (Reply::Sent(result), Scope::Answer(id, restore)) => match result {
                Ok(()) => {
                    if self.remove_ask(&id) {
                        self.notice = "Response sent.".into();
                    }
                    true
                }
                Err(error) => {
                    self.restore_answer(&id, restore);
                    self.notice = error;
                    true
                }
            },
            (Reply::Stop(result), Scope::None) => match result {
                Ok(receipt) => {
                    self.chat.status = "Stopping".into();
                    match receipt.cleanup {
                        Some(cleanup) if cleanup.state == "failed" => self.notice = format!(
                            "Stop committed; resource cleanup failed: {}. Inspect Resources; cancelling a ticket needs an Admin.",
                            cleanup.error.unwrap_or_else(|| "unknown reason".into())
                        ),
                        _ => self.notice = "Stop requested.".into(),
                    }
                    true
                }
                Err(error) => {
                    self.notice = error;
                    true
                }
            },
            _ => false,
        }
    }

    fn remove_ask(&mut self, id: &str) -> bool {
        let Some(index) = self.asks.iter().position(|ask| match ask {
            Ask::Approval { id: known, .. } => known == id,
            Ask::Interaction { item, .. } => item.id == id,
        }) else {
            return false;
        };
        self.asks.remove(index);
        self.ask = self.ask.min(self.asks.len().saturating_sub(1));
        true
    }

    fn restore_answer(&mut self, id: &str, text: String) {
        let mut text = text;
        if let Some(Ask::Interaction { answers, .. }) = self
            .asks
            .iter_mut()
            .find(|ask| matches!(ask, Ask::Interaction { item, .. } if item.id == id))
        {
            answers.push(std::mem::take(&mut text));
        }
        if self.draft.is_empty() {
            self.draft = text;
            self.typing = true;
        }
    }

    fn filter_match(&self, text: &str) -> bool {
        self.filter.is_empty() || text.to_lowercase().contains(&self.filter.to_lowercase())
    }

    fn project_options(&self) -> impl Iterator<Item = (usize, &Project)> {
        self.projects
            .iter()
            .enumerate()
            .filter(|(_, project)| self.filter_match(&project.name))
    }

    fn session_options(&self) -> impl Iterator<Item = &Session> {
        self.sessions.iter().filter(|s| {
            Some(s.project.as_str()) == self.project_id()
                && (self.filter_match(&s.goal) || self.filter_match(&s.agent))
        })
    }

    fn clamp_row(&mut self) {
        let count = match self.page {
            Page::Board => self.column_cards(self.column).count(),
            Page::Projects => self.project_options().count(),
            Page::Sessions => self.session_options().count(),
            _ => return,
        };
        self.row = self.row.min(count.saturating_sub(1));
    }

    fn start_chat(&mut self, text: String) {
        let Some(project) = self.project_id().map(str::to_owned) else {
            self.notice = "Enroll a project on the controller first.".into();
            return;
        };
        let client = self.client.clone();
        let session = self.chat.id.clone();
        let profile = self.chat.profile.clone();
        self.chat.visit.push(Row::User(text.clone()));
        self.chat.live = true;
        self.chat.status = "Streaming".into();
        self.activity = Activity::default();
        self.scrollback = 0;
        let (tx, rx) = mpsc::channel(64);
        self.chat.stream = Some(rx);
        self.chat.job = Some(tokio::spawn(async move {
            let result = client
                .chat(&Chat {
                    project_id: &project,
                    input: &text,
                    session_id: session.as_deref(),
                    profile_id: profile.as_deref(),
                    record_session: true,
                    ..Default::default()
                })
                .await;
            match result {
                Ok(mut stream) => loop {
                    match stream.next().await {
                        Ok(Some(event)) => {
                            if tx.send(Ok(event)).await.is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            let _ = tx.send(Err(error)).await;
                            break;
                        }
                    }
                },
                Err(error) => {
                    let _ = tx.send(Err(error)).await;
                }
            }
        }));
    }

    pub(super) fn drain(&mut self) -> bool {
        let mut changed = self.updates.drain();
        changed |= self.drain_requests();
        if let Some(refresh) = &mut self.chat.spend_refresh {
            match refresh.try_recv() {
                Ok(spend) => {
                    self.chat.spend = spend;
                    self.chat.spend_refresh = None;
                    changed = true;
                }
                Err(oneshot::error::TryRecvError::Closed) => self.chat.spend_refresh = None,
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        while let Some(event) = self.chat.stream.as_mut().and_then(|rx| rx.try_recv().ok()) {
            changed = true;
            match event {
                Ok(ChatEvent::SessionStarted { session_id }) => self.chat.id = Some(session_id),
                Ok(ChatEvent::Thinking(text)) => match self.chat.visit.last_mut() {
                    Some(Row::Thinking(value)) => value.push_str(&text),
                    _ => self.chat.visit.push(Row::Thinking(text)),
                },
                Ok(ChatEvent::Delta(text)) => match self.chat.visit.last_mut() {
                    Some(Row::Reply(value)) => value.push_str(&text),
                    _ => self.chat.visit.push(Row::Reply(text)),
                },
                Ok(ChatEvent::ToolCall(tool)) => self.chat.visit.push(Row::Tool {
                    id: tool.id,
                    name: tool.name,
                    detail: tool.arguments.to_string(),
                    state: ToolState::Running,
                }),
                Ok(ChatEvent::ToolResult(result)) => {
                    if let Some(Row::Tool { state, .. }) = self
                        .chat
                        .visit
                        .iter_mut()
                        .rev()
                        .find(|row| matches!(row, Row::Tool { id, .. } if *id == result.id))
                    {
                        *state = if result.output.starts_with("error:") {
                            ToolState::Failed
                        } else {
                            ToolState::Done
                        };
                    }
                }
                Ok(ChatEvent::Approval(ask)) => {
                    self.asks.push(Ask::Approval {
                        id: ask.request_id,
                        name: ask.name,
                        arguments: ask.arguments,
                        resources: ask.resources,
                        remember_project: ask
                            .remember_options
                            .iter()
                            .any(|scope| scope == "project"),
                    });
                }
                Ok(ChatEvent::Interaction(item)) => self.add_interaction(item),
                Ok(ChatEvent::Other { event, data }) if event == "context" => {
                    self.chat.context = Some(data)
                }
                Ok(ChatEvent::Other { event, data }) if event == "run_model" => {
                    self.chat.model = data["model"].as_str().map(str::to_owned);
                }
                Ok(ChatEvent::Other { event, data }) if event == "injection_delivered" => {
                    let payload = &data["injection"];
                    let kind = payload["kind"].as_str().unwrap_or("message");
                    let text = payload["text"].as_str().unwrap_or_default();
                    if data["interrupted"] == true {
                        self.chat.visit.push(Row::Text("[Interrupted]".into()));
                    }
                    self.chat
                        .visit
                        .push(Row::Text(format!("[{kind} delivered] {text}")));
                }
                Ok(ChatEvent::Done(done)) => {
                    if let Some(id) = done.session_id {
                        self.chat.id = Some(id);
                    }
                    if done.model.is_some() {
                        self.chat.model = done.model;
                    }
                    if let Some(error) = done.error {
                        if self.chat.status == "Stopping" {
                            self.end_chat("Stopped".into());
                        } else {
                            self.end_chat(format!("Turn failed: {error}"));
                        }
                    } else {
                        if !done.text.is_empty()
                            && !self
                                .chat
                                .visit
                                .iter()
                                .rev()
                                .take_while(|r| !matches!(r, Row::User(_)))
                                .any(|r| matches!(r, Row::Reply(_)))
                        {
                            self.chat.visit.push(Row::Reply(done.text));
                        }
                        let status = if self.chat.status == "Stopping" {
                            "Stopped"
                        } else {
                            "Complete"
                        };
                        self.end_chat(status.into());
                    }
                }
                Ok(ChatEvent::Error(error)) => self.end_chat(format!("Turn failed: {error}")),
                Err(error) => self.end_chat(error.to_string()),
                _ => {}
            }
        }
        changed
    }

    fn add_interaction(&mut self, item: InteractionRequest) {
        if !self
            .asks
            .iter()
            .any(|ask| matches!(ask, Ask::Interaction { item: old, .. } if old.id == item.id))
        {
            self.asks.push(Ask::Interaction {
                item,
                answers: vec![],
            });
        }
    }

    fn end_chat(&mut self, status: String) {
        self.chat.status = status;
        self.chat.live = false;
        self.chat.stream = None;
        self.chat.job = None;
        self.confirm_stop = false;
        if let Some(id) = self.chat.id.clone() {
            let client = self.client.clone();
            let (send, receive) = oneshot::channel();
            self.chat.spend_refresh = Some(receive);
            tokio::spawn(async move {
                let _ = send.send(client.session_spend(&id).await.ok().flatten());
            });
        }
        for row in &mut self.chat.visit {
            if let Row::Tool {
                state: state @ ToolState::Running,
                ..
            } = row
            {
                *state = ToolState::NoResult;
            }
        }
    }

    fn submit(&mut self, steer: bool) {
        if !self.operator() {
            self.notice = "The operator role is required.".into();
            return;
        }
        let text = self.draft.trim().to_owned();
        if text.is_empty() {
            return;
        }
        if matches!(self.page, Page::Inbox) {
            let Some(Ask::Interaction { item, answers }) = self.asks.get_mut(self.ask) else {
                return;
            };
            let Some(questions) = item.payload["questions"]
                .as_array()
                .filter(|qs| !qs.is_empty())
            else {
                return;
            };
            answers.push(text.clone());
            let answer = (answers.len() == questions.len())
                .then(|| (item.id.clone(), json!({"answers": answers.clone()})));
            if let Some((id, data)) = answer {
                self.dispatch_answer(id, data, text);
                self.typing = false;
                self.draft.clear();
                return;
            }
        } else if self.chat.live {
            let Some(id) = self.chat.id.clone() else {
                self.notice = "Wait for the controller to start the session.".into();
                return;
            };
            let kind = if steer {
                Guidance::Steer
            } else {
                Guidance::Queue
            };
            let notice = if steer {
                "Steer requested."
            } else {
                "Message queued."
            };
            let client = self.client.clone();
            let guidance = text.clone();
            let rx = request(async move { client.guide(&id, kind, &guidance).await });
            self.in_flight.push(InFlight::Inject {
                notice,
                restore: text,
                rx,
            });
        } else if self.chat.status == "Read-only transcript" {
            self.notice = "Press n to open a new chat.".into();
            return;
        } else {
            self.start_chat(text);
        }
        self.typing = false;
        self.draft.clear();
    }

    /// Send one answer exactly once. A duplicate while the answer is pending
    /// is refused instead of retried.
    fn dispatch_answer(&mut self, id: String, data: Value, restore: String) {
        if self
            .in_flight
            .iter()
            .any(|request| matches!(request, InFlight::Answer { item: known, .. } if *known == id))
        {
            return;
        }
        let client = self.client.clone();
        let requested = id.clone();
        let rx = request(async move { client.answer_interaction(&requested, Some(&data)).await });
        self.in_flight.push(InFlight::Answer {
            item: id,
            restore,
            rx,
        });
    }

    fn stop(&mut self) {
        if !self.operator() || !self.chat.live {
            return;
        }
        if self.chat.id.is_none() {
            self.notice = "Wait for the controller to start the session.".into();
            return;
        }
        if self
            .in_flight
            .iter()
            .any(|request| matches!(request, InFlight::Stop { .. }))
        {
            self.notice = "Stop already requested.".into();
            return;
        }
        if !self.confirm_stop {
            self.confirm_stop = true;
            self.notice = "Press F4 again to stop this turn.".into();
            return;
        }
        self.confirm_stop = false;
        let (Some(session), Some(project)) =
            (self.chat.id.clone(), self.project_id().map(str::to_owned))
        else {
            return;
        };
        let client = self.client.clone();
        let rx = request(async move { client.stop(&session, &project).await });
        self.in_flight.push(InFlight::Stop { rx });
    }

    fn decide(&mut self, action: char) {
        if !self.operator() {
            return;
        }
        let Some(ask) = self.asks.get(self.ask) else {
            return;
        };
        enum Write {
            Decide(String, bool),
            Scope(String),
            Decline(String),
        }
        let write = match ask {
            Ask::Approval {
                id,
                name,
                remember_project,
                ..
            } => {
                if matches!(action, 'a' | 'A')
                    && harness::tool_permissions::requires_approval_preview(name)
                {
                    self.notice = "Review the exact change in Control Center > Permissions.".into();
                    return;
                }
                match action {
                    'a' | 'd' => Write::Decide(id.clone(), action == 'a'),
                    'A' if *remember_project => Write::Scope(id.clone()),
                    _ => return,
                }
            }
            Ask::Interaction { item, .. } if action == 'd' => Write::Decline(item.id.clone()),
            _ => return,
        };
        let id = match &write {
            Write::Decide(id, _) | Write::Scope(id) | Write::Decline(id) => id.clone(),
        };
        if self.in_flight.iter().any(|request| {
            matches!(request,
                InFlight::Decide { ask: known, .. } | InFlight::Answer { item: known, .. }
                    if *known == id)
        }) {
            return;
        }
        let client = self.client.clone();
        let rx = match write {
            Write::Decide(id, approve) => {
                request(async move { client.decide_approval(&id, approve).await })
            }
            Write::Scope(id) => request(async move {
                client
                    .approve_with_scope(&id, Some(ApprovalScope::Project))
                    .await
            }),
            Write::Decline(id) => {
                request(async move { client.answer_interaction(&id, None).await })
            }
        };
        self.in_flight.push(InFlight::Decide { ask: id, rx });
    }

    pub(super) async fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.forge_credentials = ForgeCredentials::default();
            self.quit = true;
            return;
        }
        match self.help {
            Help::Closed => {}
            Help::Keyboard => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('?') => self.help = Help::Closed,
                    KeyCode::Char('u') if key.kind == KeyEventKind::Press => {
                        self.help = Help::Updates;
                    }
                    _ => {}
                }
                return;
            }
            Help::Updates => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('?') => self.help = Help::Keyboard,
                    KeyCode::Char('u') if key.kind == KeyEventKind::Press => {
                        self.updates.start(&self.client, true);
                    }
                    _ => {}
                }
                return;
            }
        }
        if key.code != KeyCode::F(4) && self.confirm_stop {
            self.confirm_stop = false;
            self.notice.clear();
        }
        if self.typing {
            match key.code {
                KeyCode::Esc => {
                    self.typing = false;
                    self.draft.clear();
                }
                KeyCode::Enter | KeyCode::F(2) => self.submit(
                    key.code == KeyCode::F(2) || key.modifiers.contains(KeyModifiers::CONTROL),
                ),
                KeyCode::F(4) if matches!(self.page, Page::Chat) => self.stop(),
                KeyCode::Backspace => {
                    self.draft.pop();
                }
                KeyCode::Char(c) if !c.is_control() => self.draft.push(c),
                _ => {}
            }
            return;
        }
        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.searching = false;
                }
                KeyCode::Enter => self.searching = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c) if !c.is_control() => self.filter.push(c),
                _ => {}
            }
            self.row = 0;
            return;
        }
        if self.inspector.is_some() {
            if key.code == KeyCode::Esc {
                self.inspector = None;
            }
            return;
        }
        if self.forge_credential_key(key).await {
            return;
        }
        match key.code {
            KeyCode::Char('?') => self.help = Help::Keyboard,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('b') => {
                self.change(Page::Board);
                self.request_board();
            }
            KeyCode::Char('p') => self.change(Page::Projects),
            KeyCode::F(6) if key.kind == KeyEventKind::Press => self.open_forge_credentials().await,
            KeyCode::Char('s') => {
                self.change(Page::Sessions);
                self.request_sessions();
            }
            KeyCode::Char('c') => self.change(Page::Chat),
            KeyCode::Char('i') => {
                self.previous = self.page;
                self.change(Page::Inbox);
                self.ask = 0;
                if !self.chat.live {
                    self.request_asks();
                }
            }
            KeyCode::Esc if matches!(self.page, Page::Inbox) => self.change(self.previous),
            KeyCode::Esc if matches!(self.page, Page::ForgeCredentials) => {
                self.change(Page::Board);
            }
            KeyCode::Char('/') if matches!(self.page, Page::Sessions | Page::Projects) => {
                self.searching = true
            }
            KeyCode::Left if matches!(self.page, Page::Board) => {
                self.column = self.column.saturating_sub(1);
                self.row = 0;
            }
            KeyCode::Right if matches!(self.page, Page::Board) => {
                self.column = (self.column + 1).min(COLUMNS.len() - 1);
                self.row = 0;
            }
            KeyCode::Down | KeyCode::Up if matches!(self.page, Page::Inbox) => {
                self.ask = if key.code == KeyCode::Down {
                    (self.ask + 1).min(self.asks.len().saturating_sub(1))
                } else {
                    self.ask.saturating_sub(1)
                };
            }
            KeyCode::Down | KeyCode::Up => {
                self.row = if key.code == KeyCode::Down {
                    self.row + 1
                } else {
                    self.row.saturating_sub(1)
                };
                self.clamp_row();
            }
            KeyCode::PageUp if matches!(self.page, Page::Chat) => {
                self.scrollback = (self.scrollback + 8).min(self.chat.visit.len().saturating_mul(8))
            }
            KeyCode::PageDown if matches!(self.page, Page::Chat) => {
                self.scrollback = self.scrollback.saturating_sub(8)
            }
            KeyCode::End if matches!(self.page, Page::Chat) => self.scrollback = 0,
            KeyCode::Char('e') if matches!(self.page, Page::Chat) => {
                if self.operator() {
                    self.typing = true;
                } else {
                    self.notice = "The operator role is required.".into();
                }
            }
            KeyCode::Char('n') if matches!(self.page, Page::Chat) && !self.chat.live => {
                self.chat = ChatState::default()
            }
            KeyCode::Char('t') if matches!(self.page, Page::Chat) => self.thinking = !self.thinking,
            KeyCode::F(4) if matches!(self.page, Page::Chat) => self.stop(),
            KeyCode::Char(action @ ('a' | 'A' | 'd'))
                if matches!(self.page, Page::Inbox)
                    && key.kind == KeyEventKind::Press
                    && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                self.decide(action)
            }
            KeyCode::Enter => match self.page {
                Page::Board => self.request_inspect(),
                Page::Sessions => self.request_open_session(),
                Page::Projects => {
                    let selected = self.project_options().nth(self.row).map(|(index, _)| index);
                    if let Some(index) = selected {
                        if index == self.project {
                            self.change(Page::Board);
                        } else if self.chat.live {
                            self.notice =
                                "Finish or stop the current turn before switching project.".into();
                        } else {
                            self.project = index;
                            self.cards.clear();
                            self.asks.clear();
                            self.chat = ChatState::default();
                            self.change(Page::Board);
                            self.request_board();
                        }
                    }
                }
                Page::Inbox
                    if self.operator()
                        && matches!(self.asks.get(self.ask), Some(Ask::Interaction { item, .. }) if item.kind == "question") =>
                {
                    self.typing = true
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn change(&mut self, page: Page) {
        self.forge_credentials = ForgeCredentials::default();
        self.page = page;
        self.row = 0;
        self.filter.clear();
        self.searching = false;
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let d = self.display;
        let p = d.palette;
        frame.render_widget(Block::default().style(p.base()), area);
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .areas(area);
        self.draw_header(frame, header);
        self.draw_footer(frame, footer);
        match self.page {
            Page::Board => self.draw_board(frame, body),
            Page::Chat => self.draw_chat(frame, body),
            Page::Inbox => self.draw_inbox(frame, body),
            Page::ForgeCredentials => self.draw_forge_credentials(frame, body),
            Page::Projects | Page::Sessions => {
                let rows = if matches!(self.page, Page::Projects) {
                    self.project_options()
                        .map(|(_, project)| project.name.clone())
                        .collect::<Vec<_>>()
                } else {
                    self.session_options()
                        .map(|s| format!("[{:?}] {}{}{}", s.status, s.agent, d.dot(), s.goal))
                        .collect()
                };
                let title = if matches!(self.page, Page::Projects) {
                    "Projects"
                } else {
                    "Sessions"
                };
                let list = if rows.is_empty() {
                    vec![Line::from("No matching records.")]
                } else {
                    rows.iter()
                        .enumerate()
                        .skip(
                            self.row
                                .saturating_sub(body.height.saturating_sub(5) as usize),
                        )
                        .map(|(i, row)| self.selected(i == self.row, row))
                        .collect()
                };
                let mut lines = vec![
                    Line::from(d.inline(&format!("/ Search: {}", self.filter))),
                    Line::default(),
                ];
                lines.extend(list);
                frame.render_widget(Paragraph::new(lines).block(d.panel(title)), body);
            }
        }
        if let Some(inspector) = &self.inspector {
            self.overlay(
                frame,
                "Card inspector (Esc closes)",
                d.text(&inspector.summary.join("\n\n"))
                    .lines()
                    .map(|line| Line::from(line.to_owned()))
                    .collect(),
            );
        }
        match self.help {
            Help::Closed => {}
            Help::Keyboard => self.overlay(
                frame,
                "Keyboard help (Esc closes)",
                HELP.iter()
                    .filter(|&&(keys, _)| keys != "F6" || self.forge_admin())
                    .map(|&(keys, action)| {
                        Line::from(vec![
                            d.chip(keys, Tone::Accent),
                            Span::raw(format!("  {action}")),
                        ])
                    })
                    .collect(),
            ),
            Help::Updates => self.overlay(
                frame,
                "Updates (Esc returns to Help)",
                self.updates.lines(d),
            ),
        }
    }

    fn selected(&self, selected: bool, text: &str) -> Line<'static> {
        let text = self
            .display
            .inline(&format!("{} {text}", if selected { ">" } else { " " }));
        if selected {
            Line::styled(
                text,
                self.display
                    .palette
                    .ink(Tone::Accent)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Line::from(text)
        }
    }

    fn overlay(&self, frame: &mut Frame<'_>, title: &str, body: Vec<Line<'static>>) {
        let a = frame.area();
        let width = a.width.saturating_sub(4).min(85);
        let height = a.height.saturating_sub(2).min(20);
        let rect = Rect::new(
            a.x + (a.width - width) / 2,
            a.y + (a.height - height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(body)
                .style(self.display.palette.paint(Tone::Text, Tone::Surface))
                .block(self.display.panel(title))
                .wrap(Wrap { trim: false }),
            rect,
        );
    }

    fn draw_inbox(&self, frame: &mut Frame<'_>, area: Rect) {
        let d = self.display;
        let approval = self
            .asks
            .get(self.ask)
            .filter(|ask| matches!(ask, Ask::Approval { .. }));
        let (area, detail_area) = if approval.is_some() {
            let [list, detail] = Layout::vertical([
                Constraint::Length(
                    (self.asks.len().min(6) as u16 + 2).min((area.height / 2).max(3)),
                ),
                Constraint::Min(0),
            ])
            .areas(area);
            (list, detail)
        } else {
            (area, Rect::ZERO)
        };
        let mut lines = Vec::new();
        for (index, ask) in self
            .asks
            .iter()
            .enumerate()
            .skip(
                self.ask
                    .saturating_sub(usize::from(area.height.saturating_sub(3).min(3))),
            )
            .take(usize::from(area.height.saturating_sub(2).min(6)))
        {
            let title = match ask {
                Ask::Approval { name, .. } => format!("[Approval] {name}"),
                Ask::Interaction { item, .. } => format!(
                    "[{}] {}",
                    item.kind,
                    item.payload["questions"][0]["header"]
                        .as_str()
                        .or_else(|| item.payload["title"].as_str())
                        .or_else(|| item.payload["label"].as_str())
                        .unwrap_or("Operator request")
                ),
            };
            lines.push(self.selected(index == self.ask, &title));
        }
        if self.asks.is_empty() {
            lines.push(Line::from("No pending requests."));
        }
        if let Some(item) = self.asks.get(self.ask).filter(|_| approval.is_none()) {
            lines.push(Line::default());
            let detail = match item {
                Ask::Interaction { item, answers } if item.kind == "question" => {
                    let q = &item.payload["questions"][answers.len()];
                    let prompt = q["question"].as_str().unwrap_or("Question");
                    let options = q["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|o| o["label"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(
                        "{prompt}\n{options}\n{}",
                        if self.typing {
                            format!("> {}", self.draft)
                        } else {
                            format!("Enter Answer in your own words{}d Decline", d.dot())
                        }
                    )
                }
                _ => "Use the panel to respond to this request, or press d to decline.".into(),
            };
            if !self.operator() {
                lines.push(Line::from("The operator role is required to respond."));
            }
            lines.extend(
                d.text(&detail)
                    .split('\n')
                    .map(|line| Line::from(line.to_owned())),
            );
        }
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(d.panel("Inbox (Esc returns)")),
            area,
        );
        if let Some(approval) = approval {
            self.draw_approval(frame, detail_area, approval, true);
        }
    }
}

fn card_summary(status: &CardStatus, priority: i32, deps: usize) -> String {
    let label = COLUMNS
        .iter()
        .find(|(s, _, _)| s == status)
        .map(|(_, label, _)| *label)
        .unwrap_or("Unknown");
    format!("{label} · P{priority} · {deps} dependencies")
}

pub async fn run(client: Client, display: Display) -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::open(client, display).await?;
    let mut terminal = ratatui::try_init()?;
    let mut bracketed_paste = false;
    let result = async {
        if app.display.mouse {
            execute!(terminal.backend_mut(), EnableMouseCapture)?;
        }
        let mut dirty = true;
        while !app.quit {
            dirty |= app.drain();
            let area = terminal.size()?;
            dirty |= app.tick(Instant::now(), area.width, area.height);
            if dirty {
                terminal.draw(|frame| app.draw(frame))?;
                dirty = false;
            }
            if event::poll(Duration::from_millis(40))? {
                match event::read()? {
                    Event::Key(key) => {
                        app.key(key).await;
                        let entering_token = app.forge_credentials.entering_token();
                        if entering_token != bracketed_paste {
                            if entering_token {
                                bracketed_paste = true;
                                execute!(terminal.backend_mut(), EnableBracketedPaste)?;
                            } else {
                                execute!(terminal.backend_mut(), DisableBracketedPaste)?;
                                bracketed_paste = false;
                            }
                        }
                        dirty = true;
                    }
                    Event::Paste(pasted) if bracketed_paste => {
                        app.forge_credentials.paste_token(&pasted);
                        dirty = true;
                    }
                    Event::Mouse(mouse)
                        if matches!(
                            mouse.kind,
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        ) =>
                    {
                        let up = mouse.kind == MouseEventKind::ScrollUp;
                        let key = if matches!(app.page, Page::Chat) {
                            if up {
                                KeyCode::PageUp
                            } else {
                                KeyCode::PageDown
                            }
                        } else if up {
                            KeyCode::Up
                        } else {
                            KeyCode::Down
                        };
                        if !app.typing && !app.searching {
                            app.key(KeyEvent::new(key, KeyModifiers::NONE)).await;
                            dirty = true;
                        }
                    }
                    Event::Resize(..) => dirty = true,
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        Ok::<(), std::io::Error>(())
    }
    .await;
    if let Some(job) = app.chat.job {
        job.abort();
    }
    if bracketed_paste {
        let _ = execute!(terminal.backend_mut(), DisableBracketedPaste);
    }
    if display.mouse {
        let _ = execute!(terminal.backend_mut(), DisableMouseCapture);
    }
    let restored = ratatui::try_restore();
    result?;
    restored?;
    Ok(())
}
