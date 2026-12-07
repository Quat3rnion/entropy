//! Operator-approved creation from a single native Chat model call.

use crate::agents::{AgentDefinition, AgentScope};
use crate::controller::Controller;
use crate::effect::effect_key;
use crate::run_context::{RunContext, RunKind};
use crate::tools::{InteractionContext, ToolError, ToolResult};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const NAME: &str = "agent_create";
pub(crate) const CHAT_ONLY: &str = "Agent creation requires native recorded orchestrator Chat.";
pub(crate) const BATCH_REFUSED: &str =
    "Other calls in this turn were handled normally; this agent change did not run. Send just one agent_create, agent_edit, or agent_delete call with no other tool calls in your next model turn so the operator can review that exact proposal.";

pub(crate) fn schema() -> Value {
    json!({
        "name": NAME,
        "description": "Create a new agent in the current project or globally. This must be the only tool call in a native recorded orchestrator Chat turn. The operator must approve the exact definition once. This does not grant tools or a model.",
        "input_schema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "scope", "system_prompt"],
            "properties": {
                "name": {"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9._-]*$","maxLength":crate::agents::MAX_NAME_BYTES},
                "scope": {"type":"string","enum":["project","global"]},
                "system_prompt": {"type":"string"},
                "soul_md": {"type":"string"}
            }
        }
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Project,
    Global,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    name: String,
    scope: Scope,
    system_prompt: String,
    #[serde(default)]
    soul_md: String,
}

pub(crate) fn definition(args: &Value, project: &str) -> Result<AgentDefinition, String> {
    let input: Input =
        serde_json::from_value(args.clone()).map_err(|err| format!("Invalid agent: {err}"))?;
    crate::agents::validate_new_name(&input.name)?;
    if input.system_prompt.trim().is_empty() {
        return Err("The agent system prompt is required.".into());
    }
    Ok(AgentDefinition {
        name: input.name,
        scope: match input.scope {
            Scope::Project => AgentScope::Project(project.into()),
            Scope::Global => AgentScope::Global,
        },
        soul_md: input.soul_md,
        system_prompt: input.system_prompt,
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: Vec::new(),
    })
}

pub(crate) fn supports(run: &RunContext<'_>) -> bool {
    run.kind() == RunKind::Chat
        && run.agent_creation_message().is_some()
        && run.permissions().is_some()
        && run.session().is_some()
        && run.project().is_some()
        && !run.workspace_read_only()
}

// This path is not registered as a generic tool. The model loop must pass
// through the central policy and provide its consumed one-use approval.
pub(crate) fn execute(
    run: &RunContext<'_>,
    interaction: Option<InteractionContext<'_>>,
    args: &Value,
    call_site: &str,
    approved: bool,
) -> Result<ToolResult, ToolError> {
    let refused = || ToolError::EgressDenied(CHAT_ONLY.into());
    let project = run.project().ok_or_else(refused)?;
    let session = run.session().ok_or_else(refused)?;
    let interaction = interaction.ok_or_else(refused)?;
    if !supports(run)
        || !approved
        || interaction.card_id.is_some()
        || interaction.session_id != Some(session)
    {
        return Err(refused());
    }
    let controller = interaction.controller;
    let definition = definition(args, project).map_err(ToolError::Workspace)?;
    check_current_context(controller, project, session, run.agent())?;
    let key = effect_key(&[NAME, project, session, call_site, &args.to_string()]);
    // The recorded Chat turn holds its session lease and dispatches this tool
    // serially. An existing reservation is never executed again, even when
    // its outcome is unknown.
    if controller
        .effects
        .get(&key)
        .map_err(ToolError::Workspace)?
        .is_some()
    {
        return Err(ToolError::Workspace(
            "Agent creation was not replayed.".into(),
        ));
    }
    controller
        .effects
        .begin(&key, call_site)
        .map_err(ToolError::Workspace)?;
    let saved = controller
        .create_named_agent(&definition)
        .map_err(ToolError::Workspace)?;
    controller
        .effects
        .complete(&key, &saved.name)
        .map_err(|err| {
            ToolError::Workspace(format!(
                "The agent was created, but the effect receipt could not be saved: {err}"
            ))
        })?;
    Ok(ToolResult {
        output: json!({"name":saved.name,"scope":args["scope"]}).to_string(),
        log_handle: None,
        revision: None,
    })
}

pub(crate) fn check_current_context(
    controller: &Controller,
    project: &str,
    session: &str,
    agent: &str,
) -> Result<(), ToolError> {
    let current = controller
        .sessions
        .get(session)
        .map_err(|err| ToolError::Workspace(err.to_string()))?;
    if current.as_ref().is_none_or(|record| {
        record.project != project
            || record.profile_id != crate::profiles::GENERAL
            || record.parent_id.is_some()
            || record.card_id.is_some()
            || record.status != crate::sessions::SessionStatus::Running
    }) || controller
        .agents
        .global()
        .map_err(ToolError::Workspace)?
        .name
        != agent
    {
        return Err(ToolError::EgressDenied(CHAT_ONLY.into()));
    }
    if controller
        .board
        .project_settings(project)
        .map_err(|err| ToolError::Workspace(err.to_string()))?
        .plan_mode
    {
        return Err(ToolError::EgressDenied(
            "plan mode: read only (agent_create)".into(),
        ));
    }
    Ok(())
}
