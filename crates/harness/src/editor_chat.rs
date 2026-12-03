//! Per-turn editor callbacks. Only the chat tool dispatcher can open a request.
use crate::chat_model::ChatEvent;
use crate::tools::{ToolError, ToolResult, ToolRun};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

const FILE_SIZE: usize = 1_000_000;
pub(crate) const TOOLS: [&str; 3] = ["editor_read", "editor_write", "update_plan"];

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capabilities {
    read: bool,
    write: bool,
}

#[derive(Default)]
pub(crate) struct Requests(Mutex<HashMap<String, mpsc::Sender<Reply>>>);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reply {
    Content(String),
    Written,
    Declined,
}

impl Requests {
    pub(crate) fn answer(&self, id: &str, reply: Reply) -> bool {
        if matches!(&reply, Reply::Content(text) if text.len() > FILE_SIZE) {
            return false;
        }
        self.0
            .lock()
            .unwrap()
            .remove(id)
            .is_some_and(|tx| tx.send(reply).is_ok())
    }
}

pub struct Editor<'a> {
    pub(crate) caps: Capabilities,
    pub(crate) requests: &'a Requests,
}

impl Editor<'_> {
    pub(crate) fn supports(&self, tool: &str) -> bool {
        match tool {
            "editor_read" => self.caps.read,
            "editor_write" => self.caps.write,
            "update_plan" => true,
            _ => false,
        }
    }

    pub(crate) fn call(
        &self,
        name: &str,
        args: &Value,
        call_id: &str,
        run: &ToolRun<'_>,
    ) -> Result<ToolResult, ToolError> {
        let denied = |message: &str| ToolError::EgressDenied(message.into());
        let invalid = |message: &str| ToolError::BadArguments(message.into());
        let show = |output| {
            Ok(ToolResult {
                output,
                log_handle: None,
                revision: None,
            })
        };
        let send = run
            .observer
            .ok_or_else(|| denied("editor tool needs a live stream"))?;
        let session = run
            .interaction
            .session_id
            .ok_or_else(|| denied("editor tool needs a recorded session"))?;
        if !self.supports(name) {
            return Err(denied("the editor did not advertise this capability"));
        }
        if name == "update_plan" {
            let entries: Vec<PlanEntry> = serde_json::from_value(args["entries"].clone())
                .map_err(|_| invalid("invalid plan entries"))?;
            if entries.len() > 32
                || entries
                    .iter()
                    .any(|entry| entry.content.trim().is_empty() || entry.content.len() > 2_000)
            {
                return Err(invalid(
                    "provide at most 32 plan entries of 1 to 2,000 bytes each",
                ));
            }
            send(ChatEvent::Plan(json!(entries)));
            return show("Editor plan updated.".into());
        }
        let path = args["path"]
            .as_str()
            .ok_or_else(|| invalid("a relative editor path is required"))?;
        let path =
            relative_path(path).map_err(|_| invalid("a relative editor path is required"))?;
        let writing = name == "editor_write";
        let mut event = if writing {
            let content = args["content"]
                .as_str()
                .filter(|text| text.len() <= FILE_SIZE)
                .ok_or_else(|| invalid("editor writes require at most 1 MB of text"))?;
            json!({"operation":"write","content":content})
        } else {
            let num = |key: &str, max: u64| -> Result<Option<u64>, ToolError> {
                let Some(value) = args.get(key) else {
                    return Ok(None);
                };
                value
                    .as_u64()
                    .filter(|value| (1..=max).contains(value))
                    .map(Some)
                    .ok_or_else(|| {
                        invalid("line and limit must be positive integers within bounds")
                    })
            };
            json!({"operation":"read","line":num("line", u32::MAX.into())?,"limit":num("limit", 2_000)?.unwrap_or(2_000)})
        };
        // A write with no confirmed result remains pending; never replay it.
        let effects = &run.interaction.controller.effects;
        let key = if writing {
            let attempt = run
                .editor_turn
                .ok_or_else(|| denied("editor write needs a turn index"))?;
            let key = crate::effect::effect_key(&[
                "editor_write",
                session,
                &attempt.to_string(),
                call_id,
                &args.to_string(),
            ]);
            if effects.get(&key).map_err(ToolError::Workspace)?.is_some() {
                return Err(denied(
                    "the editor write already has an intent; check the editor before retrying",
                ));
            }
            effects.begin(&key, session).map_err(ToolError::Workspace)?;
            Some(key)
        } else {
            None
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = mpsc::channel();
        self.requests
            .0
            .lock()
            .unwrap()
            .insert(request_id.clone(), tx);
        event["request_id"] = json!(request_id);
        event["path"] = json!(path);
        send(ChatEvent::EditorFile(event));
        let deadline = Instant::now() + Duration::from_secs(60);
        let result = loop {
            if let Some(reason) = run.cancellation.and_then(|token| token.reason()) {
                break Err(ToolError::Interrupted(reason));
            }
            if Instant::now() >= deadline {
                break Err(denied("the editor did not acknowledge the file operation"));
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Reply::Content(content)) if !writing => {
                    break show(format!("Editor buffer {path}:\n{content}"))
                }
                Ok(Reply::Written) if writing => {
                    break effects
                        .complete(key.as_deref().unwrap(), "editor acknowledged write")
                        .map_err(ToolError::Workspace)
                        .and_then(|_| show(format!("Editor buffer written: {path}")))
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(denied(
                        "the editor declined or could not confirm the file operation",
                    ))
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        self.requests.0.lock().unwrap().remove(&request_id);
        result
    }
}

pub(crate) fn relative_path(path: &str) -> Result<String, String> {
    if path.is_empty() || path.len() > 4_096 || path.contains(['\\', ':', '\0']) {
        return Err("invalid editor path".into());
    }
    let mut clean = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(name) => clean.push(name.to_str().ok_or("invalid editor path")?),
            _ => return Err("invalid editor path".into()),
        }
    }
    if clean.is_empty() {
        return Err("invalid editor path".into());
    }
    Ok(clean.join("/"))
}

#[derive(serde::Serialize, Deserialize)]
struct PlanEntry {
    content: String,
    priority: Priority,
    status: Status,
}
#[derive(serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Priority {
    High,
    Medium,
    Low,
}
#[derive(serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    InProgress,
    Completed,
}
