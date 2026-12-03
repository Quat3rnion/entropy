//! Parse operator commands without accessing the controller or session state.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Goal(String),
    Plan(String),
    Recipe(String),
    Compact {
        focus: Option<String>,
        method: Option<String>,
    },
    Shake {
        target: String,
    },
    Clear,
    Stop,
    Dispatch,
    Status,
    Usage,
    Skills,
    Mcp,
    Tools,
    Diff,
    Undo,
    Redo,
    Review,
    Doctor,
    Help,
}

/// An intent for the caller to apply. Evaluation does not execute these actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandAction {
    None,
    SetGoal(String),
    Stop,
    Dispatch,
    /// Compaction method and optional focus.
    Compact(String, Option<String>),
    Shake(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutcome {
    pub handled: bool,
    pub response: String,
    pub action: CommandAction,
}

const CATALOG: &[(&str, &str)] = &[
    ("/goal", "Set a persistent goal: /goal <text>"),
    ("/plan", "Request a plan: /plan <text>"),
    ("/recipe", "Run a recipe: /recipe NAME [JSON parameters]"),
    ("/compact", "Request context compaction: /compact [focus]"),
    (
        "/shake",
        "Request context removal: /shake [elide|images|thinking]",
    ),
    ("/clear", "Request a context reset"),
    ("/stop", "Request a stop"),
    ("/dispatch", "Request a dispatch tick"),
    ("/status", "Show session status"),
    ("/usage", "Show usage"),
    ("/skills", "List available skills"),
    ("/mcp", "List MCP servers"),
    ("/tools", "List available tools"),
    ("/diff", "Show the current diff"),
    (
        "/undo",
        "Restore the most recent agent turn in a recorded chat",
    ),
    ("/redo", "Cancel the last undo in a recorded chat"),
    ("/review", "Request a review"),
    ("/doctor", "Show diagnostics"),
    ("/help", "List slash commands"),
];

pub fn catalog() -> Vec<(&'static str, &'static str)> {
    CATALOG.to_vec()
}

pub fn parse(input: &str) -> Result<SlashCommand, String> {
    use SlashCommand::*;

    if !input.starts_with('/') {
        return Err("Slash commands must start with '/'.".into());
    }
    let (name, args) = split_word(input);
    let text = || (!args.is_empty()).then(|| args.to_owned());
    let command = match name {
        "/goal" => return text().map(Goal).ok_or_else(|| "Usage: /goal <text>".into()),
        "/plan" => return text().map(Plan).ok_or_else(|| "Usage: /plan <text>".into()),
        "/recipe" => {
            return text()
                .map(Recipe)
                .ok_or_else(|| "Usage: /recipe NAME [JSON parameters]".into())
        }
        "/compact" => {
            return Ok(Compact {
                focus: text(),
                method: Some("soft".into()),
            });
        }
        "/shake" => {
            let target = match args {
                "" | "elide" => "elide",
                "images" | "thinking" => args,
                _ => return Err("Usage: /shake [elide|images|thinking]".into()),
            };
            return Ok(Shake {
                target: target.into(),
            });
        }
        "/clear" => Clear,
        "/stop" => Stop,
        "/dispatch" => Dispatch,
        "/status" => Status,
        "/usage" => Usage,
        "/skills" => Skills,
        "/mcp" => Mcp,
        "/tools" => Tools,
        "/diff" => Diff,
        "/undo" => Undo,
        "/redo" => Redo,
        "/review" => Review,
        "/doctor" => Doctor,
        "/help" => Help,
        _ => {
            let available = CATALOG.iter().map(|&(name, _)| name).collect::<Vec<_>>();
            return Err(format!(
                "Unknown slash command {name:?}. Available commands: {}.",
                available.join(", ")
            ));
        }
    };
    if !args.is_empty() {
        return Err(format!("{name} does not take arguments."));
    }
    Ok(command)
}

fn split_word(input: &str) -> (&str, &str) {
    let (word, rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    (word, rest.trim())
}

pub fn evaluate(command: SlashCommand, current_goal: Option<&str>) -> CommandOutcome {
    use SlashCommand::*;

    let (response, action) = match command {
        Goal(text) => (
            format!("Goal update requested: {text}"),
            CommandAction::SetGoal(text),
        ),
        Plan(text) => (
            format!("The controller must generate a plan for: {text}"),
            CommandAction::None,
        ),
        Recipe(_) => (
            "The controller must start a recipe card.".into(),
            CommandAction::None,
        ),
        Compact { focus, method } => {
            let method = method.unwrap_or_else(|| "soft".into());
            (
                format!("Compaction requested: {method}."),
                CommandAction::Compact(method, focus),
            )
        }
        Shake { target } => (
            format!("Context removal requested: {target}."),
            CommandAction::Shake(target),
        ),
        Stop => ("Stop requested.".into(), CommandAction::Stop),
        Dispatch => ("Dispatch tick requested.".into(), CommandAction::Dispatch),
        Clear => (
            "The controller must reset the session context.".into(),
            CommandAction::None,
        ),
        Status => {
            let response = "The controller must provide session status.";
            let response = match current_goal {
                Some(goal) => format!("{response} Current goal: {goal}"),
                None => response.into(),
            };
            (response, CommandAction::None)
        }
        Usage => controller_data("usage data"),
        Skills => controller_data("available skills"),
        Mcp => controller_data("MCP server details"),
        Tools => controller_data("available tools"),
        Diff => controller_data("the current diff"),
        Undo | Redo => controller_data("chat rewind"),
        Review => controller_data("review results"),
        Doctor => controller_data("diagnostics"),
        Help => {
            let help = CATALOG
                .iter()
                .map(|&(name, description)| format!("{name}: {description}"))
                .collect::<Vec<_>>()
                .join("\n");
            (help, CommandAction::None)
        }
    };
    CommandOutcome {
        handled: true,
        response,
        action,
    }
}

fn controller_data(data: &str) -> (String, CommandAction) {
    (
        format!("The controller must provide {data}."),
        CommandAction::None,
    )
}
