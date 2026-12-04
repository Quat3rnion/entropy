//! Prepare controller intents from operator chat without executing them.

use crate::slash_commands::{self, CommandAction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum OrchestratorAction {
    None,
    SetGoal(String),
    Dispatch,
    Pause,
    Cancel,
    ReadyCard(String),
    CreateCard {
        title: String,
        body: String,
        priority: i32,
    },
    RunTool {
        name: String,
        arguments: Value,
    },
    AskApproval {
        id: String,
    },
    UnknownCommand(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub text: String,
    pub commands: Vec<String>,
    pub skills: Vec<String>,
    pub tool_calls: Vec<String>,
    /// Repository-relative guidance paths, plus `<state>/AGENTS.md` if present.
    #[serde(default)]
    pub instructions: Vec<String>,
    pub actions: Vec<OrchestratorAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Provider/model that produced `text`, when a model answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Controller-side failure, such as no configured model or a failed call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The model's reasoning, kept apart from the answer when the provider
    /// reports it (reasoning fields, thinking blocks or <think> tags).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Context occupancy at the answer's latest model request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<crate::usage::ContextSnapshot>,
}

/// Prepare an operator message. The controller must authorize and apply any intents.
pub fn prepare(
    input: &str,
    available_skills: &[String],
    available_tools: &[String],
) -> ChatResponse {
    prepare_for_platform(input, available_skills, available_tools, Default::default())
}

pub(crate) fn prepare_for_platform(
    input: &str,
    available_skills: &[String],
    available_tools: &[String],
    platform: crate::platform::PlatformCapabilities,
) -> ChatResponse {
    let mut response = ChatResponse {
        text: input.into(),
        commands: Vec::new(),
        skills: Vec::new(),
        tool_calls: Vec::new(),
        instructions: Vec::new(),
        actions: Vec::new(),
        message_index: None,
        session_id: None,
        model: None,
        error: None,
        thinking: None,
        context: None,
    };

    let command = input.trim_start();
    if command.starts_with('/') {
        let name = command.split_whitespace().next().unwrap_or(command);
        match slash_commands::parse(command) {
            Ok(command) => {
                let outcome = slash_commands::evaluate(command, None);
                response.text = outcome.response;
                response.commands.push(name.into());
                response.actions.push(match outcome.action {
                    CommandAction::None => OrchestratorAction::None,
                    CommandAction::SetGoal(goal) => OrchestratorAction::SetGoal(goal),
                    CommandAction::Stop => OrchestratorAction::Cancel,
                    CommandAction::Dispatch => OrchestratorAction::Dispatch,
                    CommandAction::Compact(method, focus) => OrchestratorAction::RunTool {
                        name: "compact".into(),
                        arguments: json!({ "method": method, "focus": focus }),
                    },
                    CommandAction::Shake(target) => OrchestratorAction::RunTool {
                        name: "shake".into(),
                        arguments: json!({ "target": target }),
                    },
                });
            }
            Err(error) => {
                if !slash_commands::catalog()
                    .iter()
                    .any(|&(command, _)| command == name)
                {
                    response
                        .actions
                        .push(OrchestratorAction::UnknownCommand(name.into()));
                }
                response.text = error;
                return response;
            }
        }
    }
    prepare_references(
        input,
        available_skills,
        available_tools,
        platform,
        &mut response,
    );
    response
}

fn prepare_references(
    input: &str,
    available_skills: &[String],
    available_tools: &[String],
    platform: crate::platform::PlatformCapabilities,
    response: &mut ChatResponse,
) {
    let mut rest = input;
    while let Some(start) = rest.find(['$', '@']) {
        let offset = input.len() - rest.len() + start;
        let previous = input[..offset].chars().next_back();
        let marker = rest.as_bytes()[start];
        rest = &rest[start + 1..];
        if previous.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-')) {
            continue;
        }

        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .unwrap_or(rest.len());
        if end == 0 {
            continue;
        }
        let (name, suffix) = rest.split_at(end);
        rest = suffix;

        if marker == b'$' {
            if available_skills.iter().any(|skill| skill == name) {
                response.skills.push(name.into());
            } else {
                add_notice(
                    &mut response.text,
                    &format!("Skill ${name} is unavailable."),
                );
            }
            continue;
        }

        let available =
            platform.allows_tool(name) && available_tools.iter().any(|tool| tool == name);
        if !available {
            let notice = match platform.check_tool(name) {
                Err(error) => {
                    if input.trim_start().starts_with(&format!("@{name}")) {
                        response.error = Some(error.clone());
                    }
                    error
                }
                Ok(()) => format!("Tool @{name} is unavailable."),
            };
            add_notice(&mut response.text, &notice);
        }

        // Consume one complete object before scanning for more references.
        // A malformed object has no reliable end, so do not scan it for intents.
        let suffix = rest.trim_start();
        let arguments = if suffix.starts_with('{') {
            let mut values = serde_json::Deserializer::from_str(suffix).into_iter::<Value>();
            match values.next() {
                Some(Ok(arguments)) => {
                    rest = &suffix[values.byte_offset()..];
                    arguments
                }
                _ => {
                    add_notice(
                        &mut response.text,
                        &format!("Invalid JSON arguments for @{name}."),
                    );
                    break;
                }
            }
        } else {
            json!({})
        };

        if available {
            response.tool_calls.push(name.into());
            response.actions.push(OrchestratorAction::RunTool {
                name: name.into(),
                arguments,
            });
        }
    }
}

fn add_notice(text: &mut String, notice: &str) {
    text.push('\n');
    text.push_str(notice);
}
