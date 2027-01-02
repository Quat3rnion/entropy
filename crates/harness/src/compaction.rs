use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    Remote,
    Snapcompact,
    Handoff,
    Shake,
    Soft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShakeTarget {
    Elide,
    Images,
    Thinking,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactMessage {
    pub id: String,
    pub role: String,
    pub text: String,
    pub images: usize,
    pub thinking: Option<String>,
    pub protected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionResult {
    pub method: Method,
    pub kept: Vec<CompactMessage>,
    pub summary: Option<String>,
    pub artifacts: Vec<String>,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub removed_images: usize,
    pub removed_thinking: usize,
    pub note: String,
}

/// Estimate prose by words and bytes. For long, dense lines (such as minified
/// code), use one token per byte instead of assuming prose-like compression.
pub fn estimate_tokens(text: &str) -> usize {
    let trimmed = text.trim();
    let words = trimmed.split_whitespace().count();
    let bytes = trimmed.len();
    let (non_ascii, non_ascii_bytes) = trimmed
        .chars()
        .filter(|ch| !ch.is_ascii())
        .fold((0usize, 0usize), |(chars, b), ch| {
            (chars + 1, b + ch.len_utf8())
        });
    let dense = trimmed
        .lines()
        .filter(|line| {
            line.len() >= 256
                && line.bytes().filter(u8::is_ascii_whitespace).count() < line.len() / 16
        })
        .map(str::len)
        .sum::<usize>();
    words
        .max(non_ascii + bytes.saturating_sub(non_ascii_bytes).div_ceil(4))
        .max(dense + bytes.saturating_sub(dense).div_ceil(4))
}

const ELIDE_THRESHOLD: usize = 240;
const RECENT_MESSAGES: usize = 4;
const COMPACTED_TOOL_BYTES: usize = 16 * 1024;
const SUMMARY_EXCERPT_BYTES: usize = 512;
// Image dimensions are not available. Use a fixed estimate per image block.
pub(crate) const IMAGE_TOKENS: usize = 256;

pub(crate) fn bound_tool_text<'a>(text: impl Into<Cow<'a, str>>, limit: usize) -> String {
    let text = text.into();
    if text.len() <= limit {
        return text.into_owned();
    }
    if let Some(page) = crate::tools::repage_tool_result(&text, limit)
        .or_else(|| crate::tools::repage_numbered_read(&text, limit))
        .or_else(|| crate::web_fetch::repage_tool_result(&text, limit))
        .or_else(|| crate::browser::repage_read(&text, limit))
    {
        return if page.len() <= limit {
            page
        } else {
            "[cut]"[..limit.min(5)].to_owned()
        };
    }
    let marker = format!(
        "\n[tool result truncated: {} original bytes; narrow the tool request]",
        text.len()
    );
    if marker.len() > limit {
        return "[cut]"[..limit.min(5)].to_string();
    }
    let excerpt = prefix(&text, limit - marker.len());
    let mut preview = String::with_capacity(excerpt.len() + marker.len());
    preview.push_str(excerpt);
    preview.push_str(&marker);
    preview
}

fn prefix(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn message_tokens(messages: &[CompactMessage]) -> usize {
    messages.iter().fold(0, |tokens, message| {
        tokens
            .saturating_add(estimate_tokens(&message.text))
            .saturating_add(message.thinking.as_deref().map_or(0, estimate_tokens))
            .saturating_add(message.images.saturating_mul(IMAGE_TOKENS))
    })
}

impl CompactionResult {
    fn new(method: Method, messages: &[CompactMessage]) -> Self {
        let before_tokens = message_tokens(messages);
        Self {
            method,
            kept: messages.to_vec(),
            summary: None,
            artifacts: Vec::new(),
            before_tokens,
            after_tokens: before_tokens,
            removed_images: 0,
            removed_thinking: 0,
            note: String::new(),
        }
    }

    fn recount(&mut self) {
        self.after_tokens = message_tokens(&self.kept)
            .saturating_add(self.summary.as_deref().map_or(0, estimate_tokens));
    }

    fn retain(&mut self, mut keep: impl FnMut(&CompactMessage) -> bool) {
        self.kept.retain(|message| {
            if message.protected || keep(message) {
                true
            } else {
                self.removed_images = self.removed_images.saturating_add(message.images);
                self.removed_thinking += usize::from(message.thinking.is_some());
                false
            }
        });
    }
}

fn artifact_reference(kind: &str, id: &str) -> String {
    let mut reference = format!("artifact://{kind}/");
    for byte in id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => {
                reference.push(char::from(byte));
            }
            _ => write!(reference, "%{byte:02X}").expect("write to String"),
        }
    }
    reference
}

pub fn shake(messages: &[CompactMessage], target: ShakeTarget) -> CompactionResult {
    let mut result = CompactionResult::new(Method::Shake, messages);
    for message in result.kept.iter_mut().filter(|message| !message.protected) {
        match target {
            ShakeTarget::Elide if estimate_tokens(&message.text) > ELIDE_THRESHOLD => {
                let reference = artifact_reference("message", &message.id);
                if reference.len() < message.text.len()
                    && estimate_tokens(&reference) < estimate_tokens(&message.text)
                {
                    message.text.clone_from(&reference);
                    result.artifacts.push(reference);
                }
            }
            ShakeTarget::Elide => {}
            ShakeTarget::Images => {
                result.removed_images = result
                    .removed_images
                    .saturating_add(std::mem::take(&mut message.images));
            }
            ShakeTarget::Thinking => {
                result.removed_thinking += usize::from(message.thinking.take().is_some());
            }
        }
    }
    result.note = match target {
        ShakeTarget::Elide if result.artifacts.is_empty() => "No message text was elided.".into(),
        ShakeTarget::Elide => format!(
            "Elided text in {} messages. Original text was not stored as artifacts.",
            result.artifacts.len()
        ),
        ShakeTarget::Images => format!("Removed {} image blocks.", result.removed_images),
        ShakeTarget::Thinking => format!("Removed {} thinking blocks.", result.removed_thinking),
    };
    result.recount();
    result
}

pub fn default_order() -> Vec<Method> {
    vec![
        Method::Remote,
        Method::Snapcompact,
        Method::Handoff,
        Method::Shake,
        Method::Soft,
    ]
}

pub fn fallback(method: Method) -> Method {
    match method {
        Method::Remote | Method::Shake | Method::Soft => Method::Soft,
        Method::Snapcompact => Method::Handoff,
        Method::Handoff => Method::Shake,
    }
}

pub fn compact(
    messages: &[CompactMessage],
    method: Method,
    focus: Option<&str>,
) -> CompactionResult {
    if method == Method::Shake {
        return shake(messages, ShakeTarget::Elide);
    }

    let mut result = CompactionResult::new(method, messages);
    result.note = match method {
        Method::Remote => "Remote compaction requires provider-native replay; context was not changed.",
        Method::Snapcompact => {
            let reference = messages.last().map_or_else(
                || "artifact://image-archive".into(),
                |message| artifact_reference("image-archive", &message.id),
            );
            result.artifacts.push(reference);
            "Snapcompact requires a vision model; no image archive was created and context was not changed."
        }
        Method::Handoff => {
            result.retain(|_| false);
            result.summary = Some(handoff_summary(messages, focus));
            "Created a structured recap from message text without a model."
        }
        Method::Soft => {
            let mut dropped: Vec<&CompactMessage> = Vec::new();
            let mut skip = messages
                .iter()
                .filter(|message| !message.protected)
                .count()
                .saturating_sub(RECENT_MESSAGES);
            for message in messages {
                if !message.protected && skip > 0 {
                    dropped.push(message);
                    skip -= 1;
                }
            }
            let mut skip = dropped.len();
            result.retain(|_| {
                if skip == 0 {
                    true
                } else {
                    skip -= 1;
                    false
                }
            });
            for message in &mut result.kept {
                if !message.protected
                    && matches!(message.role.as_str(), "tool" | "tool_result")
                    && message.text.len() > COMPACTED_TOOL_BYTES
                {
                    message.text = bound_tool_text(
                        std::mem::take(&mut message.text),
                        COMPACTED_TOOL_BYTES,
                    );
                }
            }
            result.summary = Some(soft_summary(messages, &dropped, focus));
            "Created a mechanical summary and kept up to four recent unprotected messages."
        }
        Method::Shake => unreachable!("Shake is handled by delegation"),
    }
    .into();
    result.recount();
    if result.after_tokens > result.before_tokens && method == Method::Soft {
        result.summary = None;
        result.note = "Kept recent context without a summary that would increase its size.".into();
        result.recount();
    }
    if result.after_tokens > result.before_tokens {
        result = CompactionResult::new(method, messages);
        result.note = "Compaction would increase context size; context was not changed.".into();
    }
    result
}

fn summary_header(title: &str, focus: Option<&str>) -> String {
    match focus {
        Some(focus) => format!("{title}\nFocus: {}", prefix(focus, SUMMARY_EXCERPT_BYTES)),
        None => title.into(),
    }
}

fn soft_summary(
    messages: &[CompactMessage],
    dropped: &[&CompactMessage],
    focus: Option<&str>,
) -> String {
    let mut summary = summary_header("Context summary", focus);
    match messages {
        [] => summary.push_str("\nNo messages."),
        [only] => {
            let _ = write!(
                summary,
                "\nOldest and newest message: {}",
                prefix(&only.text, SUMMARY_EXCERPT_BYTES)
            );
        }
        [first, .., last] => {
            let _ = write!(
                summary,
                "\nOldest message: {}\nNewest message: {}",
                prefix(&first.text, SUMMARY_EXCERPT_BYTES),
                prefix(&last.text, SUMMARY_EXCERPT_BYTES)
            );
        }
    }
    let mut highlights: Vec<String> = Vec::new();
    const MAX_HIGHLIGHTS: usize = 8;
    const HIGHLIGHT_BYTES: usize = 160;
    for message in dropped {
        let first_line = message
            .text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty());
        let item = match message.role.as_str() {
            "assistant" => {
                // Capture tool calls and brief assistant progress lines.
                let calls: Vec<&str> = message
                    .text
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with("[tool call] "))
                    .collect();
                if !calls.is_empty() {
                    Some(calls.join("; "))
                } else {
                    first_line.map(|line| format!("assistant: {line}"))
                }
            }
            "tool" | "tool_result" => first_line.and_then(|line| {
                if line.starts_with("recorded ")
                    || line.starts_with("error:")
                    || line.starts_with("exit ")
                {
                    Some(format!("tool: {line}"))
                } else {
                    None
                }
            }),
            _ => None,
        };
        if let Some(item) = item {
            let clipped = prefix(&item, HIGHLIGHT_BYTES).to_owned();
            if highlights.last().is_none_or(|prev| prev != &clipped) {
                if highlights.len() == MAX_HIGHLIGHTS {
                    highlights.remove(0);
                }
                highlights.push(clipped);
            }
        }
    }
    if !highlights.is_empty() {
        let _ = write!(summary, "\nDropped activity ({} messages):", dropped.len());
        for item in highlights {
            let _ = write!(summary, "\n- {item}");
        }
    }
    summary
}

fn handoff_summary(messages: &[CompactMessage], focus: Option<&str>) -> String {
    let mut sections = [
        ("Goals", Vec::new()),
        ("Decisions", Vec::new()),
        ("Progress", Vec::new()),
        ("Next steps", Vec::new()),
    ];
    // Protected messages remain available verbatim, so the recap need not repeat them.
    for (role, line) in messages
        .iter()
        .filter(|message| !message.protected)
        .flat_map(|message| {
            message
                .text
                .lines()
                .map(|line| (message.role.as_str(), line))
        })
    {
        let line = line.trim();
        let default_section = if role == "user" { 0 } else { 2 };
        let (section, text) =
            line.split_once(':')
                .map_or((default_section, line), |(label, text)| {
                    match label.trim().to_ascii_lowercase().as_str() {
                        "goal" | "goals" => (0, text.trim()),
                        "decision" | "decisions" => (1, text.trim()),
                        "progress" => (2, text.trim()),
                        "next" | "next step" | "next steps" => (3, text.trim()),
                        _ => (default_section, line),
                    }
                });
        if !text.is_empty() {
            sections[section].1.push(text);
        }
    }

    let mut summary = summary_header("Handoff recap", focus);
    for (heading, lines) in sections {
        let _ = write!(summary, "\n{heading}:");
        if lines.is_empty() {
            summary.push_str("\n- Not stated.");
        }
        for line in lines
            .iter()
            .skip(lines.len().saturating_sub(RECENT_MESSAGES))
        {
            // Bound excerpts so that a large single-line result does not fill the recap.
            let end = line.char_indices().nth(240).map(|(index, _)| index);
            match end {
                Some(end) => {
                    let _ = write!(summary, "\n- {}...", &line[..end]);
                }
                None => {
                    let _ = write!(summary, "\n- {line}");
                }
            }
        }
    }
    summary
}
