use super::{display::fit, App, Ask, Display, Help, Page, Row, Tone, ToolState, COLUMNS};
use ratatui::{
    layout::{Constraint, Layout, Margin, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Borders, Paragraph, Wrap},
    Frame,
};
use serde_json::Value;
use std::time::{Duration, Instant};

pub(super) const HELP: &[(&str, &str)] = &[
    (
        "b / p / c / s / i",
        "Board / Projects / Chat / Sessions / Inbox",
    ),
    ("Arrows / Enter", "Select / Open"),
    ("/", "Search projects and sessions"),
    ("e / Enter", "Edit / Send (Queue while streaming)"),
    ("F2 / Ctrl+Enter", "Steer while streaming"),
    ("F4 twice", "Stop the current turn"),
    ("t / n", "Show or hide thinking / New chat"),
    ("PgUp / PgDn / End", "Scroll chat / Follow latest"),
    (
        "a / A / d / Enter",
        "Approve once / Project if offered / Deny / Answer",
    ),
    ("Mouse wheel", "Scroll chat or move selection"),
    ("Esc / ? / q", "Close / Help / Quit"),
    ("u", "Show update status"),
    ("F6", "Admin: Forge token"),
];

#[derive(Default)]
pub(super) struct Activity {
    frame: usize,
    last: Option<Instant>,
}

const FRAMES: [(&str, &str, &str); 4] = [
    ("⠋", "◐", "-"),
    ("⠙", "◓", "\\"),
    ("⠹", "◑", "|"),
    ("⠸", "◒", "/"),
];

impl Activity {
    fn step(&mut self, visible: bool, now: Instant) -> bool {
        match (visible, self.last) {
            (false, _) => {
                self.last = None;
                false
            }
            (true, None) => {
                self.last = Some(now);
                false
            }
            (true, Some(last)) if now.duration_since(last) >= Duration::from_millis(300) => {
                self.last = Some(now);
                self.frame = (self.frame + 1) % FRAMES.len();
                true
            }
            _ => false,
        }
    }
}

impl App {
    pub(super) fn tick(&mut self, now: Instant, width: u16, height: u16) -> bool {
        let visible = self.display.motion
            && matches!(self.page, Page::Chat)
            && matches!(self.help, Help::Closed)
            && self.inspector.is_none()
            && self.activity_label().is_some()
            && width >= 18
            && height >= if self.display.workshop() { 10 } else { 9 };
        self.activity.step(visible, now)
    }

    fn activity_label(&self) -> Option<&'static str> {
        if !self.chat.live || self.chat.status == "Stopping" || self.pending_approval().is_some() {
            None
        } else if matches!(self.chat.visit.last(), Some(Row::Reply(_))) {
            Some("streaming...")
        } else {
            Some("thinking...")
        }
    }

    pub(super) fn draw_header(&self, frame: &mut Frame<'_>, area: Rect) {
        let d = self.display;
        let p = d.palette;
        let narrow = area.width < 80;
        let project = self
            .projects
            .get(self.project)
            .map_or("No project", |project| project.name.as_str());
        let ellipsis = d.choose("…", "…", "~");
        let project = d.inline(project);
        let project = fit(&project, if narrow { 12 } else { 26 }, ellipsis);
        let session = self.chat.id.as_deref().map(|id| d.inline(id));
        let session = session
            .as_deref()
            .unwrap_or(if narrow { "New chat" } else { "New session" });
        let session = fit(session, if narrow { 8 } else { 17 }, ellipsis);
        let status = if self.chat.live && self.pending_approval().is_some() {
            "Approval".into()
        } else {
            d.inline(&self.chat.status)
        };
        let status = fit(&status, if narrow { 11 } else { 24 }, ellipsis);
        let model = self.chat.model.as_deref().unwrap_or("Model unknown");
        let tone = if self.chat.status == "Complete" {
            Tone::Ok
        } else if self.chat.status == "Stopping" || self.pending_approval().is_some() {
            Tone::Warn
        } else if self.chat.live {
            Tone::Info
        } else if self.chat.status.starts_with("Turn failed:") {
            Tone::Bad
        } else {
            Tone::Text
        };
        let mut segments = vec![
            ("Entropy", Tone::OnAccent, Tone::Accent),
            (project.as_ref(), Tone::Text, Tone::Raised),
            (session.as_ref(), Tone::Text, Tone::Surface),
            (status.as_ref(), tone, Tone::Raised),
        ];
        let spend = self
            .inspector
            .as_ref()
            .map_or(self.chat.spend, |card| card.spend)
            .map(|spend| {
                let usd = spend.known_usd;
                let price = if usd > 0.0 && usd < 0.000001 {
                    format!("{usd:.2e}")
                } else if usd > 0.0 && usd < 0.01 {
                    format!("{usd:.6}").trim_end_matches('0').to_owned()
                } else {
                    format!("{usd:.2}")
                };
                format!("${price} ({} unpriced)", spend.unpriced_calls)
            });
        let mut spend_below = false;
        if let Some(spend) = &spend {
            segments.push((spend.as_str(), Tone::Text, Tone::Surface));
            if d.segments(&segments, u16::MAX).width() > usize::from(area.width) {
                segments.pop();
                spend_below = true;
            }
        }
        segments.push((
            model,
            Tone::Text,
            if spend.is_some() && !spend_below {
                Tone::Raised
            } else {
                Tone::Surface
            },
        ));
        let role = match &self.access.principal {
            Some(principal) => format!("{} ({:?})", d.inline(&principal.name), principal.role),
            None => "Sign-in off".into(),
        };
        let profile = d.inline(self.chat.profile.as_deref().unwrap_or("not reported"));
        let meta = format!(" Controller: {role}{}Profile: {profile}", d.dot());
        let mut meta_line = Line::default();
        if let Some(spend) = spend.as_deref().filter(|_| spend_below) {
            meta_line = d.segments(&[(spend, Tone::Text, Tone::Surface)], area.width);
        }
        meta_line.spans.push(Span::styled(meta, p.ink(Tone::Muted)));
        frame.render_widget(
            Paragraph::new(vec![d.segments(&segments, area.width), meta_line]),
            area,
        );
    }

    pub(super) fn draw_footer(&self, frame: &mut Frame<'_>, area: Rect) {
        let d = self.display;
        let inbox = format!("Inbox ({})", self.asks.len());
        let wide = [
            ("b", "Board"),
            ("p", "Projects"),
            ("c", "Chat"),
            ("s", "Sessions"),
            ("i", inbox.as_str()),
            ("?", "Help"),
            ("q", "Quit"),
        ];
        let narrow = [wide[0], wide[2], wide[4], wide[5], wide[6]];
        let hints: &[(&str, &str)] = if area.width < 78 { &narrow } else { &wide };
        let mut line = Line::default();
        for &(key, label) in hints {
            line.spans
                .extend([d.chip(key, Tone::Accent), Span::raw(format!(" {label} "))]);
        }
        if d.workshop() {
            line = line.style(d.palette.paint(Tone::Text, Tone::Surface));
        }
        let second_line = if self.notice.is_empty() && self.forge_admin() {
            Line::from(vec![
                d.chip("F6", Tone::Accent),
                Span::raw(" Admin: Forge token"),
            ])
        } else {
            Line::styled(d.inline(&self.notice), d.palette.ink(Tone::Warn))
        };
        frame.render_widget(Paragraph::new(vec![line, second_line]), area);
    }

    pub(super) fn draw_board(&self, frame: &mut Frame<'_>, area: Rect) {
        let d = self.display;
        let p = d.palette;
        let [banner, area] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
        let mark = d.choose("\u{f0493}", "◇", "*");
        let heading = if d.workshop() {
            format!(" {mark} ENTROPY WORKSHOP  /  Project board")
        } else {
            " Project board / Field Console".into()
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(heading, p.ink(Tone::Text).add_modifier(Modifier::BOLD)),
                Line::from(" Left/Right Column  Up/Down Card  Enter Inspect"),
            ]),
            banner,
        );
        if self.projects.is_empty() {
            frame.render_widget(
                Paragraph::new("No projects. Enroll one on the controller.")
                    .block(d.panel("Board")),
                area,
            );
            return;
        }
        const MIN_COLUMN_WIDTH: u16 = 34;
        let columns = (area.width.saturating_add(1) / (MIN_COLUMN_WIDTH + 1))
            .clamp(1, COLUMNS.len() as u16) as usize;
        let start = self
            .column
            .saturating_sub(columns / 2)
            .min(COLUMNS.len() - columns);
        let layout = Layout::horizontal((0..columns).map(|_| Constraint::Ratio(1, columns as u32)))
            .spacing(1)
            .split(area);
        for (offset, &rect) in layout.iter().enumerate() {
            let column = start + offset;
            let (_, name, tone) = COLUMNS[column];
            let rows: Vec<_> = self.column_cards(column).collect();
            let current = column == self.column;
            let title = format!("{}{name} ({})", if current { "> " } else { "" }, rows.len());
            let block = d
                .block(
                    &title,
                    d.borders(),
                    if d.workshop() { tone } else { Tone::Line },
                )
                .title_style(p.ink(tone).add_modifier(Modifier::BOLD));
            let mut column_area = block.inner(rect);
            if d.workshop() {
                column_area = column_area.inner(Margin::new(1, 0));
            }
            frame.render_widget(block, rect);
            if rows.is_empty() {
                frame.render_widget(
                    Paragraph::new(" No cards").style(p.ink(Tone::Muted)),
                    column_area,
                );
                continue;
            }
            let card_height = if d.workshop() { 5 } else { 3 };
            let gap = u16::from(d.workshop());
            let stride = card_height + gap;
            let visible = usize::from(column_area.height.saturating_add(gap) / stride);
            let first = if current {
                self.row.saturating_sub(visible.saturating_sub(1))
            } else {
                0
            };
            for (slot, card) in rows.iter().skip(first).take(visible).enumerate() {
                let selected = current && first + slot == self.row;
                let card_area = Rect::new(
                    column_area.x,
                    column_area.y + slot as u16 * stride,
                    column_area.width,
                    card_height,
                );
                let block = d.block(
                    "",
                    if d.workshop() {
                        Borders::ALL
                    } else {
                        Borders::NONE
                    },
                    if selected { Tone::Accent } else { Tone::Line },
                );
                let card_style = if d.workshop() {
                    p.paint(Tone::Text, Tone::Surface)
                } else {
                    p.base()
                };
                let [title_area, badges] =
                    Layout::vertical([Constraint::Length(2), Constraint::Length(1)])
                        .areas(block.inner(card_area));
                let text = d.inline(&card.title);
                let mark = if selected { "> " } else { "  " };
                let title_style = if selected {
                    p.ink(Tone::Accent).add_modifier(Modifier::BOLD)
                } else {
                    p.ink(Tone::Text)
                };
                frame.render_widget(block.style(card_style), card_area);
                frame.render_widget(
                    Paragraph::new(Line::styled(format!("{mark}{text}"), title_style))
                        .wrap(Wrap { trim: false }),
                    title_area,
                );
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(format!(" [{name}] "), p.ink(tone)),
                        Span::styled(format!("[P{}]", card.priority), p.ink(Tone::Muted)),
                    ])),
                    badges,
                );
            }
        }
    }

    pub(super) fn draw_chat(&self, frame: &mut Frame<'_>, area: Rect) {
        let d = self.display;
        let p = d.palette;
        let approval = self.pending_approval();
        let activity = self.activity_label();
        let [transcript, approval_area, composer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(approval.map_or(0, |ask| {
                self.inline_approval_height(ask, area.width)
                    .min(area.height.saturating_sub(10))
            })),
            Constraint::Length(if d.workshop() { 4 } else { 3 } + u16::from(activity.is_some())),
        ])
        .areas(area);
        let title = format!("Chat{}{}", d.dot(), self.chat.status);
        let block = d.panel(&title);
        let inner = block.inner(transcript);
        let mut lines = Vec::new();
        for row in &self.chat.visit {
            match row {
                Row::Text(text) => lines.extend(
                    d.text(text)
                        .split('\n')
                        .map(|line| Line::from(line.to_owned())),
                ),
                Row::User(text) => {
                    if !lines.is_empty() {
                        lines.push(Line::default());
                    }
                    role_lines(&mut lines, d, "You:", text, Tone::Accent);
                }
                Row::Reply(text) => role_lines(&mut lines, d, "Assistant:", text, Tone::Info),
                Row::Thinking(text) => {
                    let state = if self.thinking {
                        "Thinking (expanded, t hides)"
                    } else {
                        "Thinking (collapsed)  [t]"
                    };
                    let style = p.ink(Tone::Muted).add_modifier(Modifier::DIM);
                    lines.push(Line::styled(state, style));
                    if self.thinking {
                        lines.extend(
                            d.text(text)
                                .split('\n')
                                .map(|line| Line::styled(line.to_owned(), style)),
                        );
                    }
                }
                Row::Tool {
                    name,
                    detail,
                    state,
                    ..
                } => {
                    lines.push(tool_line(d, name, detail, state, inner.width));
                }
            }
        }
        if lines.is_empty() {
            lines.push(Line::styled(
                "No messages in this chat.",
                p.ink(Tone::Muted),
            ));
        }
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let offset = paragraph
            .line_count(inner.width)
            .saturating_sub(usize::from(inner.height))
            .saturating_sub(self.scrollback);
        frame.render_widget(
            paragraph
                .scroll((offset.min(u16::MAX as usize) as u16, 0))
                .block(block),
            transcript,
        );
        if let Some(approval) = approval {
            self.draw_approval(frame, approval_area, approval, false);
        }
        let dot = d.dot();
        let prompt = if self.typing {
            format!("> {}", self.draft)
        } else if !self.operator() {
            format!("Read-only{dot}operator role required")
        } else if self.chat.live {
            format!("e Edit{dot}Enter Queue{dot}F2 Steer{dot}F4 Stop")
        } else if self.chat.status == "Read-only transcript" {
            "Read-only transcript. Press n for a new chat.".into()
        } else {
            format!("e Edit{dot}Enter Send{dot}n New chat")
        };
        let block = d.panel("Message");
        let width = block.inner(composer).width;
        let mut lines = vec![
            Line::from(d.inline(&prompt)),
            context_meter(d, self.chat.context.as_ref(), width),
        ];
        if let Some(label) = activity {
            let indicator = if d.motion {
                let (nerd, unicode, ascii) = FRAMES[self.activity.frame];
                format!("{} {label}", d.choose(nerd, unicode, ascii))
            } else {
                label.to_owned()
            };
            lines.push(Line::styled(indicator, p.ink(Tone::Info)));
        }
        let mut widget = Paragraph::new(lines).block(block);
        if d.workshop() {
            widget = widget.style(p.paint(Tone::Text, Tone::Surface));
        }
        frame.render_widget(widget, composer);
    }

    fn pending_approval(&self) -> Option<&Ask> {
        self.asks
            .iter()
            .find(|ask| matches!(ask, Ask::Approval { .. }))
    }
}

fn role_lines(
    lines: &mut Vec<Line<'static>>,
    d: Display,
    role: &'static str,
    text: &str,
    tone: Tone,
) {
    let p = d.palette;
    let style = if d.workshop() {
        if matches!(tone, Tone::Accent) {
            p.paint(Tone::OnAccent, Tone::Accent)
        } else {
            p.paint(tone, Tone::Raised)
        }
    } else {
        p.ink(tone)
    };
    let text = d.text(text);
    let mut body = text.split('\n');
    let label = if d.workshop() {
        format!(" {role} ")
    } else {
        role.to_owned()
    };
    lines.push(Line::from(vec![
        Span::styled(label, style.add_modifier(Modifier::BOLD)),
        Span::raw(format!(" {}", body.next().unwrap_or_default())),
    ]));
    lines.extend(body.map(|line| Line::from(line.to_owned())));
}

fn context_meter(d: Display, value: Option<&Value>, width: u16) -> Line<'static> {
    let p = d.palette;
    let Some((context, tokens)) =
        value.and_then(|v| v["tokens"].as_u64().map(|tokens| (v, tokens)))
    else {
        return Line::styled("Context: not measured", p.ink(Tone::Muted));
    };
    let prefix = if context["estimated"] == true {
        "~"
    } else {
        ""
    };
    let Some(window) = context["window"].as_u64().filter(|n| *n > 0) else {
        return Line::styled(
            format!("Context: {prefix}{tokens} tokens (limit unknown)"),
            p.ink(Tone::Muted),
        );
    };
    let percent_numerator = u128::from(tokens) * 100;
    let window_size = u128::from(window);
    let percent = percent_numerator / window_size;
    let tone = if percent_numerator > window_size * 85 {
        Tone::Bad
    } else if percent_numerator >= window_size * 60 {
        Tone::Warn
    } else {
        Tone::Ok
    };
    let ratio = format!("{prefix}{tokens} / {window}");
    let percent_text = format!("{percent}%");
    let width = usize::from(width);
    let bar_length = width
        .saturating_sub("Context ".len() + percent_text.len() + 4)
        .min(10);
    let mut spans = Vec::new();
    if width >= "Context ".len() + percent_text.len() {
        spans.push(Span::raw("Context "));
    }
    if bar_length >= 3 {
        let filled = (u128::from(tokens) * bar_length as u128 / window_size).min(bar_length as u128)
            as usize;
        let ascii = d.choose("", "", "[");
        spans.extend([
            Span::raw(ascii),
            Span::styled(d.choose("▰", "▰", "#").repeat(filled), p.ink(tone)),
            Span::styled(
                d.choose("▱", "▱", "-").repeat(bar_length - filled),
                p.ink(Tone::Muted),
            ),
            Span::raw(d.choose(" ", " ", "] ")),
        ]);
    }
    let mut line = Line::from(spans);
    if line.width() + ratio.len() + 3 + percent_text.len() <= width {
        line.push_span(Span::styled(
            format!("{ratio}{}", d.dot()),
            p.ink(Tone::Muted),
        ));
    }
    line.push_span(Span::styled(percent_text, p.ink(tone)));
    line
}

// Keep the built-in tool names and chart tokens aligned with web/src/lib/toolfmt.js.
pub(super) fn tool_family(name: &str) -> (Tone, (&'static str, &'static str, &'static str)) {
    match name.to_ascii_lowercase().as_str() {
        "read" | "glob" | "grep" | "symbol_navigation" | "repo_map" | "ast" | "diagnostics" => {
            (Tone::Chart2, ("\u{f0214}", "≡", "F"))
        }
        "attributed_edit" | "edit" | "multiedit" | "write" => {
            (Tone::Chart3, ("\u{f03eb}", "±", "E"))
        }
        "managed_shell" | "shell" | "bash" | "tests" | "run_tests" | "terminal" => {
            (Tone::Chart4, ("\u{f018d}", "›", ">"))
        }
        "git_status" | "git_diff" => (Tone::Chart5, ("\u{e702}", "⑂", "G")),
        "forge_status" | "forge_wait" => (Tone::Chart5, ("\u{f0631}", "◇", "R")),
        "web_search" | "provider_web_search" | "web_lookup" | "web_fetch" | "fetch" => {
            (Tone::Chart1, ("\u{f059f}", "◎", "W"))
        }
        "browser" => (Tone::Chart1, ("\u{f02ae}", "□", "B")),
        "board_inspect" | "schedule" | "session_recover" | "agent_message" | "task" => {
            (Tone::Chart2, ("\u{f0e1c}", "▤", "K"))
        }
        "memory" | "dream" | "skill_view" | "skills_list" | "skill_manage" => {
            (Tone::Chart5, ("\u{f00ba}", "§", "M"))
        }
        "question" | "ask_operator" | "render" | "secret_request" | "notify" => {
            (Tone::Chart4, ("\u{f0366}", "¿", "?"))
        }
        "mcp" => (Tone::Chart6, ("\u{f06a5}", "⊕", "+")),
        "provider_image_generate" | "provider_image_edit" => {
            (Tone::Chart3, ("\u{f02e9}", "▧", "I"))
        }
        _ => (Tone::Muted, ("\u{f05b7}", "·", "*")),
    }
}

fn tool_line(d: Display, name: &str, detail: &str, state: &ToolState, width: u16) -> Line<'static> {
    let p = d.palette;
    let (family, (nerd, unicode, ascii)) = tool_family(name);
    let (status, glyph, fallback, tone) = match state {
        ToolState::Running => ("running", "◐", "~", Tone::Info),
        ToolState::Done => ("done", "✓", "+", Tone::Ok),
        ToolState::Failed => ("failed", "✗", "!", Tone::Bad),
        ToolState::Recorded => ("recorded", "·", "-", Tone::Muted),
        ToolState::NoResult => ("no result", "?", "?", Tone::Warn),
    };
    let status = format!("{} {status}", d.choose(glyph, glyph, fallback));
    let name = d.inline(name);
    let name = fit(&name, usize::from(width / 2), d.choose("…", "…", "~"));
    let detail = d.inline(detail);
    let head = if d.workshop() {
        format!(
            "{} {} {name} ",
            d.choose("┊", "┊", "|"),
            d.choose(nerd, unicode, ascii)
        )
    } else {
        format!("  {name} ")
    };
    let mut line = Line::from(vec![
        Span::styled(head, p.ink(if d.workshop() { family } else { Tone::Text })),
        Span::styled(format!("[{status}] "), p.ink(tone)),
    ]);
    line.push_span(Span::raw(
        fit(
            &detail,
            usize::from(width).saturating_sub(line.width()),
            d.choose("…", "…", "~"),
        )
        .into_owned(),
    ));
    line
}
