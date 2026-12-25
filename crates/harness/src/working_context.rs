//! An in-memory projection of the model messages. Entry IDs are local to one
//! loop. We never write projected messages back to the original history.

use crate::agent::ModelMessage;
use crate::chat_tools::message_tokens;
use crate::tools::{ToolError, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ops::Range;

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(name, "context_view" | "context_edit")
}

const MAX_REPLACEMENT: usize = 16_000;
// These reserved IDs describe optional system data from the most recent
// request. They are never indexes into the writable projection.
const FACTS_ID: usize = u32::MAX as usize - 1;
const SKILLS_ID: usize = u32::MAX as usize;

pub(crate) fn schema(name: &str) -> Option<Value> {
    let (description, properties, required) = match name {
        "context_view" => (
            "List your current run's working context by ID, role, protection, state, and estimated token sizes. No message bodies are returned.",
            json!({}), json!([]),
        ),
        "context_edit" => (
            "Drop, condense, or restore one entry from this run's working context. A completed call and its results are one entry. Condense requires smaller replacement text; restore uses the original. Protected entries and durable history do not change.",
            json!({
                "id":{"type":"integer","minimum":1},
                "action":{"type":"string","enum":["drop","condense","restore"]},
                "text":{"type":"string","minLength":1,"maxLength":MAX_REPLACEMENT,"description":"Replacement for condense only."}
            }),
            json!(["id","action"]),
        ),
        _ => return None,
    };
    Some(json!({
        "name": name, "description": description,
        "input_schema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
    }))
}

/// Use for transcript, observers and hooks. The policy still binds approval
/// to the exact unredacted call; the history keeps no arbitrary extra fields.
pub(crate) fn display_args(args: &Value) -> Value {
    json!({
        "id": args["id"].as_u64(),
        "action": args["action"].as_str().filter(|action| matches!(*action, "drop" | "condense" | "restore"))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: usize,
    action: Action,
    text: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Drop,
    Condense,
    Restore,
}

#[derive(Serialize)]
pub(crate) struct EditRecord<'a> {
    pub(crate) agent: &'a str,
    pub(crate) session: Option<&'a str>,
    id: usize,
    action: Action,
    before_tokens: usize,
    after_tokens: usize,
}

#[derive(Default)]
enum State {
    #[default]
    Original,
    Dropped,
    Condensed(ModelMessage),
}

struct Entry {
    range: Range<usize>,
    role: &'static str,
    state: State,
}

impl Entry {
    fn original<'a>(&self, raw: &'a [ModelMessage]) -> &'a [ModelMessage] {
        &raw[self.range.clone()]
    }

    fn active<'a>(&'a self, raw: &'a [ModelMessage]) -> &'a [ModelMessage] {
        match &self.state {
            State::Original => self.original(raw),
            State::Dropped => &[],
            State::Condensed(message) => std::slice::from_ref(message),
        }
    }

    fn state_name(&self) -> &'static str {
        match self.state {
            State::Original => "original",
            State::Dropped => "dropped",
            State::Condensed(_) => "condensed",
        }
    }
}

pub(crate) struct WorkingContext {
    entries: Vec<Entry>,
    inherited_end: usize,
    latest_user: usize,
    next: usize,
    injected: [Option<usize>; 2],
    /// Message indexes of repository guidance appended mid-run. Loaded
    /// guidance is a durable instruction: compaction and context edits never
    /// drop it, matching the managed path, where soft compaction never drops
    /// user input.
    guidance: Vec<usize>,
}

fn tokens(messages: &[ModelMessage]) -> usize {
    messages.iter().map(message_tokens).sum()
}

fn request_tokens(messages: &[ModelMessage]) -> usize {
    tokens(messages) + 8 * messages.len()
}

impl WorkingContext {
    pub(crate) fn new(initial_user: usize, protect_initial: bool) -> Self {
        Self {
            entries: Vec::new(),
            inherited_end: initial_user + usize::from(protect_initial),
            latest_user: initial_user,
            next: 0,
            injected: [None; 2],
            guidance: Vec::new(),
        }
    }

    pub(crate) fn user_added(&mut self, index: usize) {
        self.latest_user = index;
    }

    /// Record repository guidance appended at `index`: loaded guidance is a
    /// durable instruction, so compaction and context edits never drop it.
    pub(crate) fn guidance_appended(&mut self, index: usize) {
        self.guidance.push(index);
    }

    /// Learn new entries without changing any prior ID. If a tool batch is
    /// open, it has a temporary view row until all its results are available.
    pub(crate) fn sync(&mut self, raw: &[ModelMessage], end: usize) {
        while self.next < end {
            let start = self.next;
            // Provider data stays with its assistant message.
            let message = start + usize::from(matches!(raw[start], ModelMessage::Reply(_)));
            let next = message + 1;
            let role = match &raw[message] {
                ModelMessage::System(_) => "system",
                ModelMessage::User(_) | ModelMessage::UserImages { .. } => "user",
                ModelMessage::ToolResult { .. } => "tool",
                ModelMessage::Assistant { tool_calls, .. } if !tool_calls.is_empty() => "tool_turn",
                ModelMessage::Assistant { .. } => "assistant",
                ModelMessage::Reply(_) => "assistant",
            };
            self.entries.push(Entry {
                range: start..next,
                role,
                state: State::Original,
            });
            self.next = next;
        }
    }

    pub(crate) fn complete_tools(&mut self, end: usize) {
        self.entries.push(Entry {
            range: self.next..end,
            role: "tool_turn",
            state: State::Original,
        });
        self.next = end;
    }

    /// Record the estimated size of the request-only facts and skills blocks
    /// for the context view. They are never entries of the writable history.
    pub(crate) fn injected(&mut self, facts: Option<usize>, skills: Option<usize>) {
        self.injected = [facts, skills];
    }

    fn protected(
        inherited_end: usize,
        latest_user: usize,
        guidance: &[usize],
        entry: &Entry,
    ) -> bool {
        entry.role == "system"
            || entry.range.start < inherited_end
            || entry.range.contains(&latest_user)
            || guidance.contains(&entry.range.start)
    }

    pub(crate) fn project(&self, raw: &[ModelMessage]) -> Vec<ModelMessage> {
        self.entries
            .iter()
            .flat_map(|entry| entry.active(raw).iter().cloned())
            .collect()
    }

    /// Drop the oldest complete unprotected entries toward the target. Keep
    /// protected input and the latest tool exchange even above the target.
    pub(crate) fn compact_to(
        &mut self,
        raw: &[ModelMessage],
        budget: usize,
    ) -> Option<(usize, usize)> {
        let before: usize = self
            .entries
            .iter()
            .map(|entry| request_tokens(entry.active(raw)))
            .sum();
        if before <= budget {
            return None;
        }
        let latest_batch = self
            .entries
            .iter()
            .rposition(|entry| entry.role == "tool_turn");
        let mut after = before;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if Some(index) != latest_batch
                && !Self::protected(self.inherited_end, self.latest_user, &self.guidance, entry)
            {
                after -= request_tokens(entry.active(raw));
                entry.state = State::Dropped;
                if after <= budget {
                    break;
                }
            }
        }
        (after < before).then_some((before, after))
    }

    fn view(&self, raw: &[ModelMessage]) -> Value {
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                json!({
                    "id": index + 1,
                    "role": entry.role,
                    "original_tokens": tokens(entry.original(raw)),
                    "active_tokens": tokens(entry.active(raw)),
                    "state": entry.state_name(),
                    "protected": Self::protected(self.inherited_end, self.latest_user, &self.guidance, entry)
                })
            })
            .collect();
        if self.next < raw.len() {
            let size = tokens(&raw[self.next..]);
            entries.push(json!({
                "id": entries.len() + 1, "role":"tool_turn", "original_tokens":size,
                "active_tokens":size, "state":"pending", "protected":true
            }));
        }
        for (id, role, size) in [
            (FACTS_ID, "memory", self.injected[0]),
            (SKILLS_ID, "guidance", self.injected[1]),
        ] {
            if let Some(size) = size {
                entries.push(json!({
                    "id": id, "role": role, "original_tokens": size, "active_tokens": size,
                    "state": "original", "protected": true
                }));
            }
        }
        json!({"entries": entries})
    }

    pub(crate) fn call<'a>(
        &mut self,
        raw: &[ModelMessage],
        name: &str,
        args: &Value,
        agent: &'a str,
        session: Option<&'a str>,
        record: impl FnOnce(EditRecord<'a>) -> Result<(), ToolError>,
    ) -> Result<ToolResult, ToolError> {
        let bad = |reason: &str| ToolError::BadArguments(reason.into());
        let output = if name == "context_view" {
            if !args.as_object().is_some_and(serde_json::Map::is_empty) {
                return Err(bad("context_view takes no arguments"));
            }
            self.view(raw)
        } else {
            let Edit { id, action, text } = serde_json::from_value(args.clone()).map_err(|_| {
                bad("use a valid id, action, and replacement text only for condense")
            })?;
            if matches!(id, FACTS_ID | SKILLS_ID) {
                return Err(bad("context entry is protected"));
            }
            let index = id
                .checked_sub(1)
                .ok_or_else(|| bad("unknown context entry"))?;
            if index == self.entries.len() && self.next < raw.len() {
                return Err(bad("pending tool calls and results are protected"));
            }
            let entry = self
                .entries
                .get_mut(index)
                .ok_or_else(|| bad("unknown context entry"))?;
            if Self::protected(self.inherited_end, self.latest_user, &self.guidance, entry) {
                return Err(bad("context entry is protected"));
            }
            let before_tokens = tokens(entry.active(raw));
            let next = match (action, text) {
                (Action::Drop, None) if !matches!(entry.state, State::Dropped) => State::Dropped,
                (Action::Restore, None) if !matches!(entry.state, State::Original) => {
                    State::Original
                }
                (Action::Condense, Some(text))
                    if !text.trim().is_empty() && text.len() <= MAX_REPLACEMENT =>
                {
                    let message = ModelMessage::Assistant {
                        text: format!("[condensed context] {text}"),
                        tool_calls: Vec::new(),
                    };
                    if message_tokens(&message) >= before_tokens {
                        return Err(bad("replacement must reduce the active token size"));
                    }
                    State::Condensed(message)
                }
                _ => {
                    return Err(bad(
                        "edit must change the entry; only condense takes nonempty replacement text",
                    ))
                }
            };
            let after_tokens = match &next {
                State::Original => tokens(entry.original(raw)),
                State::Dropped => 0,
                State::Condensed(message) => message_tokens(message),
            };
            record(EditRecord {
                agent,
                session,
                id,
                action,
                before_tokens,
                after_tokens,
            })?;
            entry.state = next;
            json!({"action": action, "id": id, "before_tokens": before_tokens, "after_tokens": after_tokens})
        };
        Ok(ToolResult {
            output: output.to_string(),
            log_handle: None,
            revision: None,
        })
    }
}
