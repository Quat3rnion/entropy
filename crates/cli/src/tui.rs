use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use entropy_client::{
    Access, Card, CardStatus, Chat, ChatEvent, Client, Guidance, InteractionRequest, Project, Role,
    Session,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Theme {
    Night,
    Day,
}

#[derive(Clone, Copy)]
pub enum ColorMode {
    None,
    Ansi16,
    Rgb,
}

impl ColorMode {
    pub fn detect(no_color: bool, ansi16: bool) -> Self {
        if no_color
            || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
            || std::env::var("TERM").as_deref() == Ok("dumb")
        {
            Self::None
        } else if !ansi16
            && matches!(
                std::env::var("COLORTERM").as_deref(),
                Ok("truecolor" | "24bit")
            )
        {
            Self::Rgb
        } else {
            Self::Ansi16
        }
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Text,
    Muted,
    Accent,
    Ok,
    Warn,
    Bad,
    Info,
    Review,
}

#[derive(Clone, Copy)]
struct Palette(Theme, ColorMode);

impl Palette {
    fn color(self, night: u32, day: u32, ansi_night: Color, ansi_day: Color) -> Color {
        let day_theme = matches!(self.0, Theme::Day);
        match self.1 {
            ColorMode::None => Color::Reset,
            ColorMode::Ansi16 => {
                if day_theme {
                    ansi_day
                } else {
                    ansi_night
                }
            }
            ColorMode::Rgb => {
                let c = if day_theme { day } else { night };
                Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
            }
        }
    }
    fn ink(self, tone: Tone) -> Style {
        use Color::*;
        let color = match tone {
            Tone::Text => self.color(0xece8f5, 0x1b1430, White, Black),
            Tone::Muted => self.color(0xa79dbd, 0x5b5070, Gray, DarkGray),
            Tone::Accent => self.color(0xb69cff, 0x5b2bb5, LightMagenta, Magenta),
            Tone::Ok => self.color(0x3ddc97, 0x0f7a4f, LightGreen, Green),
            Tone::Warn => self.color(0xf5b544, 0xa35f00, LightYellow, Red),
            Tone::Bad => self.color(0xff6b7a, 0xc2283b, LightRed, Red),
            Tone::Info => self.color(0x6cb8f5, 0x1f74bd, LightBlue, Blue),
            Tone::Review => self.color(0xe8a6f2, 0x8a2f9a, LightMagenta, Magenta),
        };
        Style::default().fg(color)
    }
    fn base(self) -> Style {
        self.ink(Tone::Text)
            .bg(self.color(0x0d0a14, 0xf6f4fb, Color::Black, Color::White))
    }
}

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
}

enum Row {
    Text(String),
    Reply(String),
    Thinking(String),
    Tool {
        id: String,
        name: String,
        detail: String,
        state: &'static str,
    },
}

enum Ask {
    Approval {
        id: String,
        name: String,
        arguments: Value,
        resources: Vec<Value>,
    },
    Interaction {
        item: InteractionRequest,
        answers: Vec<String>,
    },
}

struct ChatState {
    id: Option<String>,
    profile: Option<String>,
    live: bool,
    status: String,
    visit: Vec<Row>,
    context: Option<Value>,
    stream: Option<mpsc::Receiver<Result<ChatEvent, entropy_client::Error>>>,
    job: Option<tokio::task::JoinHandle<()>>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            id: None,
            profile: None,
            live: false,
            status: "Idle".into(),
            visit: vec![],
            context: None,
            stream: None,
            job: None,
        }
    }
}

pub(super) struct App {
    client: Client,
    access: Access,
    palette: Palette,
    page: Page,
    previous: Page,
    projects: Vec<Project>,
    project: usize,
    cards: Vec<Card>,
    column: usize,
    row: usize,
    inspector: Option<Vec<String>>,
    sessions: Vec<Session>,
    filter: String,
    searching: bool,
    chat: ChatState,
    asks: Vec<Ask>,
    ask: usize,
    typing: bool,
    draft: String,
    help: bool,
    thinking: bool,
    confirm_stop: bool,
    notice: String,
    quit: bool,
    scrollback: usize,
}

impl App {
    pub(super) async fn connect(
        client: Client,
        theme: Theme,
        colors: ColorMode,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let access = client.access().await?;
        if access.required && access.principal.is_none() {
            return Err("Sign in with ENTROPY_TOKEN or ENTROPY_SESSION_COOKIE.".into());
        }
        let mut app = Self {
            projects: client.projects().await?,
            client,
            access,
            palette: Palette(theme, colors),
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
            help: false,
            thinking: false,
            confirm_stop: false,
            notice: String::new(),
            quit: false,
            scrollback: 0,
        };
        app.load_board().await;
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

    async fn inspect(&mut self) {
        let Some(id) = self
            .column_cards(self.column)
            .nth(self.row)
            .map(|card| card.id.clone())
        else {
            return;
        };
        match self.client.card(&id).await {
            Ok(card) => {
                let checks = match self.client.checks(&id).await {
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
                self.inspector = Some(vec![
                    card.title,
                    card_summary(&card.status, card.priority, card.dependencies.len()),
                    checks,
                    card.body,
                ]);
            }
            Err(error) => self.notice = error.to_string(),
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

    async fn load_sessions(&mut self) {
        match self.client.sessions().await {
            Ok(sessions) => self.sessions = sessions.into_iter().rev().collect(),
            Err(error) => self.notice = error.to_string(),
        }
        self.clamp_row();
    }

    async fn open_session(&mut self) {
        if self.chat.live {
            self.notice = "Finish or stop the current turn before opening another session.".into();
            return;
        }
        let Some(session) = self.session_options().nth(self.row) else {
            return;
        };
        let id = session.id.clone();
        let profile = session.profile_id.clone();
        let can_continue = session.card_id.is_none()
            && !matches!(
                session.status,
                entropy_client::SessionStatus::Running | entropy_client::SessionStatus::Unknown
            );
        match self.client.transcript(&id).await {
            Ok(entries) => {
                self.chat = ChatState {
                    id: can_continue.then_some(id),
                    profile: Some(profile),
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
                            "thinking" => Row::Thinking(e.text),
                            "tool" => {
                                let data: Value =
                                    serde_json::from_str(&e.text).unwrap_or(Value::Null);
                                Row::Tool {
                                    id: String::new(),
                                    name: data["name"].as_str().unwrap_or("Tool").into(),
                                    detail: data
                                        .get("arguments")
                                        .map(Value::to_string)
                                        .unwrap_or_default(),
                                    state: "recorded",
                                }
                            }
                            _ => Row::Text(format!("{}: {}", e.role, e.text)),
                        })
                        .collect(),
                    ..Default::default()
                };
                self.page = Page::Chat;
                self.scrollback = 0;
            }
            Err(error) => self.notice = error.to_string(),
        }
    }

    fn start_chat(&mut self, text: String) {
        let Some(project) = self.project_id().map(str::to_owned) else {
            self.notice = "Enroll a project on the controller first.".into();
            return;
        };
        let client = self.client.clone();
        let session = self.chat.id.clone();
        let profile = self.chat.profile.clone();
        self.chat.visit.push(Row::Text(format!("You: {text}")));
        self.chat.live = true;
        self.chat.status = "Streaming".into();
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

    pub(super) fn drain(&mut self) {
        while let Some(event) = self.chat.stream.as_mut().and_then(|rx| rx.try_recv().ok()) {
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
                    state: "running",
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
                            "error"
                        } else {
                            "done"
                        };
                    }
                }
                Ok(ChatEvent::Approval(ask)) => {
                    self.asks.push(Ask::Approval {
                        id: ask.request_id,
                        name: ask.name,
                        arguments: ask.arguments,
                        resources: ask.resources,
                    });
                }
                Ok(ChatEvent::Interaction(item)) => self.add_interaction(item),
                Ok(ChatEvent::Other { event, data }) if event == "context" => {
                    self.chat.context = Some(data)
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
                                .take_while(
                                    |r| !matches!(r, Row::Text(s) if s.starts_with("You: ")),
                                )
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
    }

    async fn submit(&mut self, steer: bool) {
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
            answers.push(text);
            if answers.len() == questions.len() {
                let data = json!({"answers":answers});
                match self.client.answer_interaction(&item.id, Some(&data)).await {
                    Ok(()) => self.resolved(),
                    Err(error) => {
                        answers.pop();
                        self.notice = error.to_string();
                        return;
                    }
                }
            }
        } else if self.chat.live {
            let Some(id) = self.chat.id.as_deref() else {
                self.notice = "Wait for the controller to start the session.".into();
                return;
            };
            let kind = if steer {
                Guidance::Steer
            } else {
                Guidance::Queue
            };
            match self.client.guide(id, kind, &text).await {
                Ok(()) => {
                    self.notice = if steer {
                        "Steer requested."
                    } else {
                        "Message queued."
                    }
                    .into()
                }
                Err(error) => {
                    self.notice = error.to_string();
                    return;
                }
            }
        } else if self.chat.status == "Read-only transcript" {
            self.notice = "Press n to open a new chat.".into();
            return;
        } else {
            self.start_chat(text);
        }
        self.typing = false;
        self.draft.clear();
    }

    async fn stop(&mut self) {
        if !self.operator() || !self.chat.live {
            return;
        }
        if self.chat.id.is_none() {
            self.notice = "Wait for the controller to start the session.".into();
            return;
        }
        if !self.confirm_stop {
            self.confirm_stop = true;
            self.notice = "Press F4 again to stop this turn.".into();
            return;
        }
        self.confirm_stop = false;
        let (Some(session), Some(project)) = (self.chat.id.as_deref(), self.project_id()) else {
            return;
        };
        match self.client.stop(session, project).await {
            Ok(()) => {
                self.chat.status = "Stopping".into();
                self.notice = "Stop requested.".into();
            }
            Err(error) => self.notice = error.to_string(),
        }
    }

    fn resolved(&mut self) {
        self.asks.remove(self.ask);
        self.ask = self.ask.min(self.asks.len().saturating_sub(1));
        self.notice = "Response sent.".into();
    }

    async fn decide(&mut self, approve: bool) {
        if !self.operator() {
            return;
        }
        let result = match self.asks.get(self.ask) {
            Some(Ask::Approval { id, .. }) => self.client.decide_approval(id, approve).await,
            Some(Ask::Interaction { item, .. }) if !approve => {
                self.client.answer_interaction(&item.id, None).await
            }
            _ => return,
        };
        match result {
            Ok(()) => self.resolved(),
            Err(error) => self.notice = error.to_string(),
        }
    }

    pub(super) async fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if self.help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
                self.help = false;
            }
            return;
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
                KeyCode::Enter | KeyCode::F(2) => {
                    self.submit(
                        key.code == KeyCode::F(2) || key.modifiers.contains(KeyModifiers::CONTROL),
                    )
                    .await
                }
                KeyCode::F(4) if matches!(self.page, Page::Chat) => self.stop().await,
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
        match key.code {
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('b') => {
                self.change(Page::Board);
                self.load_board().await;
            }
            KeyCode::Char('p') => self.change(Page::Projects),
            KeyCode::Char('s') => {
                self.change(Page::Sessions);
                self.load_sessions().await;
            }
            KeyCode::Char('c') => self.change(Page::Chat),
            KeyCode::Char('i') => {
                self.previous = self.page;
                self.change(Page::Inbox);
                self.ask = 0;
                if !self.chat.live {
                    match self.client.pending_interactions().await {
                        Ok(items) => {
                            for pending in items {
                                if self.project_id() == Some(&pending.project_id) {
                                    self.add_interaction(pending.request);
                                }
                            }
                        }
                        Err(error) => self.notice = error.to_string(),
                    }
                }
            }
            KeyCode::Esc if matches!(self.page, Page::Inbox) => self.change(self.previous),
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
            KeyCode::F(4) if matches!(self.page, Page::Chat) => self.stop().await,
            KeyCode::Char('a' | 'd') if matches!(self.page, Page::Inbox) => {
                self.decide(key.code == KeyCode::Char('a')).await
            }
            KeyCode::Enter => match self.page {
                Page::Board => self.inspect().await,
                Page::Sessions => self.open_session().await,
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
                            self.load_board().await;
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
        self.page = page;
        self.row = 0;
        self.filter.clear();
        self.searching = false;
    }

    pub(super) fn draw(&self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let p = self.palette;
        frame.render_widget(Block::default().style(p.base()), area);
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .areas(area);
        let project = self
            .projects
            .get(self.project)
            .map(|p| p.name.as_str())
            .unwrap_or("No project");
        let role = match &self.access.principal {
            Some(principal) => format!("{} · {:?}", principal.name, principal.role),
            None => "Sign-in off".into(),
        };
        frame.render_widget(
            Paragraph::new(safe(&format!(" Entropy  |  {project}  |  {role}")))
                .style(p.ink(Tone::Accent)),
            header,
        );
        let nav = format!(
            " b Board  p Projects  c Chat  s Sessions  i Inbox ({})  ? Help  q Quit",
            self.asks.len()
        );
        frame.render_widget(
            Paragraph::new(vec![Line::from(nav), Line::from(safe(&self.notice))])
                .style(p.ink(Tone::Muted)),
            footer,
        );
        match self.page {
            Page::Board => self.draw_board(frame, body),
            Page::Chat => self.draw_chat(frame, body),
            Page::Inbox => self.draw_inbox(frame, body),
            Page::Projects | Page::Sessions => {
                let rows = if matches!(self.page, Page::Projects) {
                    self.project_options()
                        .map(|(_, project)| project.name.clone())
                        .collect::<Vec<_>>()
                } else {
                    self.session_options()
                        .map(|s| format!("[{:?}] {} · {}", s.status, s.agent, s.goal))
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
                    Line::from(safe(&format!("/ Search: {}", self.filter))),
                    Line::default(),
                ];
                lines.extend(list);
                frame.render_widget(Paragraph::new(lines).block(panel(title, p)), body);
            }
        }
        if let Some(summary) = &self.inspector {
            self.overlay(frame, "Card inspector · Esc closes", &summary.join("\n\n"));
        }
        if self.help {
            self.overlay(
                frame,
                "Keyboard help",
                "b / p / c / s / i   Board / Projects / Chat / Sessions / Inbox\n\
                 Arrows / Enter      Select / Open\n\
                 /                   Search projects and sessions\n\
                 e / Enter           Edit / Send (Queue while streaming)\n\
                 F2 / Ctrl+Enter     Steer while streaming\n\
                 F4 twice            Stop the current turn\n\
                 t / n               Think disclosure / New chat\n\
                 PgUp / PgDn / End   Scroll chat / Follow latest\n\
                 a / d / Enter       Approve / Deny or decline / Answer\n\
                 Esc / ? / q         Close / Help / Quit",
            );
        }
    }

    fn selected(&self, selected: bool, text: &str) -> Line<'static> {
        let text = safe(&format!("{} {text}", if selected { ">" } else { " " }));
        if selected {
            Line::styled(
                text,
                self.palette.ink(Tone::Accent).add_modifier(Modifier::BOLD),
            )
        } else {
            Line::from(text)
        }
    }

    fn overlay(&self, frame: &mut Frame<'_>, title: &str, body: &str) {
        let a = frame.area();
        let width = a.width.saturating_sub(4).min(85);
        let height = a.height.saturating_sub(2).min(20);
        let rect = Rect::new(
            (a.width - width) / 2,
            (a.height - height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(safe(body))
                .style(self.palette.base())
                .block(panel(title, self.palette))
                .wrap(Wrap { trim: false }),
            rect,
        );
    }

    fn draw_board(&self, frame: &mut Frame<'_>, area: Rect) {
        if self.projects.is_empty() {
            frame.render_widget(
                Paragraph::new("No projects. Enroll one on the controller.")
                    .block(panel("Board", self.palette)),
                area,
            );
            return;
        }
        let columns = (area.width / 23).clamp(1, 5) as usize;
        let start = self
            .column
            .saturating_sub(columns / 2)
            .min(COLUMNS.len() - columns);
        let layout = Layout::horizontal((0..columns).map(|_| Constraint::Ratio(1, columns as u32)))
            .split(area);
        for (offset, rect) in layout.iter().enumerate() {
            let column = start + offset;
            let (_, name, tone) = COLUMNS[column];
            let rows: Vec<_> = self.column_cards(column).collect();
            let first = if self.column == column {
                self.row
                    .saturating_sub(rect.height.saturating_sub(3) as usize)
            } else {
                0
            };
            let title = format!(" {name} ({}) ", rows.len());
            let lines = if rows.is_empty() {
                vec![Line::styled(" No cards", self.palette.ink(Tone::Muted))]
            } else {
                rows.iter()
                    .enumerate()
                    .skip(first)
                    .map(|(index, card)| {
                        self.selected(
                            column == self.column && index == self.row,
                            &format!("[P{}] {}", card.priority, card.title),
                        )
                    })
                    .collect()
            };
            let block = Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(self.palette.ink(if column == self.column {
                    Tone::Accent
                } else {
                    Tone::Muted
                }))
                .title_style(self.palette.ink(tone).add_modifier(Modifier::BOLD));
            frame.render_widget(Paragraph::new(lines).block(block), *rect);
        }
    }

    fn draw_chat(&self, frame: &mut Frame<'_>, area: Rect) {
        let [transcript, composer] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(4)]).areas(area);
        let (meter, tone) = context_meter(self.chat.context.as_ref());
        let mut lines = Vec::new();
        for row in &self.chat.visit {
            let (body, tone) = match row {
                Row::Text(text) => (text.clone(), Tone::Text),
                Row::Reply(text) => (format!("Assistant: {text}"), Tone::Info),
                Row::Thinking(text) if self.thinking => (format!("Thinking: {text}"), Tone::Muted),
                Row::Thinking(_) => ("Thinking (collapsed)".into(), Tone::Muted),
                Row::Tool {
                    name,
                    detail,
                    state,
                    ..
                } => (
                    format!("[{state}] {name} {detail}"),
                    match *state {
                        "done" => Tone::Ok,
                        "error" => Tone::Bad,
                        _ => Tone::Info,
                    },
                ),
            };
            lines.extend(
                safe(&body)
                    .split('\n')
                    .map(|line| Line::styled(line.to_owned(), self.palette.ink(tone))),
            );
        }
        let content_width = transcript.width.saturating_sub(2);
        let height = transcript.height.saturating_sub(2) as usize;
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let wrapped_rows = paragraph.line_count(content_width);
        let offset = wrapped_rows
            .saturating_sub(height)
            .saturating_sub(self.scrollback);
        let title = format!("Chat · {}", safe(&self.chat.status));
        frame.render_widget(
            paragraph
                .scroll((offset.min(u16::MAX as usize) as u16, 0))
                .block(panel(&title, self.palette)),
            transcript,
        );
        let prompt = if self.typing {
            format!("> {}", self.draft)
        } else if !self.operator() {
            "Read-only · operator role required".into()
        } else if self.chat.live {
            "e Edit · Enter Queue · F2 Steer · F4 Stop".into()
        } else {
            "e Edit · Enter Send · n New chat".into()
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(safe(&prompt)),
                Line::from(Span::styled(meter, self.palette.ink(tone))),
            ])
            .block(panel("Message", self.palette)),
            composer,
        );
    }

    fn draw_inbox(&self, frame: &mut Frame<'_>, area: Rect) {
        let mut lines = Vec::new();
        for (index, ask) in self
            .asks
            .iter()
            .enumerate()
            .skip(self.ask.saturating_sub(3))
            .take(6)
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
        if let Some(item) = self.asks.get(self.ask) {
            lines.push(Line::default());
            let detail = match item {
                Ask::Approval {
                    name,
                    arguments,
                    resources,
                    ..
                } => {
                    let resources = if resources.is_empty() {
                        String::new()
                    } else {
                        format!("\nResources: {}", json!(resources))
                    };
                    format!("a Approve once · d Deny\n{name}: {arguments}{resources}")
                }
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
                            "Enter Answer in your own words · d Decline".into()
                        }
                    )
                }
                _ => "Use the panel to respond to this request, or press d to decline.".into(),
            };
            if !self.operator() {
                lines.push(Line::from("The operator role is required to respond."));
            }
            lines.extend(
                safe(&detail)
                    .split('\n')
                    .map(|line| Line::from(line.to_owned())),
            );
        }
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(panel("Inbox · Esc returns", self.palette)),
            area,
        );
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

fn panel(title: &str, palette: Palette) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} "))
        .border_style(palette.ink(Tone::Muted))
}

fn safe(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect()
}

fn context_meter(context: Option<&Value>) -> (String, Tone) {
    let Some(context) = context else {
        return ("Context: not measured".into(), Tone::Muted);
    };
    let Some(tokens) = context["tokens"].as_u64() else {
        return ("Context: not measured".into(), Tone::Muted);
    };
    let prefix = if context["estimated"] == true {
        "~"
    } else {
        ""
    };
    if let Some(window) = context["window"].as_u64().filter(|n| *n > 0) {
        let percent = tokens.saturating_mul(100) / window;
        let filled = (percent / 10).min(10) as usize;
        let bar = format!("{}{}", "#".repeat(filled), "-".repeat(10 - filled));
        (
            format!("Context [{bar}] {prefix}{tokens} / {window} · {percent}%"),
            if percent >= 90 {
                Tone::Bad
            } else if percent >= 75 {
                Tone::Warn
            } else {
                Tone::Muted
            },
        )
    } else {
        (
            format!("Context: {prefix}{tokens} tokens (limit unknown)"),
            Tone::Muted,
        )
    }
}

pub async fn run(
    client: Client,
    theme: Theme,
    colors: ColorMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::connect(client, theme, colors).await?;
    let mut terminal = ratatui::try_init()?;
    let result = async {
        while !app.quit {
            app.drain();
            terminal.draw(|frame| app.draw(frame))?;
            if event::poll(Duration::from_millis(40))? {
                if let Event::Key(key) = event::read()? {
                    app.key(key).await;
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
    let restored = ratatui::try_restore();
    result?;
    restored?;
    Ok(())
}
