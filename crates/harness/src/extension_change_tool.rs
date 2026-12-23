//! Model proposals for the extension catalog: skills, MCP server
//! registrations and plugins.
//!
//! Mirrors the agent-definition path in `agent_change_tool`: a proposal is
//! prepared against the exact current state, the approval binds to a digest
//! of the reviewed preview (never a moving ref), and the slice-1 lifecycle
//! commit revalidates the binding and fails closed. Proposer scopes follow
//! agent management: the recorded General orchestrator may propose global or
//! project scope; an explicitly granted project agent only within its own
//! project; everything else is refused. Staged extensions stay inert —
//! nothing is enabled, connected, trusted, granted or run.

use crate::agents::{AgentDefinition, AgentScope};
use crate::auth::Role;
use crate::browser_proxy::Destinations;
use crate::effect::effect_key;
use crate::extension_catalog::ExtensionScope;
use crate::extension_lifecycle::{
    McpChangeResult, PluginChangeResult, PreparedExtensionChange, SkillChangeResult, SkillSource,
};
use crate::run_context::RunContext;
use crate::tools::{InteractionContext, ToolError, ToolResult};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const ADD: &str = "skill_add";
pub(crate) const CREATE: &str = "skill_create";
pub(crate) const IMPORT: &str = "skill_import";
pub(crate) const REMOVE: &str = "skill_remove";
pub(crate) const MCP_ADD: &str = "mcp_add";
pub(crate) const MCP_REMOVE: &str = "mcp_remove";
pub(crate) const PLUGIN_ADD: &str = "plugin_add";
pub(crate) const PLUGIN_IMPORT: &str = "plugin_import";
pub(crate) const PLUGIN_REMOVE: &str = "plugin_remove";
pub(crate) const TOOLS: [&str; 9] = [
    ADD,
    CREATE,
    IMPORT,
    REMOVE,
    MCP_ADD,
    MCP_REMOVE,
    PLUGIN_ADD,
    PLUGIN_IMPORT,
    PLUGIN_REMOVE,
];

/// The batch rule for exact proposals, in this domain's words: the agent
/// loop refuses a batched exact call so the operator reviews one proposal.
pub(crate) const BATCH_REFUSED: &str = "Other calls in this turn were handled normally; this skill proposal did not run. Send just one skill_add, skill_create, skill_import, or skill_remove call with no other tool calls in your next model turn so the operator can review that exact proposal.";

/// The batch rule for the tool's domain. Skill tools keep the original
/// message byte-for-byte.
pub(crate) fn batch_refused(tool: &str) -> &'static str {
    match tool {
        MCP_ADD | MCP_REMOVE => "Other calls in this turn were handled normally; this MCP proposal did not run. Send just one mcp_add or mcp_remove call with no other tool calls in your next model turn so the operator can review that exact proposal.",
        PLUGIN_ADD | PLUGIN_IMPORT | PLUGIN_REMOVE => "Other calls in this turn were handled normally; this plugin proposal did not run. Send just one plugin_add, plugin_import, or plugin_remove call with no other tool calls in your next model turn so the operator can review that exact proposal.",
        _ => BATCH_REFUSED,
    }
}

pub(crate) fn is_tool(tool: &str) -> bool {
    TOOLS.contains(&tool)
}

/// The lifecycle domain a tool belongs to: the call-site label and the effect
/// key family. Skill tools keep their original labels.
pub(crate) fn domain(tool: &str) -> &'static str {
    match tool {
        ADD | CREATE | IMPORT | REMOVE => "skill",
        MCP_ADD | MCP_REMOVE => "mcp",
        PLUGIN_ADD | PLUGIN_IMPORT | PLUGIN_REMOVE => "plugin",
        _ => "",
    }
}

/// The lifecycle kind an approved preview of this tool carries. Add, create
/// and import share one lifecycle kind; they differ in where the reviewed
/// bytes come from, and the preview records that in its `source` field.
pub(crate) fn preview_kind(tool: &str) -> Option<&'static str> {
    match tool {
        ADD | CREATE | IMPORT => Some("skill_add"),
        REMOVE => Some("skill_remove"),
        MCP_ADD => Some("mcp_add"),
        MCP_REMOVE => Some("mcp_remove"),
        PLUGIN_ADD | PLUGIN_IMPORT => Some("plugin_add"),
        PLUGIN_REMOVE => Some("plugin_remove"),
        _ => None,
    }
}

pub(crate) fn schema(tool: &str) -> Value {
    let mut fields = json!({
        "name":{
            "type":"string",
            "description":"Skill name. The reviewed SKILL.md frontmatter must carry exactly this name."
        },
        "scope":{
            "type":"string","enum":["project","global"],
            "description":"project stages the skill in the current project; global stages it for every project."
        },
    });
    let description = match tool {
        ADD => {
            fields["source_id"] = json!({
                "type":"string",
                "description":"Id of a hub source of the current project."
            });
            fields["entry_id"] = json!({
                "type":"string",
                "description":"Catalogue entry id of one reviewed SKILL.md in that source."
            });
            "Propose staging a reviewed catalogue skill into the skill catalog. The source is one SKILL.md discovered by a hub source of this project. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged skill stays inert: an operator must trust and enable it before agents can use it."
        }
        CREATE => {
            fields["content"] = json!({
                "type":"string",
                "description":"The complete SKILL.md content to author."
            });
            "Propose authoring a new SKILL.md skill into the skill catalog. The content must be a complete SKILL.md whose frontmatter name matches the proposed name. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged skill stays inert: an operator must trust and enable it before agents can use it."
        }
        IMPORT => {
            fields["source"] = json!({
                "type":"object",
                "oneOf":[
                    {
                        "type":"object","additionalProperties":false,
                        "required":["kind","url","revision"],
                        "properties":{
                            "kind":{"type":"string","enum":["git"]},
                            "url":{"type":"string","description":"Git repository URL: https, ssh, or the http of a server you trust."},
                            "revision":{"type":"string","description":"One full commit SHA: 40 or 64 lowercase hex characters. Branches, tags and other moving refs are refused."}
                        }
                    },
                    {
                        "type":"object","additionalProperties":false,
                        "required":["kind","url","sha256"],
                        "properties":{
                            "kind":{"type":"string","enum":["archive"]},
                            "url":{"type":"string","description":"http or https URL that serves the complete SKILL.md."},
                            "sha256":{"type":"string","description":"The 64-character lowercase hex sha256 of those exact bytes."}
                        }
                    }
                ]
            });
            "Propose importing a skill from a pinned remote source. A git source names a repository URL and one full commit SHA; an archive source names an http or https URL that serves the complete SKILL.md together with its sha256. Moving refs are refused. The controller fetches the source at proposal time without running any of its code, and the exact approval binds the source identity, the pinned revision and the content digest; the commit re-fetches and fails closed on any change. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged skill stays inert: an operator must trust and enable it before agents can use it."
        }
        REMOVE => {
            "Propose removal of one existing catalog skill. This must be the only tool call in the model turn; an operator approves the exact removal. A skill that is enabled, granted to profiles, pinned by a saved profile, or held by a running use cannot be removed."
        }
        MCP_ADD => {
            fields["name"] = json!({"type":"string","description":"MCP server name."});
            fields["scope"] = json!({
                "type":"string","enum":["project","global"],
                "description":"project stages the registration in the current project; global stages it for every project."
            });
            fields["registration"] = json!({
                "type":"object",
                "oneOf":[
                    {
                        "type":"object","additionalProperties":false,
                        "required":["kind","url"],
                        "properties":{
                            "kind":{"type":"string","enum":["http"]},
                            "url":{"type":"string","description":"An http or https MCP endpoint."}
                        }
                    },
                    {
                        "type":"object","additionalProperties":false,
                        "required":["kind","command"],
                        "properties":{
                            "kind":{"type":"string","enum":["stdio"]},
                            "command":{"type":"string","description":"The server command. It must not contain shell metacharacters or whitespace."},
                            "args":{"type":"array","items":{"type":"string"},"description":"Optional command arguments."},
                            "env_names":{"type":"array","items":{"type":"string"},"description":"Optional environment variable names. Names only, never values."}
                        }
                    }
                ]
            });
            "Propose staging an MCP server registration in the extension catalog. The registration is one http endpoint or one stdio command. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged registration stays inert: nothing connects, no process starts and no secret binds until the operator trusts and enables it."
        }
        MCP_REMOVE => {
            fields["name"] = json!({"type":"string","description":"MCP server name."});
            fields["scope"] = json!({
                "type":"string","enum":["project","global"],
                "description":"project removes the registration from the current project; global removes it from every project."
            });
            "Propose removal of one existing MCP server registration. This must be the only tool call in the model turn; an operator approves the exact removal. A server that is enabled or that holds an active credential binding cannot be removed."
        }
        PLUGIN_ADD => {
            fields["name"] = json!({"type":"string","description":"Plugin id. The package manifest must carry exactly this id."});
            fields["scope"] = json!({
                "type":"string","enum":["project","global"],
                "description":"project stages the plugin for the current project; global stages it for every project."
            });
            fields["path"] = json!({
                "type":"string",
                "description":"Absolute path of the reviewed local package directory."
            });
            "Propose staging a plugin from a reviewed local package snapshot. The package is reviewed without a build and none of its code runs. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged plugin stays inert: an operator must review and enable it before any code runs."
        }
        PLUGIN_IMPORT => {
            fields["name"] = json!({"type":"string","description":"Plugin id. The package manifest must carry exactly this id."});
            fields["scope"] = json!({
                "type":"string","enum":["project","global"],
                "description":"project stages the plugin for the current project; global stages it for every project."
            });
            fields["source"] = json!({
                "type":"object",
                "additionalProperties":false,
                "required":["kind","url","revision"],
                "properties":{
                    "kind":{"type":"string","enum":["git"]},
                    "url":{"type":"string","description":"Git repository URL: https, ssh, or the http of a server you trust."},
                    "revision":{"type":"string","description":"One full commit SHA: 40 or 64 lowercase hex characters. Branches, tags and other moving refs are refused."}
                }
            });
            "Propose importing a plugin from a pinned remote Git source. The source names a repository URL and one full commit SHA; moving refs are refused. The controller fetches the source at proposal time without running any of its code, and the exact approval binds the source identity, the pinned revision and the reviewed package digest; the commit re-fetches and fails closed on any change. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged plugin stays inert: an operator must review and enable it before any code runs."
        }
        PLUGIN_REMOVE => {
            fields["name"] = json!({"type":"string","description":"Plugin id."});
            fields["scope"] = json!({
                "type":"string","enum":["project","global"],
                "description":"project removes the plugin from the current project; global removes it from every project."
            });
            "Propose removal of one existing plugin. This must be the only tool call in the model turn; an operator approves the exact removal. A plugin that is enabled cannot be removed."
        }
        _ => return json!({"name":tool,"description":"Unknown extension change.","input_schema":{"type":"object"}}),
    };
    let mut required = vec!["name", "scope"];
    match tool {
        ADD => required.extend(["source_id", "entry_id"]),
        CREATE => required.push("content"),
        IMPORT => required.push("source"),
        MCP_ADD => required.push("registration"),
        PLUGIN_ADD => required.push("path"),
        PLUGIN_IMPORT => required.push("source"),
        _ => {}
    }
    json!({
        "name":tool,
        "description":description,
        "input_schema":{
            "type":"object","additionalProperties":false,
            "required":required, "properties":fields
        }
    })
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Project,
    Global,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    name: String,
    scope: Scope,
    source_id: String,
    entry_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    scope: Scope,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    name: String,
    scope: Scope,
    source: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    name: String,
    scope: Scope,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpAdd {
    name: String,
    scope: Scope,
    registration: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpRemove {
    name: String,
    scope: Scope,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginAdd {
    name: String,
    scope: Scope,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginImport {
    name: String,
    scope: Scope,
    source: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginRemove {
    name: String,
    scope: Scope,
}

enum Request {
    Add(Add),
    Create(Create),
    Import(Import),
    Remove(Remove),
    McpAdd(McpAdd),
    McpRemove(McpRemove),
    PluginAdd(PluginAdd),
    PluginImport(PluginImport),
    PluginRemove(PluginRemove),
}

fn agent_scope(scope: &ExtensionScope) -> AgentScope {
    match scope {
        ExtensionScope::User => AgentScope::Global,
        ExtensionScope::Project(id) => AgentScope::Project(id.clone()),
    }
}

/// A prepared extension lifecycle change with its exact operator-review
/// preview.
#[derive(Debug)]
pub(crate) struct Proposal {
    change: PreparedExtensionChange,
    pub preview: Value,
}

/// A remote import reaches the network before its approval, so the project
/// policy applies before each fetch.
fn import_egress(
    controller: &crate::controller::Controller,
    project: &str,
) -> Result<Destinations, String> {
    let settings = controller
        .board
        .project_settings(project)
        .map_err(|err| err.to_string())?;
    if settings.network_forbidden() || settings.plan_mode {
        return Err("Project policy forbids network access. Nothing was fetched.".into());
    }
    controller
        .browser
        .destinations(&settings.sandbox.browser_allowlist)
}

/// The tool-layer scope rule: the recorded orchestrator may propose either
/// scope; a project agent only its own. `check_actor` enforces it against
/// the recorded run, never a caller's claim.
pub(crate) fn prepare(
    tool: &str,
    args: &Value,
    run: &RunContext<'_>,
    interaction: Option<InteractionContext<'_>>,
    actor: Option<&AgentDefinition>,
) -> Result<Proposal, String> {
    let interaction = interaction.ok_or("Extension proposals require the live controller.")?;
    let request = match tool {
        ADD => Request::Add(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill add. Send name, scope, source_id and entry_id.")?,
        ),
        CREATE => Request::Create(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill create. Send name, scope and content.")?,
        ),
        IMPORT => Request::Import(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill import. Send name, scope and source.")?,
        ),
        REMOVE => Request::Remove(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill removal. Send name and scope.")?,
        ),
        MCP_ADD => Request::McpAdd(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid MCP add. Send name, scope and registration.")?,
        ),
        MCP_REMOVE => Request::McpRemove(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid MCP removal. Send name and scope.")?,
        ),
        PLUGIN_ADD => Request::PluginAdd(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid plugin add. Send name, scope and path.")?,
        ),
        PLUGIN_IMPORT => Request::PluginImport(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid plugin import. Send name, scope and source.")?,
        ),
        PLUGIN_REMOVE => Request::PluginRemove(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid plugin removal. Send name and scope.")?,
        ),
        _ => return Err("Unknown extension change.".into()),
    };
    let scope = match &request {
        Request::Add(input) => resolve_scope(run, input.scope)?,
        Request::Create(input) => resolve_scope(run, input.scope)?,
        Request::Import(input) => resolve_scope(run, input.scope)?,
        Request::Remove(input) => resolve_scope(run, input.scope)?,
        Request::McpAdd(input) => resolve_scope(run, input.scope)?,
        Request::McpRemove(input) => resolve_scope(run, input.scope)?,
        Request::PluginAdd(input) => resolve_scope(run, input.scope)?,
        Request::PluginImport(input) => resolve_scope(run, input.scope)?,
        Request::PluginRemove(input) => resolve_scope(run, input.scope)?,
    };
    crate::agent_change_tool::check_actor(run, interaction, actor, &agent_scope(&scope))?;
    let controller = interaction.controller;
    let change = match request {
        Request::Add(input) => PreparedExtensionChange::Skill(controller.prepare_skill_add(
            &input.name,
            &scope,
            SkillSource::Hub {
                project: run.project().ok_or("No current project.")?.to_string(),
                source_id: input.source_id,
                entry_id: input.entry_id,
            },
        )?),
        Request::Create(input) => PreparedExtensionChange::Skill(controller.prepare_skill_add(
            &input.name,
            &scope,
            SkillSource::Created {
                content: input.content,
            },
        )?),
        Request::Import(input) => {
            // The source is parsed strictly before any fetch: a moving ref,
            // an unpinned archive or an extra key fails before the controller
            // touches the network or an approval exists.
            let source = crate::extension_source::parse_remote_source(&input.source)?;
            let project = run.project().ok_or("No current project.")?;
            let destinations = import_egress(controller, project)?;
            PreparedExtensionChange::Skill(controller.prepare_skill_import(
                &input.name,
                &scope,
                source,
                &destinations.allowlist,
            )?)
        }
        Request::Remove(input) => {
            PreparedExtensionChange::Skill(controller.prepare_skill_remove(&input.name, &scope)?)
        }
        Request::McpAdd(input) => {
            // The registration is parsed strictly before the proposal exists:
            // an unknown transport, a bad endpoint or an extra key fails
            // before any approval is requested.
            let registration =
                crate::extension_lifecycle::parse_mcp_registration(&input.registration)?;
            PreparedExtensionChange::Mcp(controller.prepare_mcp_add(
                &input.name,
                &scope,
                registration,
            )?)
        }
        Request::McpRemove(input) => {
            PreparedExtensionChange::Mcp(controller.prepare_mcp_remove(&input.name, &scope)?)
        }
        Request::PluginAdd(input) => PreparedExtensionChange::Plugin(
            controller.prepare_plugin_add(&input.name, &scope, &input.path)?,
        ),
        Request::PluginImport(input) => {
            // The source is parsed strictly before any fetch. A plugin package
            // is a directory tree, so only the Git transport can hold one.
            let source = crate::extension_source::parse_remote_source(&input.source)?;
            let (url, revision) = match source {
                crate::extension_source::RemoteSource::Git { url, revision } => (url, revision),
                crate::extension_source::RemoteSource::Archive { .. } => {
                    return Err(
                        "A plugin package is a directory; an archive source cannot hold one."
                            .into(),
                    )
                }
            };
            let project = run.project().ok_or("No current project.")?;
            let destinations = import_egress(controller, project)?;
            PreparedExtensionChange::Plugin(crate::plugin_package::with_egress(
                destinations,
                || controller.prepare_plugin_import(&input.name, &scope, &url, &revision),
            )?)
        }
        Request::PluginRemove(input) => {
            PreparedExtensionChange::Plugin(controller.prepare_plugin_remove(&input.name, &scope)?)
        }
    };
    // The stored record of a removal is shown for information only, so mask
    // it. The proposed change must be reviewable in full: the check below
    // refuses it when masking would change any of it.
    let mut preview = change.preview();
    redact_strings(&mut preview["before"]);
    fn all_strings(value: &Value, check: &impl Fn(&str) -> bool) -> bool {
        match value {
            Value::String(text) => check(text),
            Value::Object(object) => object.values().all(|value| all_strings(value, check)),
            Value::Array(rows) => rows.iter().all(|value| all_strings(value, check)),
            _ => true,
        }
    }
    // Redacted text is a fixed point of redact(), so idempotence is the check
    // that applies: anything the preview still carries that reads as a secret
    // fails the proposal closed.
    if !all_strings(&preview, &|text| {
        crate::traces::TraceStore::redact(text) == text
    }) {
        return Err(match &change {
            PreparedExtensionChange::Skill(_) => "The proposed skill has text that looks like a credential, so an agent cannot propose it. Remove that text, or ask the operator to add the skill in the catalog.",
            _ => "The exact approval preview contains text recognized as a secret. Propose content without it.",
        }
        .into());
    }
    Ok(Proposal { change, preview })
}

fn resolve_scope(run: &RunContext<'_>, scope: Scope) -> Result<ExtensionScope, String> {
    Ok(match scope {
        Scope::Project => {
            ExtensionScope::Project(run.project().ok_or("No current project.")?.to_string())
        }
        Scope::Global => ExtensionScope::User,
    })
}

fn redact_strings(value: &mut Value) {
    match value {
        Value::String(text) => *text = crate::traces::TraceStore::redact(text),
        Value::Object(object) => object.values_mut().for_each(redact_strings),
        Value::Array(rows) => rows.iter_mut().for_each(redact_strings),
        _ => {}
    }
}

/// Decide the role at the store from the stored preview alone: a missing or
/// malformed preview cannot be approved. Extension lifecycle changes need a
/// signed-in Operator, the same as agent-definition changes.
pub(crate) fn approval_role(tool: &str, preview: Option<&Value>) -> Result<Role, String> {
    let invalid = || "The approval does not have a valid exact preview.".to_string();
    let preview = preview.and_then(Value::as_object).ok_or_else(invalid)?;
    let field = |key: &str| preview.get(key).unwrap_or(&Value::Null);
    let hex64_str = |value: &str| {
        value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    };
    let hex64 = |value: &Value| value.as_str().is_some_and(hex64_str);
    // A pinned Git revision is a full commit SHA: 40 or 64 lowercase hex.
    let full_sha = |value: &str| {
        (value.len() == 40 || value.len() == 64)
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    };
    let nonblank = |value: Option<&Value>| {
        value.is_some_and(|value| value.as_str().is_some_and(|text| !text.trim().is_empty()))
    };
    let string_list = |value: Option<&Value>| {
        value
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().all(|item| nonblank(Some(item))))
    };
    let valid_scope = match field("scope").as_str() {
        Some("global") => preview.get("project_id").is_some_and(Value::is_null),
        Some("project") => field("project_id")
            .as_str()
            .is_some_and(|id| !id.trim().is_empty()),
        _ => false,
    };
    if preview_kind(tool) != field("kind").as_str()
        || !valid_scope
        || !hex64(field("before_revision"))
        || preview.len() != 9
        || field("name")
            .as_str()
            .is_none_or(|name| name.trim().is_empty())
    {
        return Err(invalid());
    }
    // A catalog record of one kind: the exact shape the lifecycle stages.
    let record = |kind: &'static str| {
        move |value: &Value| {
            value.as_object().is_some_and(|record| {
                record.get("kind").and_then(Value::as_str) == Some(kind)
                    && record.get("config").is_some()
                    && record.get("name").and_then(Value::as_str) == field("name").as_str()
            })
        }
    };
    // A plugin record view: the manifest id is the plugin's name; an add view
    // must stage forward (proposed, untrusted, disabled).
    let plugin_view = |staged: bool| {
        move |value: &Value| {
            value.as_object().is_some_and(|view| {
                view.get("manifest")
                    .and_then(|manifest| manifest.get("id"))
                    .and_then(Value::as_str)
                    == field("name").as_str()
                    && (!staged
                        || (view.get("enabled").and_then(Value::as_bool) == Some(false)
                            && view.get("trusted").and_then(Value::as_bool) == Some(false)
                            && view.get("status").and_then(Value::as_str) == Some("proposed")))
            })
        }
    };
    // The source shape is checked per tool: an add preview only approves
    // hub or created sources, an import preview only approves pinned remote
    // sources. A preview of the wrong shape can never be approved.
    match tool {
        ADD | CREATE => {
            let source = match field("source") {
                Value::Object(source) if source.len() == 3 => {
                    source.get("kind").and_then(Value::as_str) == Some("hub")
                        && ["source_id", "entry_id"].iter().all(|key| {
                            source
                                .get(*key)
                                .and_then(Value::as_str)
                                .is_some_and(|value| !value.trim().is_empty())
                        })
                }
                Value::Object(source) if source.len() == 1 => {
                    source.get("kind").and_then(Value::as_str) == Some("created")
                }
                _ => false,
            };
            if source
                && hex64(field("content_digest"))
                && field("before").is_null()
                && record("skill")(field("after"))
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        IMPORT => {
            let source = match field("source") {
                Value::Object(source) if source.len() == 3 => {
                    let url_ok = nonblank(source.get("url"));
                    match source.get("kind").and_then(Value::as_str) {
                        Some("remote_git") => {
                            url_ok
                                && source
                                    .get("revision")
                                    .and_then(Value::as_str)
                                    .is_some_and(full_sha)
                        }
                        Some("remote_archive") => {
                            url_ok
                                && source
                                    .get("sha256")
                                    .and_then(Value::as_str)
                                    .is_some_and(hex64_str)
                        }
                        _ => false,
                    }
                }
                _ => false,
            };
            if source
                && hex64(field("content_digest"))
                && field("before").is_null()
                && record("skill")(field("after"))
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        REMOVE => {
            if field("source").is_null()
                && field("content_digest").is_null()
                && record("skill")(field("before"))
                && field("after").is_null()
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        MCP_ADD => {
            // An http registration is exactly kind + url; a stdio
            // registration is exactly kind, command, args and env_names.
            let source = match field("source") {
                Value::Object(source) if source.len() == 2 => {
                    source.get("kind").and_then(Value::as_str) == Some("http")
                        && nonblank(source.get("url"))
                }
                Value::Object(source) if source.len() == 4 => {
                    source.get("kind").and_then(Value::as_str) == Some("stdio")
                        && nonblank(source.get("command"))
                        && string_list(source.get("args"))
                        && string_list(source.get("env_names"))
                }
                _ => false,
            };
            if source
                && hex64(field("content_digest"))
                && field("before").is_null()
                && record("mcp")(field("after"))
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        MCP_REMOVE => {
            if field("source").is_null()
                && field("content_digest").is_null()
                && record("mcp")(field("before"))
                && field("after").is_null()
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        PLUGIN_ADD => {
            // A local package is exactly kind + path.
            let source = match field("source") {
                Value::Object(source) if source.len() == 2 => {
                    source.get("kind").and_then(Value::as_str) == Some("local")
                        && nonblank(source.get("path"))
                }
                _ => false,
            };
            if source
                && hex64(field("content_digest"))
                && field("before").is_null()
                && plugin_view(true)(field("after"))
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        PLUGIN_IMPORT => {
            // An imported package is exactly kind + url + full commit SHA.
            let source = match field("source") {
                Value::Object(source) if source.len() == 3 => {
                    source.get("kind").and_then(Value::as_str) == Some("remote_git")
                        && nonblank(source.get("url"))
                        && source
                            .get("revision")
                            .and_then(Value::as_str)
                            .is_some_and(full_sha)
                }
                _ => false,
            };
            if source
                && hex64(field("content_digest"))
                && field("before").is_null()
                && plugin_view(true)(field("after"))
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        PLUGIN_REMOVE => {
            if field("source").is_null()
                && field("content_digest").is_null()
                && plugin_view(false)(field("before"))
                && field("after").is_null()
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        _ => Err(invalid()),
    }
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
            "The exact extension proposal was not approved.".into(),
        ));
    }
    let (name, scope, receipt_word) = match &proposal.change {
        PreparedExtensionChange::Skill(change) => {
            let (name, scope) = change.target();
            (name, scope, "skill")
        }
        PreparedExtensionChange::Mcp(change) => {
            let (name, scope) = change.target();
            (name, scope, "MCP")
        }
        PreparedExtensionChange::Plugin(change) => {
            let (name, scope) = change.target();
            (name, scope, "plugin")
        }
    };
    let scope_label = match scope {
        ExtensionScope::User => "global",
        ExtensionScope::Project(_) => "project",
    };
    // Re-check the actor and scope at the commit, not only at preparation.
    crate::agent_change_tool::check_actor(run, interaction, actor, &agent_scope(scope))
        .map_err(ToolError::EgressDenied)?;
    let controller = interaction.controller;
    // The commit fetches a remote source again, under the current policy.
    let remote = proposal.preview["source"]["kind"]
        .as_str()
        .is_some_and(|kind| kind.starts_with("remote_"));
    let destinations = if remote {
        import_egress(
            controller,
            run.project()
                .ok_or_else(|| ToolError::EgressDenied("No current project.".into()))?,
        )
        .map_err(ToolError::EgressDenied)?
    } else {
        Destinations::default()
    };
    let key = effect_key(&[
        match &proposal.change {
            PreparedExtensionChange::Skill(_) => "extension.skill.change",
            PreparedExtensionChange::Mcp(_) => "extension.mcp.change",
            PreparedExtensionChange::Plugin(_) => "extension.plugin.change",
        },
        run.project().unwrap(),
        run.session().unwrap(),
        call_site,
    ]);
    // Claim the call slot, not the arguments: a prior reservation blocks
    // replay even if the model changed its arguments on a retried slot.
    let intent = format!("{call_site}:{}", uuid::Uuid::new_v4());
    if controller
        .effects
        .begin(&key, &intent)
        .map_err(ToolError::Workspace)?
        .into_record()
        .intent_id
        != intent
    {
        return Err(ToolError::Workspace(
            "The extension proposal was not replayed.".into(),
        ));
    }
    let output = match &proposal.change {
        PreparedExtensionChange::Skill(change) => {
            let result = controller
                .execute_skill_change_under(change, &destinations.allowlist)
                .map_err(ToolError::Workspace)?;
            match result {
                SkillChangeResult::Staged(record) => json!({
                    "name":record.name, "scope":scope_label, "operation":"skill_add",
                    "status":record.status, "trusted":record.trusted,
                    "note":"The skill is staged only. An operator must trust and enable it before agents can use it."
                }),
                SkillChangeResult::Removed { name } => json!({
                    "name":name, "scope":scope_label, "operation":"skill_remove", "removed":true
                }),
            }
        }
        PreparedExtensionChange::Mcp(change) => {
            let result = controller
                .execute_mcp_change(change, true)
                .map_err(ToolError::Workspace)?;
            match result {
                McpChangeResult::Staged(record) => json!({
                    "name":record.name, "scope":scope_label, "operation":"mcp_add",
                    "status":record.status, "trusted":record.trusted,
                    "note":"The MCP server is staged only. An operator must trust and enable it before agents can use it; nothing connects or starts until then."
                }),
                McpChangeResult::Removed { name } => json!({
                    "name":name, "scope":scope_label, "operation":"mcp_remove", "removed":true
                }),
            }
        }
        PreparedExtensionChange::Plugin(change) => {
            let result = crate::plugin_package::with_egress(destinations, || {
                controller.execute_plugin_change(change, true)
            })
            .map_err(ToolError::Workspace)?;
            match result {
                PluginChangeResult::Staged(record) => json!({
                    "name":record.manifest.id, "scope":scope_label, "operation":"plugin_add",
                    "status":record.status, "trusted":record.trusted,
                    "note":"The plugin is staged only. An operator must review and enable it before any code runs."
                }),
                PluginChangeResult::Removed { name } => json!({
                    "name":name, "scope":scope_label, "operation":"plugin_remove", "removed":true
                }),
            }
        }
    };
    controller.effects.complete(&key, name).map_err(|err| {
        ToolError::Workspace(format!(
            "The {receipt_word} change committed, but the effect receipt could not be saved: {err}"
        ))
    })?;
    Ok(ToolResult {
        output: output.to_string(),
        log_handle: None,
        revision: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::Controller;
    use crate::extension_catalog::ExtensionScope;
    use crate::extension_lifecycle::SkillSource;

    fn fixture() -> (Controller, String) {
        let controller =
            Controller::open_fixture(&Controller::scratch("extension-change-tool"), 1).unwrap();
        let project = controller.board.create_project("Scope").unwrap().id;
        (controller, project)
    }

    fn skill_md(name: &str) -> String {
        format!("---\nname: {name}\ndescription: Guidelines for {name}\n---\nReview the diff.\n")
    }

    fn add_preview(controller: &Controller, project: &str) -> Value {
        controller
            .prepare_skill_add(
                "summaries",
                &ExtensionScope::Project(project.into()),
                SkillSource::Created {
                    content: skill_md("summaries"),
                },
            )
            .unwrap()
            .preview()
    }

    fn staged_then_remove_preview(controller: &Controller, project: &str) -> Value {
        let change = controller
            .prepare_skill_add(
                "summaries",
                &ExtensionScope::Project(project.into()),
                SkillSource::Created {
                    content: skill_md("summaries"),
                },
            )
            .unwrap();
        controller.execute_skill_change(&change, true).unwrap();
        controller
            .prepare_skill_remove("summaries", &ExtensionScope::Project(project.into()))
            .unwrap()
            .preview()
    }

    #[test]
    fn valid_skill_previews_need_a_signed_in_operator() {
        let (controller, project) = fixture();
        let add = add_preview(&controller, &project);
        assert_eq!(approval_role(ADD, Some(&add)).unwrap(), Role::Operator);
        assert_eq!(approval_role(CREATE, Some(&add)).unwrap(), Role::Operator);
        let remove = staged_then_remove_preview(&controller, &project);
        assert_eq!(
            approval_role(REMOVE, Some(&remove)).unwrap(),
            Role::Operator
        );
        // A missing preview can never be approved.
        assert!(approval_role(ADD, None).is_err());
    }

    #[test]
    fn tampered_skill_previews_are_refused() {
        let (controller, project) = fixture();
        let add = add_preview(&controller, &project);
        let remove = staged_then_remove_preview(&controller, &project);
        // The kind must match the tool that prepared the proposal.
        assert!(approval_role(REMOVE, Some(&add)).is_err());
        assert!(approval_role(ADD, Some(&remove)).is_err());
        assert!(approval_role(CREATE, Some(&remove)).is_err());
        for tamper in [
            // A short or non-hex revision is not a digest binding.
            json!({"before_revision":"0".repeat(63)}),
            json!({"before_revision":"z".repeat(64)}),
            // The content digest must be a 64-hex digest.
            json!({"content_digest":"not-a-digest"}),
            // The scope and its project id must agree.
            json!({"scope":"user"}),
            json!({"scope":"global","project_id":project}),
            json!({"scope":"project","project_id":""}),
            // The name must be present.
            json!({"name":" "}),
            // Extra or missing keys change the reviewed shape.
            json!({"extra":true}),
        ] {
            let mut preview = add.as_object().cloned().unwrap();
            for (key, value) in tamper.as_object().unwrap() {
                preview.insert(key.clone(), value.clone());
            }
            assert!(
                approval_role(ADD, Some(&Value::Object(preview))).is_err(),
                "{tamper}"
            );
        }
        // An add preview must stage forward: before null, after a record.
        let mut preview = add.as_object().cloned().unwrap();
        preview.insert("before".into(), preview["after"].clone());
        preview.insert("after".into(), Value::Null);
        assert!(approval_role(ADD, Some(&Value::Object(preview))).is_err());
        // A remove preview must remove: source and digest null, after null.
        let mut preview = remove.as_object().cloned().unwrap();
        preview.insert("after".into(), preview["before"].clone());
        assert!(approval_role(REMOVE, Some(&Value::Object(preview))).is_err());
        // Agent-shaped previews never approve a skill tool.
        let agent = json!({
            "kind":"agent_edit","scope":"global","project_id":null,"name":"reviewer",
            "before_revision":"0".repeat(64),"before":null,"after":null
        });
        assert!(approval_role(ADD, Some(&agent)).is_err());
    }

    #[test]
    fn import_previews_need_a_pinned_remote_source() {
        // The preview shape the lifecycle emits for a pinned remote source.
        let remote_preview = |source: Value| {
            json!({
                "kind":"skill_add","name":"summaries","scope":"project","project_id":"p1",
                "before_revision":"0".repeat(64),"source":source,
                "content_digest":"cd".repeat(32),"before":null,
                "after":{"kind":"skill","name":"summaries","config":{"instructions":"x"}}
            })
        };
        let git = remote_preview(
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"ab".repeat(20)}),
        );
        assert_eq!(approval_role(IMPORT, Some(&git)).unwrap(), Role::Operator);
        let archive = remote_preview(
            json!({"kind":"remote_archive","url":"https://git.example.test/SKILL.md","sha256":"cd".repeat(32)}),
        );
        assert_eq!(
            approval_role(IMPORT, Some(&archive)).unwrap(),
            Role::Operator
        );
        // A moving ref, a short, long or mixed-case SHA, a wrong digest
        // length, an empty URL and local source shapes are not valid.
        for source in [
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"main"}),
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"AB".repeat(20)}),
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"ab".repeat(19)}),
            json!({"kind":"remote_git","url":"","revision":"ab".repeat(20)}),
            json!({"kind":"remote_archive","url":"https://git.example.test/SKILL.md","sha256":"cd".repeat(31)}),
            json!({"kind":"hub","source_id":"s1","entry_id":"e1"}),
            json!({"kind":"created"}),
        ] {
            let preview = remote_preview(source.clone());
            assert!(approval_role(IMPORT, Some(&preview)).is_err(), "{source}");
        }
        // The wrong tool never approves a remote preview.
        assert!(approval_role(ADD, Some(&git)).is_err());
        assert!(approval_role(CREATE, Some(&git)).is_err());
        assert!(approval_role(REMOVE, Some(&git)).is_err());
        // A tampered revision inside an otherwise valid source fails too.
        let mut tampered = git.as_object().cloned().unwrap();
        tampered.insert("source".into(), json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"v1.0"}));
        assert!(approval_role(IMPORT, Some(&Value::Object(tampered))).is_err());
    }

    #[test]
    fn create_and_add_share_the_add_kind_and_remove_has_its_own() {
        assert_eq!(preview_kind(ADD), Some("skill_add"));
        assert_eq!(preview_kind(CREATE), Some("skill_add"));
        assert_eq!(preview_kind(IMPORT), Some("skill_add"));
        assert_eq!(preview_kind(REMOVE), Some("skill_remove"));
        assert_eq!(preview_kind("agent_edit"), None);
        assert!(is_tool(ADD) && is_tool(CREATE) && is_tool(IMPORT) && is_tool(REMOVE));
        assert!(!is_tool("skill_manage"));
    }

    #[test]
    fn the_new_kinds_have_their_own_preview_kinds_and_domains() {
        assert_eq!(preview_kind(MCP_ADD), Some("mcp_add"));
        assert_eq!(preview_kind(MCP_REMOVE), Some("mcp_remove"));
        assert_eq!(preview_kind(PLUGIN_ADD), Some("plugin_add"));
        assert_eq!(preview_kind(PLUGIN_IMPORT), Some("plugin_add"));
        assert_eq!(preview_kind(PLUGIN_REMOVE), Some("plugin_remove"));
        assert_eq!(domain(ADD), "skill");
        assert_eq!(domain(CREATE), "skill");
        assert_eq!(domain(MCP_ADD), "mcp");
        assert_eq!(domain(MCP_REMOVE), "mcp");
        assert_eq!(domain(PLUGIN_ADD), "plugin");
        assert_eq!(domain(PLUGIN_IMPORT), "plugin");
        assert_eq!(domain(PLUGIN_REMOVE), "plugin");
        assert_eq!(domain("agent_edit"), "");
        // The batch rule names the tools of the domain only; the skill rule
        // is unchanged.
        assert!(batch_refused(MCP_ADD).contains("mcp_add"));
        assert!(batch_refused(MCP_REMOVE).contains("mcp_remove"));
        assert!(batch_refused(PLUGIN_ADD).contains("plugin_import"));
        assert_eq!(batch_refused(ADD), BATCH_REFUSED);
        assert!(is_tool(MCP_ADD) && is_tool(PLUGIN_IMPORT));
        assert!(!is_tool("mcp_manage"));
    }

    /// The preview shapes the lifecycle emits for the MCP and plugin kinds.
    fn mcp_add_preview(source: Value) -> Value {
        json!({
            "kind":"mcp_add","name":"docs","scope":"project","project_id":"p1",
            "before_revision":"0".repeat(64),"source":source,
            "content_digest":"cd".repeat(32),"before":null,
            "after":{"id":"rec-1","kind":"mcp","name":"docs","source":"proposal:mcp@digest",
                     "scope":"project","status":"available","trusted":false,
                     "config":{"url":"https://docs.example.invalid/mcp"},"note":"","installed_at":null}
        })
    }

    fn mcp_remove_preview(record: Value) -> Value {
        json!({
            "kind":"mcp_remove","name":"docs","scope":"project","project_id":"p1",
            "before_revision":"0".repeat(64),"source":null,
            "content_digest":null,"before":record,"after":null
        })
    }

    fn plugin_add_preview(source: Value) -> Value {
        json!({
            "kind":"plugin_add","name":"notes","scope":"project","project_id":"p1",
            "before_revision":"0".repeat(64),"source":source,
            "content_digest":"cd".repeat(32),"before":null,
            "after":{
                "manifest":{"id":"notes","name":"Notes","version":"1"},
                "config":{},
                "enabled":false,
                "trusted":false,
                "status":"proposed",
                "package":{"runtime":"lua","revision":"rev","artifact_sha256":"cd".repeat(32),
                           "requested_capabilities":[],"panels":[]}
            }
        })
    }

    fn plugin_remove_preview(view: Value) -> Value {
        json!({
            "kind":"plugin_remove","name":"notes","scope":"project","project_id":"p1",
            "before_revision":"0".repeat(64),"source":null,
            "content_digest":null,"before":view,"after":null
        })
    }

    #[test]
    fn mcp_previews_need_their_exact_shape() {
        let http = mcp_add_preview(json!({"kind":"http","url":"https://docs.example.invalid/mcp"}));
        assert_eq!(approval_role(MCP_ADD, Some(&http)).unwrap(), Role::Operator);
        let stdio = mcp_add_preview(json!({
            "kind":"stdio","command":"server","args":["--stdio"],"env_names":[]
        }));
        assert_eq!(
            approval_role(MCP_ADD, Some(&stdio)).unwrap(),
            Role::Operator
        );
        // A foreign transport, an extra key, a blank endpoint or command, a
        // list holding a blank item, a non-hex digest, a backwards add and a
        // foreign record never approve an MCP add.
        for preview in [
            mcp_add_preview(json!({"kind":"websocket","url":"wss://x.invalid"})),
            mcp_add_preview(json!({"kind":"http","url":"https://x.invalid/mcp","extra":true})),
            mcp_add_preview(json!({"kind":"http","url":" "})),
            mcp_add_preview(json!({"kind":"stdio","command":"server","args":["a",""] })),
            {
                let mut preview = http.as_object().cloned().unwrap();
                preview.insert("content_digest".into(), json!("not-a-digest"));
                Value::Object(preview)
            },
            {
                let mut preview = http.as_object().cloned().unwrap();
                preview.insert("before".into(), preview["after"].clone());
                preview.insert("after".into(), Value::Null);
                Value::Object(preview)
            },
            {
                let mut preview = http.as_object().cloned().unwrap();
                preview["after"]["kind"] = json!("skill");
                Value::Object(preview)
            },
            {
                let mut preview = http.as_object().cloned().unwrap();
                preview["after"]["name"] = json!("other");
                Value::Object(preview)
            },
        ] {
            assert!(approval_role(MCP_ADD, Some(&preview)).is_err(), "{preview}");
        }
        // The remove preview removes: source and digest null, before the exact
        // record, after null.
        let record = http["after"].clone();
        let remove = mcp_remove_preview(record);
        assert_eq!(
            approval_role(MCP_REMOVE, Some(&remove)).unwrap(),
            Role::Operator
        );
        let mut backwards = remove.as_object().cloned().unwrap();
        backwards.insert("after".into(), backwards["before"].clone());
        assert!(approval_role(MCP_REMOVE, Some(&Value::Object(backwards))).is_err());
        // A skill preview never approves an MCP tool, and an MCP preview never
        // approves a skill tool.
        assert!(approval_role(ADD, Some(&http)).is_err());
        assert!(approval_role(REMOVE, Some(&remove)).is_err());
        // A missing preview can never be approved.
        assert!(approval_role(MCP_ADD, None).is_err());
    }

    #[test]
    fn plugin_previews_need_their_exact_shape() {
        let local = plugin_add_preview(json!({"kind":"local","path":"/srv/packages/notes"}));
        assert_eq!(
            approval_role(PLUGIN_ADD, Some(&local)).unwrap(),
            Role::Operator
        );
        let git = plugin_add_preview(json!({
            "kind":"remote_git","url":"https://git.example.test/plugin.git","revision":"ab".repeat(20)
        }));
        assert_eq!(
            approval_role(PLUGIN_IMPORT, Some(&git)).unwrap(),
            Role::Operator
        );
        // A local source never approves an import, a moving ref never approves
        // a plugin, and a blank path never approves an add.
        assert!(approval_role(PLUGIN_IMPORT, Some(&local)).is_err());
        for source in [
            json!({"kind":"remote_git","url":"https://git.example.test/plugin.git","revision":"main"}),
            json!({"kind":"remote_git","url":"https://git.example.test/plugin.git","revision":"AB".repeat(20)}),
            json!({"kind":"remote_git","url":" ","revision":"ab".repeat(20)}),
            json!({"kind":"local","path":" "}),
            json!({"kind":"local","path":"/srv","extra":true}),
            json!({"kind":"archive","url":"https://x.invalid/p.tar","sha256":"cd".repeat(32)}),
        ] {
            let tool = if source["kind"] == "local" {
                PLUGIN_ADD
            } else {
                PLUGIN_IMPORT
            };
            assert!(
                approval_role(tool, Some(&plugin_add_preview(source.clone()))).is_err(),
                "{source}"
            );
        }
        // The add view must stage forward: proposed, untrusted, disabled, and
        // the manifest id is the proposed name.
        for tamper in [
            json!({"enabled":true}),
            json!({"trusted":true}),
            json!({"status":"enabled"}),
        ] {
            let mut preview = local.as_object().cloned().unwrap();
            for (key, value) in tamper.as_object().unwrap() {
                preview["after"]
                    .as_object_mut()
                    .unwrap()
                    .insert(key.clone(), value.clone());
            }
            assert!(
                approval_role(PLUGIN_ADD, Some(&Value::Object(preview))).is_err(),
                "{tamper}"
            );
        }
        let mut preview = local.as_object().cloned().unwrap();
        preview["after"]["manifest"]["id"] = json!("other");
        assert!(approval_role(PLUGIN_ADD, Some(&Value::Object(preview))).is_err());
        // The digest must be a 64-hex digest.
        let mut preview = local.as_object().cloned().unwrap();
        preview.insert("content_digest".into(), json!("not-a-digest"));
        assert!(approval_role(PLUGIN_ADD, Some(&Value::Object(preview))).is_err());
        // The remove view carries the stored record; after stays null.
        let view = local["after"].clone();
        let remove = plugin_remove_preview(view);
        assert_eq!(
            approval_role(PLUGIN_REMOVE, Some(&remove)).unwrap(),
            Role::Operator
        );
        let mut backwards = remove.as_object().cloned().unwrap();
        backwards.insert("after".into(), backwards["before"].clone());
        assert!(approval_role(PLUGIN_REMOVE, Some(&Value::Object(backwards))).is_err());
        let mut mismatched = remove.as_object().cloned().unwrap();
        mismatched["before"]["manifest"]["id"] = json!("other");
        assert!(approval_role(PLUGIN_REMOVE, Some(&Value::Object(mismatched))).is_err());
        // A skill preview never approves a plugin tool.
        assert!(approval_role(ADD, Some(&local)).is_err());
        assert!(approval_role(REMOVE, Some(&remove)).is_err());
    }

    /// The crash and restart guarantees of the call-site receipt: a reservation
    /// made before a commit survives a controller restart, blocks a retry at the
    /// same call slot instead of replaying it, and a committed effect keeps its
    /// recorded outcome. The runs are recorded orchestrator chat contexts, the
    /// same shape the dispatcher passes to [`prepare`] and [`execute`].
    mod replay {
        use super::*;
        use crate::effect::{effect_key, EffectStatus};
        use crate::extension_catalog::{ExtensionKind, ExtensionStatus};
        use crate::platform::PlatformCapabilities;
        use crate::run_context::{RunContext, RunIdentity};
        use crate::tool_permissions::PermissionStore;

        const CALL_SITE: &str = "extension-skill:attempt-restart::1:0";
        const MCP_SITE: &str = "extension-mcp:attempt-restart::1:0";

        fn skill_md(name: &str) -> String {
            format!(
                "---\nname: {name}\ndescription: Guidelines for {name}\n---\nReview the diff.\n"
            )
        }

        fn create_args() -> Value {
            json!({"name": "summaries", "scope": "project", "content": skill_md("summaries")})
        }

        fn mcp_args() -> Value {
            json!({
                "name": "docs", "scope": "project",
                "registration": {"kind": "http", "url": "https://docs.example.invalid/mcp"}
            })
        }

        /// One controller lifetime over a persistent state directory, with the
        /// recorded chat context the real dispatcher builds for an orchestrator
        /// session. Dropping the lifetime is the crash; [`Lifetime::restart`]
        /// reopens the same directory.
        struct Lifetime {
            controller: Controller,
            dir: std::path::PathBuf,
            project: String,
            session: String,
            store: PermissionStore,
        }

        impl Lifetime {
            fn open(label: &str) -> Self {
                let dir = Controller::scratch(label);
                let controller = Controller::open_fixture(&dir, 1).unwrap();
                let project = controller.board.create_project("Restart").unwrap().id;
                let session = controller
                    .sessions
                    .create("orchestrator", &project, "Crash replay")
                    .unwrap()
                    .id;
                Self {
                    controller,
                    dir,
                    project,
                    session,
                    store: PermissionStore::open_in_memory().unwrap(),
                }
            }
            /// The crash and the restart: the state directory survives, the
            /// controller process does not.
            fn restart(self) -> Self {
                drop(self.controller);
                let controller = Controller::open_fixture(&self.dir, 1).unwrap();
                Self { controller, ..self }
            }
            fn run(&self) -> RunContext<'_> {
                RunContext::chat(
                    RunIdentity::new(
                        PlatformCapabilities::linux_for_test(),
                        &self.project,
                        "orchestrator",
                        Some(&self.session),
                        "chat",
                    ),
                    Some(&self.store),
                    false,
                    &[],
                    &[],
                )
            }
            fn interaction(&self) -> InteractionContext<'_> {
                InteractionContext {
                    controller: &self.controller,
                    card_id: None,
                    session_id: Some(&self.session),
                }
            }
            fn prepare(&self, tool: &str, args: &Value) -> Proposal {
                prepare(tool, args, &self.run(), Some(self.interaction()), None).unwrap()
            }
            fn execute(
                &self,
                proposal: &Proposal,
                call_site: &str,
            ) -> Result<ToolResult, ToolError> {
                execute(
                    &self.run(),
                    self.interaction(),
                    None,
                    proposal,
                    call_site,
                    true,
                )
            }
            fn staged(&self, kind: ExtensionKind) -> usize {
                self.controller
                    .extensions
                    .list(Some(&self.project), Some(kind))
                    .unwrap()
                    .len()
            }
        }

        /// A loopback server that counts connections and answers each one
        /// with `body`.
        fn counting_server(body: String) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = hits.clone();
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = stream.read(&mut [0; 4096]);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            (port, hits)
        }

        fn project_policy(life: &Lifetime, port: u16, allow: bool, offline: bool) {
            let board = &life.controller.board;
            let mut settings = board.project_settings(&life.project).unwrap();
            settings.sandbox.browser_allowlist = if allow {
                vec![format!("127.0.0.1:{port}")]
            } else {
                Vec::new()
            };
            settings.offline = offline;
            board
                .set_project_settings(&life.project, &settings)
                .unwrap();
        }

        #[test]
        fn a_git_import_does_not_connect_against_the_project_policy() {
            let life = Lifetime::open("extension-import-egress");
            let (port, hits) = counting_server(String::new());
            for (allow, offline, expected) in [
                (false, false, "non-public"),
                (true, true, "forbids network"),
            ] {
                project_policy(&life, port, allow, offline);
                for url in [
                    format!("http://127.0.0.1:{port}/x.git"),
                    format!("https://127.0.0.1:{port}/x.git"),
                    format!("ssh://git@127.0.0.1:{port}/x.git"),
                ] {
                    for tool in [IMPORT, PLUGIN_IMPORT] {
                        let args = json!({"name":"summaries","scope":"project",
                            "source":{"kind":"git","url":url,"revision":"a".repeat(40)}});
                        let error =
                            prepare(tool, &args, &life.run(), Some(life.interaction()), None)
                                .unwrap_err();
                        assert!(error.contains(expected), "{tool} {url}: {error}");
                    }
                }
            }
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
        }

        #[test]
        fn an_approved_import_does_not_fetch_after_the_project_goes_offline() {
            let life = Lifetime::open("extension-import-offline-commit");
            let body = "---\nname: summaries\ndescription: Summaries\n---\nReview the diff.\n";
            let (port, hits) = counting_server(body.into());
            project_policy(&life, port, true, false);
            let proposal = life.prepare(
                IMPORT,
                &json!({"name":"summaries","scope":"project","source":{"kind":"archive",
                    "url":format!("http://127.0.0.1:{port}/SKILL.md"),
                    "sha256":crate::types::revision_of(body.as_bytes())}}),
            );
            let fetched = hits.load(std::sync::atomic::Ordering::SeqCst);
            project_policy(&life, port, true, true);
            let error = life.execute(&proposal, CALL_SITE).unwrap_err();
            assert!(error.to_string().contains("forbids network"), "{error}");
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), fetched);
            assert_eq!(life.staged(ExtensionKind::Skill), 0);
        }

        /// The clean path: an approved change commits once, the tool result
        /// reports the inert staging, and the receipt records the outcome, so
        /// the result is never lost on the way out.
        #[test]
        fn an_approved_extension_change_commits_once_and_records_its_receipt() {
            let life = Lifetime::open("extension-clean-receipt");
            let proposal = life.prepare(CREATE, &create_args());
            let key = effect_key(&[
                "extension.skill.change",
                &life.project,
                &life.session,
                CALL_SITE,
            ]);
            let result = life.execute(&proposal, CALL_SITE).unwrap();
            assert!(result.output.contains("staged only"), "{}", result.output);
            let record = life
                .controller
                .effects
                .get(&key)
                .unwrap()
                .expect("the receipt");
            assert_eq!(record.status, EffectStatus::Completed);
            assert_eq!(record.result_ref.as_deref(), Some("summaries"));
            assert_eq!(life.staged(ExtensionKind::Skill), 1);
        }

        /// A crash between the claim and the commit: after a restart the unknown
        /// effect is still pending — surfaced, never auto-replayed or auto-closed
        /// — and a retry at the same call slot fails closed instead of staging.
        #[test]
        fn a_crashed_skill_claim_surfaces_instead_of_replaying_after_a_restart() {
            let mut life = Lifetime::open("extension-crash-claim");
            let key = {
                let proposal = life.prepare(CREATE, &create_args());
                let key = effect_key(&[
                    "extension.skill.change",
                    &life.project,
                    &life.session,
                    CALL_SITE,
                ]);
                // The run claims its call slot, then crashes before committing.
                life.controller
                    .effects
                    .begin(&key, &format!("{CALL_SITE}:crashed"))
                    .unwrap();
                drop(proposal);
                key
            };
            life = life.restart();
            let pending = life.controller.effects.get(&key).unwrap();
            assert!(pending.is_some(), "the crashed claim survived the restart");
            assert_eq!(pending.unwrap().status, EffectStatus::Pending);
            assert_eq!(
                life.staged(ExtensionKind::Skill),
                0,
                "nothing committed before the crash"
            );
            // A resumed run may prepare a fresh proposal for the still-free
            // target, but the claimed call slot refuses to run again.
            let proposal = life.prepare(CREATE, &create_args());
            let error = life.execute(&proposal, CALL_SITE).unwrap_err();
            assert!(error.to_string().contains("was not replayed"), "{error}");
            assert_eq!(
                life.staged(ExtensionKind::Skill),
                0,
                "the claimed slot never re-stages"
            );
        }

        /// A crash between the commit and the receipt: after a restart the
        /// recorded outcome (the staged inert record) survives, the receipt stays
        /// an honest unknown effect, and a retry at the same call slot surfaces
        /// instead of re-staging.
        #[test]
        fn a_restart_after_a_committed_change_keeps_the_recorded_outcome() {
            let mut life = Lifetime::open("extension-crash-commit");
            let proposal = life.prepare(CREATE, &create_args());
            let key = effect_key(&[
                "extension.skill.change",
                &life.project,
                &life.session,
                CALL_SITE,
            ]);
            // The run claims its call slot and commits, then crashes before the
            // receipt is saved.
            life.controller
                .effects
                .begin(&key, &format!("{CALL_SITE}:crashed"))
                .unwrap();
            let PreparedExtensionChange::Skill(change) = &proposal.change else {
                panic!("a skill proposal stages a skill change")
            };
            life.controller.execute_skill_change(change, true).unwrap();
            life = life.restart();
            // The recorded outcome survived: one staged record, still inert.
            assert_eq!(life.staged(ExtensionKind::Skill), 1);
            let records = life
                .controller
                .extensions
                .list(Some(&life.project), Some(ExtensionKind::Skill))
                .unwrap();
            assert_eq!(records[0].status, ExtensionStatus::Available);
            assert!(!records[0].trusted);
            // The receipt is still an unknown effect: pending, not auto-closed.
            let pending = life
                .controller
                .effects
                .get(&key)
                .unwrap()
                .expect("the receipt");
            assert_eq!(pending.status, EffectStatus::Pending);
            // A retry at the same call slot surfaces instead of re-staging.
            let error = life.execute(&proposal, CALL_SITE).unwrap_err();
            assert!(error.to_string().contains("was not replayed"), "{error}");
            assert_eq!(
                life.staged(ExtensionKind::Skill),
                1,
                "the retry never re-stages"
            );
        }

        /// The MCP domain keeps its own effect-key family: a crashed MCP claim
        /// also surfaces after a restart and stages nothing.
        #[test]
        fn a_crashed_mcp_claim_surfaces_after_a_restart() {
            let mut life = Lifetime::open("extension-crash-mcp");
            let key = {
                let proposal = life.prepare(MCP_ADD, &mcp_args());
                let key = effect_key(&[
                    "extension.mcp.change",
                    &life.project,
                    &life.session,
                    MCP_SITE,
                ]);
                life.controller
                    .effects
                    .begin(&key, &format!("{MCP_SITE}:crashed"))
                    .unwrap();
                drop(proposal);
                key
            };
            life = life.restart();
            let pending = life.controller.effects.get(&key).unwrap();
            assert!(
                pending.is_some(),
                "the crashed MCP claim survived the restart"
            );
            assert_eq!(pending.unwrap().status, EffectStatus::Pending);
            assert_eq!(
                life.staged(ExtensionKind::Mcp),
                0,
                "nothing committed before the crash"
            );
            let proposal = life.prepare(MCP_ADD, &mcp_args());
            let error = life.execute(&proposal, MCP_SITE).unwrap_err();
            assert!(error.to_string().contains("was not replayed"), "{error}");
            assert_eq!(
                life.staged(ExtensionKind::Mcp),
                0,
                "the claimed MCP slot never re-stages"
            );
        }
    }
}
