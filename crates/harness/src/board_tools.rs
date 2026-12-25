//! Model-facing board commands. Authority and attribution come from the run.

use crate::board::{Card, CardStatus};
use crate::tools::{ToolContext, ToolError, ToolResult, ToolRun};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WriteTool {
    Create,
    Update,
    Comment,
    Move,
    Ready,
    Link,
    Archive,
}

pub(crate) const WRITE_TOOLS: [WriteTool; 7] = {
    use WriteTool::*;
    [Create, Update, Comment, Move, Ready, Link, Archive]
};

impl WriteTool {
    pub fn find(name: &str) -> Option<Self> {
        WRITE_TOOLS.into_iter().find(|tool| tool.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "board_create_card",
            Self::Update => "board_update_card",
            Self::Comment => "board_comment",
            Self::Move => "board_move_card",
            Self::Ready => "board_ready_card",
            Self::Link => "board_link",
            Self::Archive => "board_archive_card",
        }
    }

    pub fn requires_ask_by_default(self, args: &Value) -> bool {
        self.move_requires_ask(args["status"].as_str())
    }

    pub(crate) fn move_requires_ask(self, status: Option<&str>) -> bool {
        matches!(self, Self::Ready | Self::Archive)
            || (self == Self::Move && status == Some("canceled"))
    }

    pub fn proposal(self) -> bool {
        matches!(self, Self::Create | Self::Comment)
    }

    pub fn schema(self) -> Value {
        let id = json!({"type":"string","description":"Full card ID or unique prefix in this project, e.g. card-986c2eec or 986c2eec. Use board_inspect to find cards."});
        let mut fields = json!({
            "title":{"type":"string","maxLength":256},
            "goal":{"type":"string","maxLength":8192},
            "priority":{"type":"integer","minimum":i32::MIN,"maximum":i32::MAX,"description":"Higher numbers sort first; default 0"},
            "acceptance_checks":{"type":"array","items":{"type":"string"},"maxItems":32},
            "labels":{"type":"array","items":{"type":"string"},"maxItems":32}
        });
        let (description, properties, required) = match self {
            Self::Create => {
                fields["parent_id"] = id;
                fields["allow_duplicate"] = json!({"type":"boolean","default":false,"description":"Set true only after confirming this is distinct work. Without it a matching or very similar open title returns the existing cards instead of creating a draft."});
                ("Create a draft in this project. Check same or similar open cards before retrying with allow_duplicate. To file a child that waits on its parent, include parent_id. In plan mode omit parent_id: the draft is a proposal.", fields, json!(["title"]))
            }
            Self::Update => {
                fields["card_id"] = id;
                fields["clear"] = json!({"type":"array","items":{"type":"string","enum":["acceptance_checks","labels"]},"description":"Remove all entries of these lists. An empty list in the list field changes nothing."});
                ("Edit fields of a card with no running attempt. Omit fields to keep their values. This does not move the card.", fields, json!(["card_id"]))
            }
            Self::Comment => ("Add a card history comment. In plan mode it is a proposal.", json!({"card_id":id,"text":{"type":"string","maxLength":8192}}), json!(["card_id","text"])),
            Self::Move => ("Move an idle card to a status from its allowed_moves. To discard a draft, triage, or todo card, use canceled here or use board_archive_card; do not ready it first. Cancel needs approval by default. For ready use board_ready_card. Never complete a card or start an attempt.", json!({"card_id":id,"status":{"type":"string","enum":["paused","canceled","blocked","review"]}}), json!(["card_id","status"])),
            Self::Ready => ("Move a card to ready if ready is in its allowed_moves. This can let the dispatcher start work. Needs approval by default.", json!({"card_id":id}), json!(["card_id"])),
            Self::Link => ("Add or remove a dependency of an idle card. The card waits for the dependency to close. Both cards must be in this project.", json!({"card_id":id,"dependency_id":id,"action":{"type":"string","enum":["add","remove"]}}), json!(["card_id","dependency_id","action"])),
            Self::Archive => ("Archive an idle card if archived is in its allowed_moves. Needs approval by default.", json!({"card_id":id}), json!(["card_id"])),
        };
        json!({
            "name": self.name(),
            "description": description,
            "input_schema": {
                "type": "object", "properties": properties,
                "required": required, "additionalProperties": false
            }
        })
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Edit {
    pub title: Option<String>,
    pub goal: Option<String>,
    pub priority: Option<i32>,
    pub acceptance_checks: Option<Vec<String>>,
    pub labels: Option<Vec<String>>,
}

impl Edit {
    fn validate(&self) -> Result<(), String> {
        if let Some(title) = &self.title {
            text("title", title, 256)?;
        }
        if let Some(goal) = &self.goal {
            if goal.len() > 8192 || crate::delegation::has_card_marker(goal) {
                return Err("goal is too long or starts with a reserved card marker".into());
            }
        }
        for (field, items, limit) in [
            ("acceptance_checks", &self.acceptance_checks, 1024),
            ("labels", &self.labels, 64),
        ] {
            if let Some(items) = items {
                if items.len() > 32 {
                    return Err(format!("{field} accepts at most 32 items"));
                }
                for item in items {
                    text(field, item, limit)?;
                }
            }
        }
        if self.labels.as_ref().is_some_and(|labels| {
            labels
                .iter()
                .any(|label| label.trim().eq_ignore_ascii_case("proposal"))
        }) {
            return Err("proposal is a reserved label set by plan mode".into());
        }
        if self.title.is_none()
            && self.goal.is_none()
            && self.priority.is_none()
            && self.acceptance_checks.is_none()
            && self.labels.is_none()
        {
            return Err("provide at least one card field".into());
        }
        Ok(())
    }
}

fn text(field: &str, value: &str, max: usize) -> Result<(), String> {
    if value.trim().is_empty() || value.len() > max {
        return Err(format!(
            "{field} must not be empty and must be at most {max} bytes"
        ));
    }
    Ok(())
}

pub(crate) enum Command {
    Create {
        edit: Edit,
        parent: Option<String>,
        allow_duplicate: bool,
    },
    Update {
        card: String,
        edit: Edit,
    },
    Comment {
        card: String,
        text: String,
    },
    Move {
        card: String,
        to: CardStatus,
        tool: WriteTool,
    },
    Link {
        card: String,
        dependency: String,
        remove: bool,
    },
}

impl Command {
    pub fn parse(tool: WriteTool, args: &Value) -> Result<Self, String> {
        use WriteTool::*;
        let keys: &[&str] = match tool {
            Create => &[
                "title",
                "goal",
                "priority",
                "acceptance_checks",
                "labels",
                "parent_id",
                "allow_duplicate",
            ],
            Update => &[
                "card_id",
                "title",
                "goal",
                "priority",
                "acceptance_checks",
                "labels",
                "clear",
            ],
            Comment => &["card_id", "text"],
            Move => &["card_id", "status"],
            Link => &["card_id", "dependency_id", "action"],
            Ready | Archive => &["card_id"],
        };
        let object = args.as_object().ok_or("expected a JSON object")?;
        for key in object.keys() {
            if !keys.contains(&key.as_str()) {
                return Err(if matches!(key.as_str(), "project" | "project_id") {
                    "The controller sets the board tool's project. Cross-project writes are not supported.".into()
                } else {
                    format!("unexpected argument '{key}'")
                });
            }
        }
        let string = |key| {
            let value = args[key]
                .as_str()
                .ok_or_else(|| format!("missing string '{key}'"))?;
            text(key, value, if key == "text" { 8192 } else { 256 })?;
            Ok::<String, String>(value.trim().into())
        };
        let edit = || {
            let mut edit: Edit = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
            // Some providers send every field, so an empty list changes nothing.
            edit.acceptance_checks.take_if(|items| items.is_empty());
            edit.labels.take_if(|items| items.is_empty());
            let clear: Option<Vec<String>> =
                serde_json::from_value(args["clear"].clone()).map_err(|e| e.to_string())?;
            for name in clear.unwrap_or_default() {
                let list = match name.as_str() {
                    "acceptance_checks" => &mut edit.acceptance_checks,
                    "labels" => &mut edit.labels,
                    _ => return Err("clear accepts acceptance_checks and labels".into()),
                };
                if list.as_ref().is_some_and(|items| !items.is_empty()) {
                    return Err(format!("send {name} or clear it, not both"));
                }
                *list = Some(Vec::new());
            }
            edit.validate()?;
            Ok::<Edit, String>(edit)
        };
        Ok(match tool {
            Create => Self::Create {
                edit: {
                    args["title"].as_str().ok_or("missing string 'title'")?;
                    edit()?
                },
                parent: args
                    .get("parent_id")
                    .map(|_| string("parent_id"))
                    .transpose()?,
                allow_duplicate: args
                    .get("allow_duplicate")
                    .map(|value| value.as_bool().ok_or("allow_duplicate must be a boolean"))
                    .transpose()?
                    .unwrap_or_default(),
            },
            Update => Self::Update {
                card: string("card_id")?,
                edit: edit()?,
            },
            Comment => Self::Comment {
                card: string("card_id")?,
                text: string("text")?,
            },
            Ready => Self::Move {
                card: string("card_id")?,
                to: CardStatus::Ready,
                tool,
            },
            Archive => Self::Move {
                card: string("card_id")?,
                to: CardStatus::Archived,
                tool,
            },
            Move => {
                let to = serde_json::from_value(args["status"].clone())
                    .map_err(|_| "expected a card status from allowed_moves")?;
                Self::Move {
                    card: string("card_id")?,
                    to,
                    tool,
                }
            }
            Link => Self::Link {
                card: string("card_id")?,
                dependency: string("dependency_id")?,
                remove: match args["action"].as_str() {
                    Some("add") => false,
                    Some("remove") => true,
                    _ => return Err("action must be add or remove".into()),
                },
            },
        })
    }

    pub fn cards(&self) -> [Option<&str>; 2] {
        match self {
            Self::Create { parent, .. } => [parent.as_deref(), None],
            Self::Update { card, .. } | Self::Comment { card, .. } | Self::Move { card, .. } => {
                [Some(card), None]
            }
            Self::Link {
                card, dependency, ..
            } => [Some(card), Some(dependency)],
        }
    }
}

pub(crate) fn call(
    tool: WriteTool,
    args: &Value,
    ctx: &ToolContext<'_>,
    run: Option<&ToolRun<'_>>,
    call_id: &str,
) -> Result<ToolResult, ToolError> {
    let command = Command::parse(tool, args).map_err(ToolError::BadArguments)?;
    let run = run.ok_or_else(|| {
        ToolError::EgressDenied("board writes require the permission-checked tool loop".into())
    })?;
    let project =
        ctx.services.project.as_deref().ok_or_else(|| {
            ToolError::EgressDenied("board writes require a project scope".into())
        })?;
    let board = ctx
        .board
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no board".into()))?;
    let controller = run.interaction.controller;
    let session = if let Some(id) = run.interaction.session_id {
        id.to_owned()
    } else if let Some(chat) = run.chat_session {
        controller
            .sessions
            .ensure_chat(
                chat,
                run.agent,
                project,
                run.chat_input,
                run.chat_attachments,
                ctx.services
                    .profile
                    .as_deref()
                    .map_or(crate::profiles::GENERAL, |p| &p.id),
            )
            .map_err(|e| ToolError::Workspace(e.to_string()))?
            .id
    } else {
        return Err(ToolError::EgressDenied(
            "board writes require a recorded session".into(),
        ));
    };
    let actor = crate::board::agent_writes::Actor {
        project,
        agent: run.agent,
        session: &session,
        proposal: run.plan_read_only,
    };
    let output = board
        .agent_write(&actor, command, tool.name(), call_id, args)
        .map_err(|err| ToolError::Workspace(err.to_string()))?;
    Ok(ToolResult {
        output,
        log_handle: None,
        revision: None,
    })
}

pub(crate) fn possible_move(status: CardStatus) -> bool {
    !matches!(status, CardStatus::Running | CardStatus::Done)
}

pub(crate) fn card_result(card: &Card, idle: bool) -> Value {
    let allowed: Vec<_> = card
        .status
        .move_targets()
        .iter()
        .copied()
        .filter(|status| idle && possible_move(*status))
        .collect();
    json!({"id":card.id,"status":card.status,"allowed_moves":allowed})
}
