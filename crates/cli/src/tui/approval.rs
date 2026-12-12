use super::{display::fit, view::tool_family, App, Ask, Display, Tone};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};
use serde_json::Value;

const TARGET_FIELDS: &[(&str, &str)] = &[
    ("path", "Path"),
    ("file_path", "Path"),
    ("command", "Command"),
    ("url", "URL"),
    ("host", "Host"),
    ("server", "Server"),
    ("name", "Name"),
    ("skill", "Skill"),
    ("agent", "Agent"),
];

impl App {
    pub(super) fn inline_approval_height(&self, ask: &Ask, width: u16) -> u16 {
        let details = self.approval_details(ask, width.saturating_sub(2));
        let height = Paragraph::new(details)
            .wrap(Wrap { trim: false })
            .line_count(width.saturating_sub(2));
        // Reserve the borders and the Inbox key.
        (height.min(8) as u16 + 3).max(4)
    }

    pub(super) fn draw_approval(&self, frame: &mut Frame<'_>, area: Rect, ask: &Ask, inbox: bool) {
        let Ask::Approval {
            name,
            remember_project,
            ..
        } = ask
        else {
            return;
        };
        let d = self.display;
        let p = d.palette;
        let block = d.approval_panel();
        let inner = block.inner(area);
        if inner.is_empty() {
            frame.render_widget(block, area);
            return;
        }
        let actions = if !self.operator() {
            vec![Line::from("The operator role is required to respond.")]
        } else if harness::tool_permissions::requires_approval_preview(name) {
            let mut lines = vec![Line::from("Review in Control Center > Permissions.")];
            if inbox {
                lines.push(Line::from(vec![
                    d.key_chip("d", Tone::Bad),
                    Span::raw(" Deny"),
                ]));
            }
            lines
        } else if !inbox {
            vec![Line::from(vec![
                d.key_chip("i", Tone::Warn),
                Span::raw(" Review in Inbox"),
            ])]
        } else {
            let once = [d.key_chip("a", Tone::Ok), Span::raw(" Approve once")];
            let project = [
                d.key_chip("A", Tone::Warn),
                Span::raw(" Always for this project"),
            ];
            let deny = [d.key_chip("d", Tone::Bad), Span::raw(" Deny")];
            let groups = if *remember_project {
                vec![once, project, deny]
            } else {
                vec![once, deny]
            };
            let mut lines = vec![Line::default()];
            for group in groups {
                let width: usize = group.iter().map(Span::width).sum();
                let line = lines.last_mut().unwrap();
                if line.spans.is_empty() || line.width() + 2 + width <= usize::from(inner.width) {
                    if !line.spans.is_empty() {
                        line.push_span("  ");
                    }
                    line.spans.extend(group);
                } else {
                    lines.push(Line::from(group.to_vec()));
                }
            }
            lines
        };
        let paragraph =
            Paragraph::new(self.approval_details(ask, inner.width)).wrap(Wrap { trim: false });
        let detail_height = paragraph.line_count(inner.width);
        let keys_height = actions.len() as u16;
        let height = (detail_height + usize::from(keys_height) + 2).min(usize::from(area.height));
        let area = Rect {
            height: height as u16,
            ..area
        };
        let [details, keys] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(keys_height)])
                .areas(block.inner(area));
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(actions), keys);
        if !details.is_empty() {
            if detail_height > usize::from(details.height) {
                let [preview, note] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(details);
                frame.render_widget(paragraph, preview);
                frame.render_widget(
                    Paragraph::new(if inbox {
                        "Preview clipped. Enlarge the terminal."
                    } else {
                        "Preview clipped. Open Inbox."
                    })
                    .style(p.ink(Tone::Muted)),
                    note,
                );
            } else {
                frame.render_widget(paragraph, details);
            }
        }
    }

    fn approval_details(&self, ask: &Ask, width: u16) -> Vec<Line<'static>> {
        let Ask::Approval {
            name,
            arguments,
            resources,
            ..
        } = ask
        else {
            return vec![];
        };
        let d = self.display;
        let p = d.palette;
        let (family, (nerd, unicode, ascii)) = tool_family(name);
        let mut lines = vec![Line::styled(
            format!("{} {}", d.choose(nerd, unicode, ascii), d.inline(name)),
            p.ink(family).add_modifier(Modifier::BOLD),
        )];
        let targets: Vec<_> = TARGET_FIELDS
            .iter()
            .filter_map(|(key, label)| string_field(arguments, key).map(|target| (*label, target)))
            .collect();
        let mut resource_targets = resources
            .iter()
            .flat_map(|resource| {
                TARGET_FIELDS.iter().filter_map(move |(key, label)| {
                    string_field(resource, key).map(|target| (*label, target))
                })
            })
            .filter(|target| !targets.contains(target))
            .peekable();
        if targets.is_empty() && resource_targets.peek().is_none() {
            lines.push(Line::styled("No target reported.", p.ink(Tone::Muted)));
        }
        lines.extend(
            targets
                .iter()
                .map(|(label, target)| target_line(d, label, target)),
        );
        lines.extend(edit_preview(d, name, arguments, width));
        lines.extend(
            resource_targets
                .map(|(label, target)| target_line(d, &format!("Resource {label}"), target)),
        );
        lines
    }
}

fn target_line(d: Display, label: &str, target: &str) -> Line<'static> {
    // Show escapes rather than making a multi-line shell command look like one line.
    let mut text = format!("{label}: ");
    for c in target.chars() {
        match c {
            '\\' | '\n' | '\r' | '\t' => text.extend(c.escape_default()),
            c if c.is_control() => text.extend(c.escape_unicode()),
            c => text.push(c),
        }
    }
    Line::from(d.text(&text).into_owned())
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)?
        .as_str()
        .filter(|value| !value.trim().is_empty())
}

fn edit_preview(d: Display, name: &str, arguments: &Value, width: u16) -> Vec<Line<'static>> {
    let (old, new, header) = match name.to_ascii_lowercase().as_str() {
        "edit" | "attributed_edit" | "multiedit" | "write" => {
            let edits = arguments["edits"].as_array();
            let first = edits.and_then(|edits| edits.first()).unwrap_or(arguments);
            match (first["old_string"].as_str(), first["new_string"].as_str()) {
                (Some(old), Some(new)) => {
                    let header = if let Some(edits) = edits.filter(|edits| edits.len() > 1) {
                        format!("@@ First of {} requested replacements @@", edits.len())
                    } else if first["replace_all"] == true {
                        "@@ Replace all matches @@".into()
                    } else {
                        "@@ Requested replacement @@".into()
                    };
                    (old, new, header)
                }
                _ => match first["after"]
                    .as_str()
                    .or_else(|| first["content"].as_str())
                {
                    Some(new) => (
                        "",
                        new,
                        "@@ New contents (prior contents unavailable) @@".into(),
                    ),
                    None => {
                        return vec![Line::styled(
                            "No edit preview reported.",
                            d.palette.ink(Tone::Muted),
                        )]
                    }
                },
            }
        }
        _ => return vec![],
    };
    let p = d.palette;
    let ellipsis = d.choose("…", "…", "~");
    let width = usize::from(width);
    let mut lines = vec![Line::styled(
        fit(&header, width, ellipsis).into_owned(),
        p.ink(Tone::Muted),
    )];
    let removed: Vec<_> = old.lines().take(6).collect();
    let added: Vec<_> = new.lines().take(6).collect();
    let truncated = removed.len() + added.len() > 5;
    let budget = if truncated { 4 } else { 5 };
    let remove_count = removed.len().min(if truncated && !added.is_empty() {
        budget - added.len().min(2)
    } else {
        budget
    });
    lines.extend(
        removed
            .into_iter()
            .take(remove_count)
            .map(|line| diff_line(d, "-", line, Tone::Bad, width)),
    );
    lines.extend(
        added
            .into_iter()
            .take(budget - remove_count)
            .map(|line| diff_line(d, "+", line, Tone::Ok, width)),
    );
    if truncated {
        lines.push(Line::styled("... More lines omitted", p.ink(Tone::Muted)));
    } else if lines.len() == 1 {
        lines.push(Line::styled("No lines in the request.", p.ink(Tone::Muted)));
        lines.push(Line::styled("End of preview.", p.ink(Tone::Muted)));
    } else if lines.len() == 2 {
        lines.push(Line::styled("End of preview.", p.ink(Tone::Muted)));
    }
    lines
}

fn diff_line(d: Display, mark: &str, line: &str, tone: Tone, width: usize) -> Line<'static> {
    let text = d.inline(&format!("{mark} {line}"));
    Line::styled(
        fit(&text, width, d.choose("…", "…", "~")).into_owned(),
        d.palette.ink(tone),
    )
}
