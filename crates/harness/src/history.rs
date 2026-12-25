//! The model-facing history of earlier chat turns, built from transcript rows.
//!
//! The result is a pure function of the rows and the context window, so the
//! provider's prompt cache holds: appended rows never change an earlier
//! message, except when the tool traffic passes its size limit. Then the
//! oldest calls are reduced to half of the limit in one step.

use crate::agent::{ModelMessage, Phase, Reply, ToolCall};
use crate::compaction::estimate_tokens;
use crate::sessions::TranscriptEntry;
use serde_json::{json, Value};

const RESULT_BYTES: usize = 2000;
const RESULT_HEAD: usize = 1400;
const RESULT_TAIL: usize = 500;
const ARGUMENT_BYTES: usize = 500;
const OLD_ARGUMENT_BYTES: usize = 120;
/// Tool traffic limit, in estimated tokens, when the window is not known.
const DEFAULT_LIMIT: usize = 24_000;
/// Operator text must not follow a result directly: models learn from that
/// pattern to end their turn early.
const NO_REPLY: &str = "[No reply is recorded at this point.]";
const NOT_RECORDED: &str =
    "result not recorded; do not assume that it succeeded, do not repeat it automatically";
const OLD_RESULT: &str =
    "[Old result removed to save context. Make the call again only if it changes nothing.]";
const OMITTED: &str =
    "[Earlier tool calls of this chat are not shown, to save context. Do not assume their results.]";

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Full,
    Old,
    Dropped,
}

struct Call {
    call: ToolCall,
    output: String,
    shown: Shown,
}

impl Call {
    fn tokens(&self) -> usize {
        estimate_tokens(&self.call.arguments.to_string()) + estimate_tokens(&self.output) + 8
    }
}

enum Unit {
    Message(ModelMessage),
    /// The text of one assistant step and the calls that followed it.
    Step(String, Vec<usize>),
}

#[derive(Default)]
struct Builder {
    units: Vec<Unit>,
    calls: Vec<Call>,
    step: Option<(String, Vec<usize>)>,
    /// The request of the last call row.
    request: Option<u64>,
    /// Approval requests of this turn that have no result row yet.
    asked: Vec<(i64, String, Value)>,
    /// The oldest call that can still be reduced or dropped.
    full: usize,
    old: usize,
    total: usize,
    limit: usize,
    /// Write calls and results as text, without the call structure.
    plain: bool,
}

impl Builder {
    fn flush(&mut self) {
        if let Some((text, calls)) = self.step.take() {
            self.units.push(Unit::Step(text, calls));
        }
    }

    /// A call of another request starts its own step. Old rows name none.
    fn separate(&mut self, request: Option<u64>) {
        if request != self.request && self.step.as_ref().is_some_and(|step| !step.1.is_empty()) {
            self.flush();
        }
        self.request = request;
    }

    /// Close an operator turn: a call that was requested and has no result
    /// row is shown as such.
    fn close(&mut self) {
        for (index, name, arguments) in std::mem::take(&mut self.asked) {
            self.call(index, &name, arguments, NOT_RECORDED.into());
        }
        self.flush();
    }

    fn call(&mut self, index: i64, name: &str, arguments: Value, output: String) {
        let mut name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(64)
            .collect();
        if name.is_empty() {
            name = "tool".into();
        }
        let arguments = match arguments {
            Value::Object(_) => shorten_strings(arguments, ARGUMENT_BYTES),
            Value::Null => json!({}),
            other => json!({"value": shorten_strings(other, ARGUMENT_BYTES)}),
        };
        let call = Call {
            call: ToolCall {
                id: format!("hist_{index}"),
                name,
                arguments,
            },
            output,
            shown: Shown::Full,
        };
        self.total += call.tokens();
        self.step
            .get_or_insert_with(Default::default)
            .1
            .push(self.calls.len());
        self.calls.push(call);
        self.bound();
    }

    fn bound(&mut self) {
        if self.total <= self.limit {
            return;
        }
        // The newest call always keeps its result.
        while self.total > self.limit / 2 && self.full + 1 < self.calls.len() {
            let call = &mut self.calls[self.full];
            self.total -= call.tokens();
            call.shown = Shown::Old;
            call.call.arguments =
                shorten_strings(std::mem::take(&mut call.call.arguments), OLD_ARGUMENT_BYTES);
            if call.output.len() > OLD_RESULT.len() && call.output != NOT_RECORDED {
                call.output = OLD_RESULT.into();
            }
            self.total += call.tokens();
            self.full += 1;
        }
        // Reach the low mark in this step, or each later call changes the
        // history again.
        while self.total > self.limit / 2 && self.old < self.full {
            self.total -= self.calls[self.old].tokens();
            self.calls[self.old].shown = Shown::Dropped;
            self.old += 1;
        }
    }

    fn finish(mut self) -> Vec<ModelMessage> {
        self.close();
        let mut out = Vec::new();
        let mut omitted = false;
        for unit in self.units {
            let (text, ids) = match unit {
                Unit::Message(message) => {
                    if !matches!(message, ModelMessage::Assistant { .. }) {
                        after_result(&mut out);
                    }
                    out.push(message);
                    continue;
                }
                Unit::Step(text, ids) => (text, ids),
            };
            let shown: Vec<&Call> = ids
                .iter()
                .map(|&id| &self.calls[id])
                .filter(|call| call.shown != Shown::Dropped)
                .collect();
            if shown.len() < ids.len() && !omitted {
                omitted = true;
                commentary(&mut out, OMITTED.into());
            }
            if shown.is_empty() {
                if !text.is_empty() {
                    commentary(&mut out, text);
                }
                continue;
            }
            if self.plain {
                let mut text = text;
                for call in shown {
                    let ToolCall {
                        name, arguments, ..
                    } = &call.call;
                    text.push_str(&format!(
                        "\n[Record of an earlier tool call: {name} {arguments}. Result: {}]",
                        call.output
                    ));
                }
                out.push(ModelMessage::Assistant {
                    text: text.trim_start().to_owned(),
                    tool_calls: Vec::new(),
                });
                continue;
            }
            out.push(ModelMessage::Assistant {
                text,
                tool_calls: shown.iter().map(|call| call.call.clone()).collect(),
            });
            out.extend(shown.iter().map(|call| ModelMessage::ToolResult {
                id: call.call.id.clone(),
                output: call.output.clone(),
            }));
        }
        after_result(&mut out);
        out
    }
}

fn after_result(out: &mut Vec<ModelMessage>) {
    if matches!(out.last(), Some(ModelMessage::ToolResult { .. })) {
        out.push(ModelMessage::Assistant {
            text: NO_REPLY.into(),
            tool_calls: Vec::new(),
        });
    }
}

/// Assistant text that did not end its turn.
fn commentary(out: &mut Vec<ModelMessage>, text: String) {
    out.push(ModelMessage::Reply(Box::new(Reply {
        phase: Some(Phase::Commentary),
        ..Default::default()
    })));
    out.push(ModelMessage::Assistant {
        text,
        tool_calls: Vec::new(),
    });
}

fn head(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn tail(text: &str, limit: usize) -> &str {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn shorten_strings(value: Value, limit: usize) -> Value {
    match value {
        Value::String(text) if text.len() > limit => Value::String(format!(
            "{}[shortened in history: {} bytes]",
            head(&text, limit),
            text.len()
        )),
        Value::Array(items) => items
            .into_iter()
            .map(|item| shorten_strings(item, limit))
            .collect(),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, shorten_strings(item, limit)))
                .collect(),
        ),
        other => other,
    }
}

/// Neither the arguments nor the result of these tools are shown again.
fn private(name: &str) -> bool {
    name == "secret_request" || name.starts_with("event_memory_")
}

/// What the model sees of one recorded result.
fn result(name: &str, output: &Value) -> String {
    if private(name) {
        return "[Result not shown in history.]".into();
    }
    let Some(output) = output.as_str() else {
        return NOT_RECORDED.into();
    };
    let text = crate::tool_text::model(name, output);
    if text.len() <= RESULT_BYTES {
        return text.into_owned();
    }
    format!(
        "{}\n[Shortened in history: the result had {} bytes. Make the call again for the full result only if it changes nothing.]\n{}",
        head(&text, RESULT_HEAD),
        text.len(),
        tail(&text, RESULT_TAIL)
    )
}

/// The tool traffic that a history keeps, in estimated tokens. A context that
/// the model manages cannot drop inherited rows, so it gets much less.
pub(crate) fn limit(window: Option<u64>, self_managed: bool) -> usize {
    let limit = window.map_or(DEFAULT_LIMIT, |window| window as usize / 4);
    if self_managed {
        limit / 8
    } else {
        limit
    }
}

/// A row of an outbound ACP agent: another agent, with other authority.
fn from_acp(entry: &TranscriptEntry) -> bool {
    entry.role.starts_with("acp_")
        || entry.role == "tool"
            && serde_json::from_str::<Value>(&entry.text)
                .is_ok_and(|body| body.get("tool_call_id").is_some())
}

/// `user` builds the message for an operator or forge row at a position.
/// Rows up to `boundary` belong to an earlier profile: only their text goes to
/// the model.
pub(crate) fn rebuild(
    transcript: &[TranscriptEntry],
    limit: usize,
    plain: bool,
    boundary: i64,
    mut user: impl FnMut(usize, &TranscriptEntry) -> ModelMessage,
) -> Vec<ModelMessage> {
    let mut history = Builder {
        limit,
        plain,
        ..Default::default()
    };
    let boundary = transcript
        .iter()
        .filter(|entry| from_acp(entry))
        .map(|entry| entry.index)
        .fold(boundary, i64::max);
    // The controller appends a tool that the operator ran after the answer of
    // its turn. No row of the model follows an answer.
    let mut answered = false;
    for (position, entry) in transcript.iter().enumerate() {
        let step = matches!(
            entry.role.as_str(),
            "tool" | "subagent" | "tool_approval" | "assistant_progress"
        );
        if step && (entry.index <= boundary || answered && entry.role != "assistant_progress") {
            continue;
        }
        let body = || serde_json::from_str::<Value>(&entry.text).unwrap_or_default();
        match entry.role.as_str() {
            "user" | "steer" | "queued" | "forge_event" => {
                answered = false;
                history.close();
                let message = user(position, entry);
                history.units.push(Unit::Message(message));
            }
            "assistant" | "assistant_interrupted" => {
                answered |= entry.role == "assistant";
                history.close();
                if !entry.text.is_empty() {
                    history.units.push(Unit::Message(ModelMessage::Assistant {
                        text: entry.text.clone(),
                        tool_calls: Vec::new(),
                    }));
                }
            }
            "system" => {
                if let Some(message) = crate::openui::replayed(&entry.text) {
                    answered = false;
                    history.close();
                    history.units.push(Unit::Message(message));
                }
            }
            "assistant_progress" => {
                history.flush();
                history.step = Some((entry.text.clone(), Vec::new()));
            }
            "tool_approval" => {
                let mut body = body();
                if let Some(name) = body["name"].as_str().map(str::to_owned) {
                    history
                        .asked
                        .push((entry.index, name, body["arguments"].take()));
                }
            }
            "tool" | "subagent" => {
                let mut body = body();
                if body["origin"] == "operator" {
                    continue;
                }
                if entry.role == "tool" {
                    history.separate(body["step"].as_u64());
                }
                let (name, arguments, output) = if entry.role == "tool" {
                    let Some(name) = body["name"].as_str().map(str::to_owned) else {
                        continue;
                    };
                    let output = result(&name, &body["output"]);
                    let arguments = if private(&name) {
                        json!({})
                    } else {
                        body["arguments"].take()
                    };
                    (name, arguments, output)
                } else {
                    let output = match body["result_excerpt"].as_str() {
                        Some(excerpt) => format!(
                            "Subagent {} ({}): {excerpt}",
                            body["agent"].as_str().unwrap_or("unknown"),
                            body["status"].as_str().unwrap_or("unknown")
                        ),
                        None => NOT_RECORDED.into(),
                    };
                    let arguments =
                        json!({"agent": body["agent"], "description": body["description"]});
                    ("task".to_owned(), arguments, output)
                };
                if let Some(asked) = history.asked.iter().position(|(_, ask, _)| *ask == name) {
                    history.asked.remove(asked);
                }
                history.call(entry.index, &name, arguments, output);
            }
            _ => {}
        }
    }
    history.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(index: i64, role: &str, text: &str) -> TranscriptEntry {
        TranscriptEntry {
            index,
            at: chrono::Utc::now(),
            role: role.into(),
            text: text.into(),
            reverted: false,
            redoable: false,
        }
    }

    fn rows(count: i64) -> Vec<TranscriptEntry> {
        let call = json!({"name":"read","arguments":{"path":"a"},"output":"x ".repeat(100)});
        (0..count)
            .flat_map(|turn| {
                [
                    row(2 * turn, "user", "go"),
                    row(2 * turn + 1, "tool", &call.to_string()),
                ]
            })
            .collect()
    }

    fn build(rows: &[TranscriptEntry], window: u64, plain: bool) -> Vec<ModelMessage> {
        rebuild(rows, limit(Some(window), false), plain, 0, |_, entry| {
            ModelMessage::User(entry.text.clone())
        })
    }

    #[test]
    fn plain_history_has_no_call_structure() {
        let history = build(&rows(2), 200_000, true);
        assert!(history.iter().all(|message| matches!(
            message,
            ModelMessage::User(_) | ModelMessage::Assistant { .. }
        )));
        assert!(history.iter().any(|message| matches!(
            message,
            ModelMessage::Assistant { text, tool_calls }
                if tool_calls.is_empty() && text.contains("Record of an earlier tool call: read")
        )));
    }

    #[test]
    fn a_correction_reopens_the_turn_for_its_tools() {
        let call = json!({"name":"read","arguments":{},"output":"x"}).to_string();
        let note = format!("{}again", crate::openui::CORRECTION_PREFIX);
        let rows = [
            row(1, "user", "go"),
            row(2, "assistant", "bad"),
            row(3, "system", &note),
            row(4, "tool", &call),
        ];
        assert!(build(&rows, 200_000, false)
            .iter()
            .any(|message| matches!(message, ModelMessage::ToolResult { .. })));
    }

    /// An appended row changes earlier messages only when the limit is passed.
    #[test]
    fn history_is_stable_between_reductions_and_stays_bounded() {
        let mut changes = 0;
        let mut previous = build(&rows(1), 8_192, false);
        for count in 2..80 {
            let next = build(&rows(count), 8_192, false);
            if next.get(..previous.len()) != Some(&previous[..]) {
                changes += 1;
            }
            let tokens: usize = next.iter().map(crate::chat_tools::message_tokens).sum();
            assert!(tokens < 4_096, "{count}: {tokens}");
            previous = next;
        }
        assert!(changes < 15, "{changes}");
    }
}
