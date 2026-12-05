//! Model proposals for existing agent definitions. The dispatcher binds the
//! approval to this exact snapshot and the controller commits conditionally.

use crate::agent_definition_change::{AgentDefinitionPatch, PreparedAgentDefinitionChange};
use crate::agents::{AgentDefinition, AgentScope};
use crate::effect::effect_key;
use crate::model_routing::PhaseTarget;
use crate::run_context::{RunContext, RunKind};
use crate::tools::{InteractionContext, ToolError, ToolResult};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const EDIT: &str = "agent_edit";
pub(crate) const DELETE: &str = "agent_delete";
pub(crate) const TOOLS: [&str; 2] = [EDIT, DELETE];

pub(crate) fn is_tool(tool: &str) -> bool {
    TOOLS.contains(&tool)
}

pub(crate) fn exact_approval(tool: &str) -> bool {
    is_tool(tool) || tool == crate::chat_agent_create::NAME
}

pub(crate) fn schema(tool: &str) -> Value {
    let mut fields = json!({
        "name":{"type":"string"},
        "scope":{"type":"string","enum":["project","global"]},
    });
    if tool == EDIT {
        fields["system_prompt"] = json!({"type":"string"});
        fields["soul_md"] = json!({"type":"string"});
        fields["model"] = json!({"type":"string","description":"Use route:<key>, <provider-id>/<model-id>, or an empty string to clear the saved choice."});
        let phase = json!({"anyOf":[
            {"type":"object","additionalProperties":false,"required":["route"],"properties":{"route":{"type":"string"}}},
            {"type":"object","additionalProperties":false,"required":["provider_id","model"],"properties":{"provider_id":{"type":"string"},"model":{"type":"string"}}},
            {"type":"null"}
        ]});
        fields["planner_model"] = phase.clone();
        fields["editor_model"] = phase;
    }
    json!({
        "name":tool,
        "description":if tool == EDIT {
            "Propose changes to an existing named agent's prompts or model choices. Omitted fields keep their saved values. Does not change tool access."
        } else {
            "Propose deletion of an existing named agent. Agents that are in use cannot be deleted."
        },
        "input_schema":{
            "type":"object","additionalProperties":false,
            "required":["name","scope"], "properties":fields
        }
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    name: String,
    scope: Scope,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Project,
    Global,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    name: String,
    scope: Scope,
    system_prompt: Option<String>,
    soul_md: Option<String>,
    model: Option<String>,
    #[serde(default, deserialize_with = "present_phase")]
    planner_model: Option<Option<PhaseTarget>>,
    #[serde(default, deserialize_with = "present_phase")]
    editor_model: Option<Option<PhaseTarget>>,
}

fn present_phase<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Option<PhaseTarget>>, D::Error> {
    Option::deserialize(input).map(Some)
}

fn context_allowed(run: &RunContext<'_>) -> bool {
    !run.workspace_read_only()
        && run.project().is_some()
        && run.session().is_some()
        && run.permissions().is_some()
        && matches!(
            run.kind(),
            RunKind::Chat | RunKind::Card | RunKind::DelegatedCard | RunKind::Child
        )
}

pub(crate) fn supports(run: &RunContext<'_>, tool: &str) -> Result<bool, String> {
    Ok(context_allowed(run)
        && (crate::chat_agent_create::supports(run)
            || run
                .permissions()
                .ok_or("Agent change policies are unavailable.")?
                .get(run.agent())?
                .advertises_agent_change(run.project().unwrap(), tool)))
}

fn check_actor(
    run: &RunContext<'_>,
    interaction: InteractionContext<'_>,
    actor: Option<&AgentDefinition>,
    scope: &AgentScope,
) -> Result<(), String> {
    if !context_allowed(run) || interaction.session_id != run.session() {
        return Err("Agent changes require a recorded, permission-checked model run.".into());
    }
    let project = run.project().unwrap();
    let c = interaction.controller;
    let session = c
        .sessions
        .get(run.session().unwrap())
        .map_err(|err| err.to_string())?;
    if session.as_ref().is_none_or(|record| {
        record.project != project || record.status != crate::sessions::SessionStatus::Running
    }) {
        return Err("The originating session is not running in this project.".into());
    }
    if c.board
        .project_settings(project)
        .map_err(|e| e.to_string())?
        .plan_mode
    {
        return Err("Plan mode cannot change agent definitions.".into());
    }
    if crate::chat_agent_create::supports(run) && interaction.card_id.is_none() {
        return crate::chat_agent_create::check_current_context(
            c,
            project,
            run.session().unwrap(),
            run.agent(),
        )
        .map_err(|err| err.to_string());
    }
    let project_scope = AgentScope::Project(project.into());
    if scope != &project_scope
        || !actor.is_some_and(|agent| agent.name == run.agent() && agent.scope == project_scope)
    {
        return Err("A project agent can only propose changes to agents in its project.".into());
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct Proposal {
    change: PreparedAgentDefinitionChange,
    pub preview: Value,
}

pub(crate) fn prepare(
    tool: &str,
    args: &Value,
    run: &RunContext<'_>,
    interaction: Option<InteractionContext<'_>>,
    actor: Option<&AgentDefinition>,
) -> Result<Proposal, String> {
    let interaction = interaction.ok_or("Agent changes require the live controller.")?;
    let (target, patch) = match tool {
        EDIT => {
            let edit: Edit =
                serde_json::from_value(args.clone()).map_err(|_| "Invalid agent edit fields.")?;
            let patch = AgentDefinitionPatch {
                system_prompt: edit.system_prompt,
                soul_md: edit.soul_md,
                model: edit.model,
                planner_model: edit.planner_model,
                editor_model: edit.editor_model,
            };
            (
                Target {
                    name: edit.name,
                    scope: edit.scope,
                },
                Some(patch),
            )
        }
        DELETE => (
            serde_json::from_value(args.clone()).map_err(|_| "Invalid agent deletion target.")?,
            None,
        ),
        _ => return Err("Unknown agent change.".into()),
    };
    let scope = match target.scope {
        Scope::Project => AgentScope::Project(run.project().ok_or("No current project.")?.into()),
        Scope::Global => AgentScope::Global,
    };
    check_actor(run, interaction, actor, &scope)?;
    let c = interaction.controller;
    let change = match patch {
        Some(patch) => c.prepare_agent_definition_update(&target.name, &scope, patch)?,
        None => c.prepare_agent_definition_delete(&target.name, &scope)?,
    };
    let fields = |def: &AgentDefinition| {
        json!({
            "system_prompt":def.system_prompt, "soul_md":def.soul_md, "model":def.model,
            "planner_model":def.planner_model, "editor_model":def.editor_model
        })
    };
    let (label, project_id) = match &scope {
        AgentScope::Global => ("global", None),
        AgentScope::Project(id) => ("project", Some(id)),
    };
    let before_revision = crate::types::revision_of(change.revision().as_bytes());
    let preview = json!({
        "kind":tool, "scope":label, "project_id":project_id, "name":target.name,
        "before_revision":before_revision, "before":fields(change.expected()),
        "after":change.next().map(fields)
    });
    let unredacted = |text: &str| {
        !text.to_ascii_lowercase().contains("[redacted")
            && crate::traces::TraceStore::redact(text) == text
    };
    let preview_safe = |value: &Value| {
        fn all_strings(value: &Value, check: &impl Fn(&str) -> bool) -> bool {
            match value {
                Value::String(s) => check(s),
                Value::Object(obj) => obj.values().all(|v| all_strings(v, check)),
                Value::Array(rows) => rows.iter().all(|v| all_strings(v, check)),
                _ => true,
            }
        }
        all_strings(value, &unredacted)
    };
    if !preview_safe(&preview) {
        return Err("The exact approval preview contains text recognized as a secret. Use the operator's agent settings instead.".into());
    }
    Ok(Proposal { change, preview })
}

pub(crate) fn execute(
    run: &RunContext<'_>,
    interaction: InteractionContext<'_>,
    actor: Option<&AgentDefinition>,
    proposal: &Proposal,
    call_site: &str,
    approved: bool,
) -> Result<ToolResult, ToolError> {
    if !approved {
        return Err(ToolError::EgressDenied(
            "The exact agent change was not approved.".into(),
        ));
    }
    let target = proposal.change.expected();
    check_actor(run, interaction, actor, &target.scope).map_err(ToolError::EgressDenied)?;
    let c = interaction.controller;
    let key = effect_key(&[
        "agent.definition.change",
        run.project().unwrap(),
        run.session().unwrap(),
        call_site,
    ]);
    // Claim the call slot, not the arguments. A prior reservation blocks
    // replay even if the model changed its arguments on a retried slot.
    let intent = format!("{call_site}:{}", uuid::Uuid::new_v4());
    if c.effects
        .begin(&key, &intent)
        .map_err(ToolError::Workspace)?
        .intent_id
        != intent
    {
        return Err(ToolError::Workspace(
            "The agent change was not replayed.".into(),
        ));
    }
    c.execute_agent_definition_change(&proposal.change)
        .map_err(ToolError::Workspace)?;
    c.effects.complete(&key, &target.name).map_err(|err| {
        ToolError::Workspace(format!(
            "The agent changed, but the effect receipt could not be saved: {err}"
        ))
    })?;
    Ok(ToolResult {
        output: json!({"name":target.name,"scope":proposal.preview["scope"],"operation":proposal.preview["kind"]}).to_string(),
        log_handle: None,
        revision: None,
    })
}
