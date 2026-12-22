//! Model proposals for existing agent definitions. The dispatcher binds the
//! approval to this exact snapshot and the controller commits conditionally.

use crate::agent_definition_change::{AgentDefinitionPatch, PreparedAgentDefinitionChange};
use crate::agents::{AgentDefinition, AgentScope, StoredAgentDefinition};
use crate::auth::Role;
use crate::effect::effect_key;
use crate::model_routing::PhaseTarget;
use crate::run_context::{RunContext, RunKind};
use crate::tool_permissions::{PermissionSet, StoredPolicy, ToolPermission};
use crate::tools::{InteractionContext, ToolError, ToolResult};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const EDIT: &str = "agent_edit";
pub(crate) const DELETE: &str = "agent_delete";
pub(crate) const TOOLS: [&str; 2] = [EDIT, DELETE];

/// The batch rule for install proposals, in this domain's words: the agent
/// loop refuses a batched exact call so the operator reviews one proposal.
pub(crate) const INSTALL_BATCH_REFUSED: &str = "Other calls in this turn were handled normally; this install proposal did not run. Send just one request_install call with no other tool calls in your next model turn so the operator can review that exact proposal.";

pub(crate) fn is_tool(tool: &str) -> bool {
    TOOLS.contains(&tool)
}

pub(crate) fn exact_approval(tool: &str) -> bool {
    is_tool(tool)
        || tool == crate::chat_agent_create::NAME
        || tool == crate::sandbox_install::NAME
        || crate::extension_change_tool::is_tool(tool)
}

pub(crate) fn schema(tool: &str) -> Value {
    let mut fields = json!({
        "name":{"type":"string"},
        "scope":{"type":"string","enum":["project","global"]},
    });
    if tool == EDIT {
        fields["system_prompt"] = json!({"type":"string"});
        fields["soul_md"] = json!({"type":"string"});
        fields["model"] = json!({"type":"string","description":"Use route:<key>, <provider>/<model-id>, or an empty string to clear. The provider can be its ID or case-insensitive display name, e.g. Anthropic/claude-opus-5-5. Use provider_models_list for valid choices."});
        let phase = json!({"anyOf":[
            {"type":"object","additionalProperties":false,"required":["route"],"properties":{"route":{"type":"string"}}},
            {"type":"object","additionalProperties":false,"required":["provider_id","model"],"properties":{"provider_id":{"type":"string"},"model":{"type":"string"}}},
            {"type":"null"}
        ]});
        fields["planner_model"] = phase.clone();
        fields["editor_model"] = phase;
        let permission = json!({"type":"string","enum":["allow","ask","deny"]});
        let mut ordered =
            json!({"tool":{"type":"string"},"permission":permission,"literal":{"type":"boolean"}});
        for name in [
            "project", "path", "command", "host", "server", "name", "skill", "agent",
        ] {
            ordered[name] = json!({"type":"string"});
        }
        fields["permissions"] = json!({
            "type":"object","additionalProperties":false,"required":["default","rules"],
            "properties":{
                "default":permission,"order":{"type":"string","enum":["legacy","last_match"]},
                "rules":{"type":"array","items":{"anyOf":[
                    {"type":"object","additionalProperties":false,"required":["pattern","permission"],
                     "properties":{"pattern":{"type":"string"},"permission":permission}},
                    {"type":"object","additionalProperties":false,"required":["tool","permission"],
                     "properties":ordered}
                ]}}
            }
        });
    }
    json!({
        "name":tool,
        "description":if tool == EDIT {
            "Propose changes to an existing named agent's prompts or model choices. This must be the only tool call in the model turn; an operator approves the exact proposal. Omitted fields keep their saved values. To replace the full Allow/Ask/Deny policy for the agent name across projects, send permissions in a separate call with only name and scope; a signed-in Admin or Owner must approve it. This does not change capability allowlists or project policies."
        } else {
            "Propose deletion of an existing named agent. This must be the only tool call in the model turn; an operator approves the exact deletion. Agents that are in use cannot be deleted."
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyEdit {
    name: String,
    scope: Scope,
    #[serde(deserialize_with = "policy_input")]
    permissions: PermissionSet,
}

fn policy_input<'de, D: serde::Deserializer<'de>>(input: D) -> Result<PermissionSet, D::Error> {
    let value = Value::deserialize(input)?;
    parse_policy(&value).ok_or_else(|| serde::de::Error::custom("invalid agent policy"))
}

fn parse_policy(value: &Value) -> Option<PermissionSet> {
    // The shared type accepts null for optional matchers and can ignore
    // unknown top-level fields. Do not let a proposal drop either silently.
    if value
        .as_object()?
        .iter()
        .any(|(k, v)| !matches!(k.as_str(), "default" | "order" | "rules") || v.is_null())
        || value.get("rules")?.as_array()?.iter().any(|rule| {
            rule.as_object()
                .is_none_or(|fields| fields.values().any(Value::is_null))
        })
    {
        return None;
    }
    let set: PermissionSet = serde_json::from_value(value.clone()).ok()?;
    set.validate().ok()?;
    Some(set)
}

/// Decide the role at the store, not from arguments or a caller's claim
/// about the proposal. A missing or malformed preview cannot be approved.
pub(crate) fn approval_role(tool: &str, preview: Option<&Value>) -> Result<Role, String> {
    if crate::extension_change_tool::is_tool(tool) {
        return crate::extension_change_tool::approval_role(tool, preview);
    }
    if tool == crate::sandbox_install::NAME {
        return install_approval_role(preview);
    }
    let invalid = || "The approval does not have a valid exact preview.".to_string();
    let preview = preview.and_then(Value::as_object).ok_or_else(invalid)?;
    let field = |key: &str| preview.get(key).unwrap_or(&Value::Null);
    let valid_revision = field("before_revision").as_str().is_some_and(|revision| {
        revision.len() == 64
            && revision
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    });
    let valid_scope = match field("scope").as_str() {
        Some("global") => preview.get("project_id").is_some_and(Value::is_null),
        Some("project") => field("project_id")
            .as_str()
            .is_some_and(|id| !id.trim().is_empty()),
        _ => false,
    };
    if field("kind") != tool
        || !valid_scope
        || !valid_revision
        || field("name")
            .as_str()
            .is_none_or(|name| name.trim().is_empty())
    {
        return Err(invalid());
    }
    let before = preview.get("before").ok_or_else(invalid)?;
    let after = preview.get("after").ok_or_else(invalid)?;
    if let Some(scope) = preview.get("policy_scope") {
        let valid = |value: &Value, require_saved: bool| {
            let saved = value.get("saved").and_then(Value::as_bool);
            value.as_object().is_some_and(|obj| obj.len() == 2)
                && (!require_saved || saved == Some(true))
                && value
                    .get("policy")
                    .and_then(parse_policy)
                    .is_some_and(|policy| match saved {
                        Some(true) => true,
                        Some(false) => policy == PermissionSet::new(ToolPermission::Deny),
                        None => false,
                    })
        };
        if tool == EDIT
            && scope == "agent_name"
            && preview.len() == 8
            && valid(before, false)
            && valid(after, true)
        {
            return Ok(Role::Admin);
        }
        return Err(invalid());
    }
    let definition = |value: &Value| {
        value.as_object().is_some_and(|obj| {
            obj.len() == 5
                && ["system_prompt", "soul_md", "model"]
                    .into_iter()
                    .all(|key| obj.get(key).is_some_and(Value::is_string))
                && ["planner_model", "editor_model"].into_iter().all(|key| {
                    obj.get(key).is_some_and(|phase| {
                        serde_json::from_value::<Option<PhaseTarget>>(phase.clone()).is_ok()
                    })
                })
        })
    };
    if preview.len() == 7
        && definition(before)
        && match tool {
            EDIT => definition(after),
            DELETE => after.is_null(),
            _ => false,
        }
    {
        return Ok(Role::Operator);
    }
    Err(invalid())
}

/// The install preview `sandbox_install::prepare` stages: one exact package on
/// one named workstation, resolved to the bytes that will run. A missing,
/// widened, unpinned or redacted preview cannot be approved; a valid one needs
/// a signed-in Operator, the same as agent-definition changes. The shape stays
/// in lockstep with the panel review in `web/src/lib/agentChangeReview.js`.
fn install_approval_role(preview: Option<&Value>) -> Result<Role, String> {
    let invalid = || "The approval does not have a valid exact preview.".to_string();
    let preview = preview.and_then(Value::as_object).ok_or_else(invalid)?;
    let field = |key: &str| preview.get(key).unwrap_or(&Value::Null);
    let keys = [
        "kind",
        "source",
        "name",
        "version",
        "reason",
        "project",
        "agent",
        "workstation",
        "resolved",
    ];
    let nonblank = |key: &str| {
        field(key)
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
    };
    let coordinates_match = ["source", "name", "version"].iter().all(|key| {
        field("resolved")
            .get(*key)
            .is_some_and(|value| value == field(key))
    });
    if preview.len() != keys.len()
        || !keys.iter().all(|key| preview.contains_key(*key))
        || field("kind").as_str() != Some(crate::sandbox_install::NAME)
        || !matches!(
            field("source").as_str(),
            Some("npm" | "pypi" | "crates.io" | "playwright" | "catalog")
        )
        || ![
            "name",
            "version",
            "reason",
            "project",
            "agent",
            "workstation",
        ]
        .iter()
        .all(|key| nonblank(key))
        || !field("resolved")
            .as_object()
            .is_some_and(|resolved| !resolved.is_empty())
        || !coordinates_match
        || serde_json::to_string(preview)
            .map_err(|_| invalid())?
            .to_ascii_lowercase()
            .contains("[redacted")
    {
        return Err(invalid());
    }
    Ok(Role::Operator)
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
    if !context_allowed(run) {
        return Ok(false);
    }
    let specialist = run.profile().is_some_and(|profile| profile.specialist());
    if run.kind() == RunKind::Chat && !specialist {
        // General chat is the orchestrator's: agent changes show by default
        // under the policy it runs with, and every call keeps its exact
        // approval. Specialist profiles keep the explicit-rule requirement.
        return Ok(chat_default(run, tool));
    }
    Ok(run
        .permissions()
        .ok_or("Agent change policies are unavailable.")?
        .get(run.agent())?
        .advertises_agent_change(run.project().unwrap(), tool))
}

/// General chat advertises agent changes when the policy the agent runs with
/// advertises the tool. Under the default allow-all this is always true; an
/// explicit Deny hides it. Specialist profiles and card or child runs keep
/// the explicit-rule requirement.
pub(crate) fn chat_default(run: &RunContext<'_>, tool: &str) -> bool {
    if run.kind() != RunKind::Chat
        || run.workspace_read_only()
        || run.profile().is_some_and(|profile| profile.specialist())
    {
        return false;
    }
    let project = run.project().unwrap_or_default();
    run.permissions().is_some_and(|store| {
        store
            .get(run.agent())
            .is_ok_and(|set| set.advertises(project, tool))
    })
}

/// The tool-layer proposer scope rule shared with `extension_change_tool`:
/// the recorded orchestrator proposes through the recorded chat context on
/// any turn; a project agent only within its own project. Everything else
/// is refused.
pub(crate) fn check_actor(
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
    // Orchestrator chat proposes through the recorded chat context, on any
    // turn: the global identity is the actor there, not a project agent.
    if run.kind() == RunKind::Chat
        && interaction.card_id.is_none()
        && c.agents
            .global()
            .map(|global| global.name == run.agent())
            .unwrap_or(false)
    {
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
    change: Change,
    pub preview: Value,
}

#[derive(Debug)]
enum Change {
    Definition(PreparedAgentDefinitionChange),
    Policy {
        target: StoredAgentDefinition,
        before: StoredPolicy,
        after: PermissionSet,
    },
}

pub(crate) fn prepare(
    tool: &str,
    args: &Value,
    run: &RunContext<'_>,
    interaction: Option<InteractionContext<'_>>,
    actor: Option<&AgentDefinition>,
) -> Result<Proposal, String> {
    let interaction = interaction.ok_or("Agent changes require the live controller.")?;
    let (target, patch, policy) = match tool {
        EDIT if args.get("permissions").is_some() => {
            let edit: PolicyEdit = serde_json::from_value(args.clone()).map_err(|_| {
                "Invalid agent policy edit. Send only name, scope and a valid permissions object."
            })?;
            (
                Target {
                    name: edit.name,
                    scope: edit.scope,
                },
                None,
                Some(edit.permissions),
            )
        }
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
                None,
            )
        }
        DELETE => (
            serde_json::from_value(args.clone()).map_err(|_| "Invalid agent deletion target.")?,
            None,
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
    // Prompt text enters the preview for display only: redact credential-like
    // values so the approval never carries a secret, the promise agent_show
    // makes.
    let fields = |def: &AgentDefinition| {
        json!({
            "system_prompt":crate::traces::TraceStore::redact(&def.system_prompt),
            "soul_md":crate::traces::TraceStore::redact(&def.soul_md),
            "model":def.model,
            "planner_model":def.planner_model, "editor_model":def.editor_model
        })
    };
    let (label, project_id) = match &scope {
        AgentScope::Global => ("global", None),
        AgentScope::Project(id) => ("project", Some(id)),
    };
    let (change, preview) = if let Some(after) = policy {
        let definition = c.stored_agent_for_change(&target.name, &scope)?;
        c.agents.with_named_policy_target(&definition, || Ok(()))?;
        let before = c.permissions.stored_policy(&target.name)?;
        let preview = json!({
            "kind":tool, "scope":label, "project_id":project_id, "name":target.name,
            "before_revision":before.revision(&definition.generation), "policy_scope":"agent_name",
            "before":before.preview(), "after":{"saved":true,"policy":after}
        });
        (
            Change::Policy {
                target: definition,
                before,
                after,
            },
            preview,
        )
    } else {
        let change = match patch {
            Some(patch) => c.prepare_agent_definition_update(&target.name, &scope, patch)?,
            None => c.prepare_agent_definition_delete(&target.name, &scope)?,
        };
        let preview = json!({
            "kind":tool, "scope":label, "project_id":project_id, "name":target.name,
            "before_revision":crate::types::revision_of(change.revision().as_bytes()),
            "before":fields(change.expected()), "after":change.next().map(fields)
        });
        (Change::Definition(change), preview)
    };
    let is_policy = matches!(&change, Change::Policy { .. });
    fn all_strings(value: &Value, check: &impl Fn(&str) -> bool) -> bool {
        match value {
            Value::String(s) => check(s),
            Value::Object(obj) => obj.values().all(|v| all_strings(v, check)),
            Value::Array(rows) => rows.iter().all(|v| all_strings(v, check)),
            _ => true,
        }
    }
    let unsafe_preview = || {
        "The exact approval preview contains text recognized as a secret. Use the operator's agent settings instead.".to_string()
    };
    if !all_strings(&preview, &|text| {
        if is_policy {
            !text.to_ascii_lowercase().contains("[redacted")
        } else {
            // The definition preview redacts prompt fields for display, and
            // redacted text is a fixed point of redact(), so idempotence is
            // the check that applies there.
            crate::traces::TraceStore::redact(text) == text
        }
    }) || (is_policy
        && c.event_log
            .preview_has_credentials(&preview)
            .map_err(|_| "The controller could not check the policy preview for secrets.")?)
    {
        return Err(unsafe_preview());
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
    let target = match &proposal.change {
        Change::Definition(change) => change.expected(),
        Change::Policy { target, .. } => &target.definition,
    };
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
        .into_record()
        .intent_id
        != intent
    {
        return Err(ToolError::Workspace(
            "The agent change was not replayed.".into(),
        ));
    }
    match &proposal.change {
        Change::Definition(change) => c.execute_agent_definition_change(change),
        Change::Policy {
            target,
            before,
            after,
        } => c
            .permissions
            .replace_named_policy(&c.agents, target, before, after),
    }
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
