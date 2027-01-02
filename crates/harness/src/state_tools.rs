//! Read-only tools over the controller's own state for chat: agents, the
//! tool catalogue, project settings, profiles, permissions, usage, recipes,
//! providers, card transcripts and classic memory recall. They answer with
//! recorded state only; nothing here changes the project, and no output
//! carries a secret value.

use crate::controller::Controller;
use crate::tools::{ToolContext, ToolError, ToolResult};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const PROMPT_CAP: usize = 8_000;
const BODY_CAP: usize = 1_000;
const TRANSCRIPT_CAP: usize = 4_000;
const PAGE_MAX: usize = 200;

fn ok(output: Value) -> Result<ToolResult, ToolError> {
    Ok(ToolResult {
        output: output.to_string(),
        log_handle: None,
        revision: None,
    })
}
fn no_args(args: &Value, tool: &str) -> Result<(), ToolError> {
    if !args.as_object().is_some_and(|fields| fields.is_empty()) {
        return Err(ToolError::BadArguments(format!(
            "{tool} accepts no arguments"
        )));
    }
    Ok(())
}

fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ToolError::BadArguments(format!("missing '{key}'")))
}

fn project<'a>(ctx: &'a ToolContext<'_>) -> Result<&'a str, ToolError> {
    ctx.services
        .project
        .as_deref()
        .ok_or_else(|| ToolError::EgressDenied("This tool needs a project scope".into()))
}

fn cap(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[truncated, {} bytes total]", &text[..end], text.len())
}

/// One bounded JSON row per profile reference of an agent name.
fn profiles_using(profiles: &[crate::profiles::Profile], agent: &str) -> Vec<String> {
    profiles
        .iter()
        .filter(|profile| profile.config.agent.as_deref() == Some(agent))
        .map(|profile| profile.id.clone())
        .collect()
}

fn permission_summary(controller: &Controller, agent: &str) -> Value {
    let saved = controller.permissions.saved(agent).unwrap_or(false);
    if !saved {
        return json!({
            "saved": false,
            "default": "deny",
            "note": "No saved policy: the built-in deny-all default applies until a policy is saved."
        });
    }
    match controller.permissions.get(agent) {
        Ok(set) => json!({
            "saved": true,
            "default": set.default,
            "rule_count": set.rules.len(),
        }),
        Err(err) => json!({"saved": true, "error": err}),
    }
}

fn scope_label(scope: &crate::agents::AgentScope) -> Value {
    match scope {
        crate::agents::AgentScope::Global => json!("global"),
        crate::agents::AgentScope::Project(_) => json!("project"),
    }
}

fn phase_target(target: &Option<crate::model_routing::PhaseTarget>) -> Value {
    match target {
        Some(target) => serde_json::to_value(target).unwrap_or(Value::Null),
        None => Value::Null,
    }
}

pub fn agents_list(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    no_args(args, "agents_list")?;
    let project_id = project(ctx)?;
    let profiles = controller
        .profiles
        .list(project_id)
        .map_err(ToolError::Workspace)?;
    let mut agents = vec![controller.agents.global().map_err(ToolError::Workspace)?];
    for agent in controller
        .agents
        .list_for_project(project_id)
        .map_err(ToolError::Workspace)?
    {
        if !agents
            .iter()
            .any(|saved: &crate::agents::AgentDefinition| saved.name == agent.name)
        {
            agents.push(agent);
        }
    }
    let rows: Vec<Value> = agents
        .iter()
        .map(|agent| {
            json!({
                "name": agent.name,
                "scope": scope_label(&agent.scope),
                "model": agent.model,
                "tool_allow": agent.tool_allow,
                "permissions": permission_summary(controller, &agent.name),
                "in_use_by": {"profiles": profiles_using(&profiles, &agent.name)},
            })
        })
        .collect();
    ok(json!({"agents": rows, "note": "agent_show returns the full definition of one agent."}))
}

pub fn agent_show(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    let name = string_arg(args, "name")?;
    let scope = args.get("scope").and_then(Value::as_str);
    if let Some(scope) = scope {
        if !matches!(scope, "project" | "global") {
            return Err(ToolError::BadArguments(
                "scope must be project or global".into(),
            ));
        }
    }
    let project_id = project(ctx)?;
    let agent = match scope {
        Some("project") => controller
            .agents
            .list_for_project(project_id)
            .map_err(ToolError::Workspace)?
            .into_iter()
            .find(|agent| {
                agent.name == name && matches!(agent.scope, crate::agents::AgentScope::Project(_))
            })
            .ok_or_else(|| {
                ToolError::Denied(format!(
                    "No project-scoped agent named '{name}' in this project."
                ))
            })?,
        Some("global") => {
            let orchestrator = controller.agents.global().map_err(ToolError::Workspace)?;
            if name == orchestrator.name {
                orchestrator
            } else {
                controller
                    .agents
                    .global_agents()
                    .map_err(ToolError::Workspace)?
                    .into_iter()
                    .find(|agent| agent.name == name)
                    .ok_or_else(|| ToolError::Denied(format!("No global agent named '{name}'.")))?
            }
        }
        None => match controller
            .agents
            .resolve(name, project_id)
            .map_err(ToolError::Workspace)?
        {
            Some(agent) => agent,
            None => {
                let orchestrator = controller.agents.global().map_err(ToolError::Workspace)?;
                if name == orchestrator.name {
                    orchestrator
                } else {
                    return Err(ToolError::Denied(format!(
                        "No agent named '{name}' in this project."
                    )));
                }
            }
        },
        Some(_) => unreachable!("validated above"),
    };
    let profiles = controller
        .profiles
        .list(project_id)
        .map_err(ToolError::Workspace)?;
    let mut sessions = Vec::new();
    let mut session_count = 0;
    if let Ok(all) = controller.sessions.list(Some(project_id)) {
        for session in all.iter().filter(|session| session.agent == agent.name) {
            session_count += 1;
            if sessions.len() < 20 {
                sessions.push(json!({"id": session.id, "status": session.status}));
            }
        }
    }
    let permissions = match controller.permissions.saved(&agent.name) {
        Ok(true) => controller
            .permissions
            .get(&agent.name)
            .map(|set| json!({"saved": true, "policy": set})),
        Ok(false) => Ok(json!({
            "saved": false,
            "default": "deny",
            "note": "No saved policy: the built-in deny-all default applies until a policy is saved."
        })),
        Err(err) => Err(err),
    }
    .map_err(ToolError::Workspace)?;
    ok(json!({
        "name": agent.name,
        "scope": scope_label(&agent.scope),
        "model": agent.model,
        "planner_model": phase_target(&agent.planner_model),
        "editor_model": phase_target(&agent.editor_model),
        "tool_allow": agent.tool_allow,
        "permissions": permissions,
        "in_use_by": {
            "profiles": profiles_using(&profiles, &agent.name),
            "sessions": sessions,
            "session_count": session_count,
        },
        // Redact before capping: a cut inside a credential would otherwise
        // leak a fragment of it.
        "system_prompt": cap(
            &crate::traces::TraceStore::redact(&agent.system_prompt),
            PROMPT_CAP,
        ),
        "soul_md": cap(
            &crate::traces::TraceStore::redact(&agent.soul_md),
            PROMPT_CAP,
        ),
    }))
}

/// First line of a schema description, bounded, as a one-line purpose.
fn purpose(description: &str) -> String {
    let line = description.lines().next().unwrap_or_default().trim();
    cap(line, 220)
}

pub fn tool_catalog(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
    tool_allow: &[String],
) -> Result<ToolResult, ToolError> {
    no_args(args, "tool_catalog")?;
    let profile = ctx
        .services
        .profile
        .as_ref()
        .map(|profile| profile.id.clone());
    let rows = crate::server::tool_catalogue::catalogue(
        controller,
        ctx.services.project.as_deref(),
        profile.as_deref(),
    )
    .map_err(ToolError::Workspace)?;
    let owner = ctx.owner.clone();
    let scope_project = ctx.services.project.clone();
    let saved_policy = controller.permissions.saved(&owner).unwrap_or(false);
    let policy = if saved_policy {
        controller.permissions.get(&owner).ok()
    } else {
        None
    };
    let mut known: BTreeMap<String, Value> = BTreeMap::new();
    for row in rows.as_array().into_iter().flatten() {
        let Some(name) = row["name"].as_str() else {
            continue;
        };
        let source = row["source"]["kind"].as_str().unwrap_or("builtin");
        let visible = tool_allow.is_empty() || tool_allow.iter().any(|tool| tool == name);
        let visible = visible
            && match &policy {
                Some(set) => set.advertises(scope_project.as_deref().unwrap_or_default(), name),
                None => true,
            };
        known.insert(
            name.to_string(),
            json!({
                "name": name,
                "purpose": purpose(row["description"].as_str().unwrap_or_default()),
                "source": source,
                "visible_to_current_agent": visible,
            }),
        );
    }
    // Agent change tools are valid allow-list names but are not in the HTTP
    // catalogue; report them from their own schemas.
    for tool in crate::agent_change_tool::TOOLS {
        if known.contains_key(tool) {
            continue;
        }
        let visible = (tool_allow.is_empty() || tool_allow.iter().any(|t| t == tool))
            && match &policy {
                Some(set) => set.advertises(scope_project.as_deref().unwrap_or_default(), tool),
                None => true,
            };
        known.insert(
            tool.to_string(),
            json!({
                "name": tool,
                "purpose": purpose(crate::agent_change_tool::schema(tool)["description"].as_str().unwrap_or_default()),
                "source": "builtin",
                "visible_to_current_agent": visible,
            }),
        );
    }
    // The skill proposal tools follow the same reporting rule.
    for tool in crate::extension_change_tool::TOOLS {
        if known.contains_key(tool) {
            continue;
        }
        let visible = (tool_allow.is_empty() || tool_allow.iter().any(|t| t == tool))
            && match &policy {
                Some(set) => set.advertises(scope_project.as_deref().unwrap_or_default(), tool),
                None => true,
            };
        known.insert(
            tool.to_string(),
            json!({
                "name": tool,
                "purpose": purpose(crate::extension_change_tool::schema(tool)["description"].as_str().unwrap_or_default()),
                "source": "builtin",
                "visible_to_current_agent": visible,
            }),
        );
    }
    let mut tools: Vec<Value> = known.into_values().collect();
    tools.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["name"].as_str().unwrap_or_default())
    });
    ok(json!({
        "tools": tools,
        "note": "Names are candidates for an agent's tool_allow; each call is still checked by policy. Edit agents with agent_edit."
    }))
}

pub fn settings_show(
    args: &Value,
    ctx: &ToolContext<'_>,
    state_dir: Option<&std::path::Path>,
) -> Result<ToolResult, ToolError> {
    no_args(args, "settings_show")?;
    let project_id = project(ctx)?;
    let board = ctx
        .board
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no board".to_string()))?;
    let settings = board
        .project_settings(project_id)
        .map_err(|err| ToolError::Workspace(err.to_string()))?;
    let mut value =
        serde_json::to_value(&settings).map_err(|err| ToolError::Workspace(err.to_string()))?;
    // The run-budget limits are recorded project state. Unset minute and
    // cost limits serialize away, and an absent field would read as
    // "unknown" rather than "no limit", so report them as null.
    for field in ["max_minutes", "max_cost_usd"] {
        if value.get(field).is_none() {
            value[field] = Value::Null;
        }
    }
    let effective = crate::sandbox::Sandbox {
        settings,
        state_dir: state_dir.map(Into::into),
        project: Some(project_id.to_string()),
        ..Default::default()
    }
    .effective();
    ok(json!({"settings": value, "effective_sandbox": effective}))
}

fn profile_row(profile: &crate::profiles::Profile) -> Value {
    json!({
        "id": profile.id,
        "name": profile.config.name,
        "description": profile.config.description,
        "archived": profile.archived,
        "memory_mode": profile.config.memory_mode,
        "context_mode": profile.config.context_mode,
        "agent": profile.config.agent,
        "model": phase_target(&profile.config.model),
        "permissions": {
            "default": profile.config.permissions.default,
            "rule_count": profile.config.permissions.rules.len(),
        },
        "skill_count": profile.config.skill_ids.len(),
        "secret_refs": profile.config.secret_refs,
    })
}

pub fn profiles_list(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    no_args(args, "profiles_list")?;
    let project_id = project(ctx)?;
    let profiles = controller
        .profiles
        .list(project_id)
        .map_err(ToolError::Workspace)?;
    let rows: Vec<Value> = profiles.iter().map(profile_row).collect();
    ok(json!({"profiles": rows}))
}

pub fn profile_show(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    let id = string_arg(args, "id")?;
    let project_id = project(ctx)?;
    let profile = controller
        .profiles
        .get(project_id, id)
        .map_err(ToolError::Workspace)?;
    ok(json!({
        "id": profile.id,
        "project_id": profile.project_id,
        "archived": profile.archived,
        "config": profile.config,
    }))
}

pub fn permissions_show(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    let agent = args
        .get("agent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&ctx.owner)
        .to_string();
    let saved = controller.permissions.saved(&agent).unwrap_or(false);
    let policy = if saved {
        controller
            .permissions
            .get(&agent)
            .map(|set| json!({"saved": true, "policy": set}))
            .map_err(ToolError::Workspace)?
    } else {
        json!({
            "saved": false,
            "default": "deny",
            "note": "No saved policy: the built-in deny-all default applies until a policy is saved."
        })
    };
    let mut pending = controller
        .permissions
        .pending(Some(&agent))
        .map_err(ToolError::Workspace)?;
    pending.retain(|request| request.tool != crate::chat_agent_create::NAME);
    let rows: Vec<Value> = pending
        .iter()
        .map(|request| {
            json!({
                "id": request.id,
                "tool": request.tool,
                "agent": request.agent,
                "state": request.state,
                "created_at": request.created_at,
                "project": request.project,
                "session": request.session,
                "has_proposal": request.proposal.is_some(),
            })
        })
        .collect();
    ok(json!({
        "agent": agent,
        "policy": policy,
        "pending_approvals": rows,
        "note": "Approvals are granted by the signed-in operator in the panel; this tool never approves."
    }))
}

pub fn usage_show(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    no_args(args, "usage_show")?;
    let project_id = project(ctx)?;
    let view =
        crate::spending::project_view(controller, project_id).map_err(ToolError::Workspace)?;
    ok(view)
}

pub fn recipes_list(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    no_args(args, "recipes_list")?;
    let project_id = project(ctx)?;
    let list = crate::recipes::list(controller, project_id).map_err(ToolError::Workspace)?;
    ok(list)
}

fn auth_summary(auth: &crate::provider_config::AuthSource) -> Value {
    use crate::provider_config::AuthSource;
    match auth {
        AuthSource::None => json!({"type": "none"}),
        AuthSource::Env { var } => json!({"type": "env", "var": var}),
        AuthSource::File { path } => json!({"type": "file", "path": path}),
        // The inline value never leaves the controller.
        AuthSource::Inline { .. } => json!({"type": "inline"}),
        AuthSource::Antigravity { .. } => json!({"type": "antigravity"}),
        AuthSource::OAuth { preset, .. } => json!({"type": "oauth", "preset": preset}),
    }
}

pub fn providers_list(args: &Value, ctx: &ToolContext<'_>) -> Result<ToolResult, ToolError> {
    no_args(args, "providers_list")?;
    let saved = ctx
        .services
        .providers
        .and_then(|store| store.list().ok())
        .ok_or_else(|| {
            ToolError::Workspace("The configured provider inventory is unavailable.".into())
        })?;
    let rows: Vec<Value> = saved
        .into_iter()
        .map(|provider| {
            let mut models = provider.models.clone();
            // Capability markers share the stored list but are not model IDs.
            models.retain(|id| !id.trim().is_empty() && !id.starts_with("capability:"));
            models.sort();
            models.dedup();
            let concurrency = ctx
                .services
                .concurrency
                .as_deref()
                .and_then(|gate| gate.limit_for(&provider.id).ok().flatten());
            json!({
                "id": provider.id,
                "name": provider.name,
                "kind": provider.kind,
                "protocol": provider.protocol,
                "models": models,
                "enabled": provider.enabled,
                "default_model": Some(provider.model).filter(|model| !model.trim().is_empty()),
                "concurrency": concurrency,
                "auth": auth_summary(&provider.auth),
            })
        })
        .collect();
    ok(json!({"providers": rows, "inference_verified": false}))
}

pub fn provider_test(controller: &Controller, args: &Value) -> Result<ToolResult, ToolError> {
    let id = string_arg(args, "provider_id")?;
    let probe = controller.test_provider(id).map_err(ToolError::Workspace)?;
    ok(json!({
        "provider_id": id,
        "ok": probe.ok,
        "status": probe.status,
        "models": probe.models,
        "error": probe.error,
    }))
}

pub fn card_transcript_read(
    controller: &Controller,
    args: &Value,
    ctx: &ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    // Fail closed without a project scope, like the other state tools, and
    // only read runs recorded for a card in the caller's own project.
    let project = project(ctx)?;
    let card_id = string_arg(args, "card_id")?;
    let card = controller
        .board
        .card(card_id)
        .map_err(|err| ToolError::Workspace(err.to_string()))?;
    if card.project_id != project {
        return Err(ToolError::Denied(format!(
            "Card '{card_id}' does not belong to this project."
        )));
    }
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, PAGE_MAX as u64) as usize;
    let sessions = controller
        .sessions
        .card_sessions(card_id)
        .map_err(|err| ToolError::Workspace(err.to_string()))?;
    let session = match args.get("session_id").and_then(Value::as_str) {
        Some(requested) => {
            let card = controller
                .sessions
                .card_for_session(requested)
                .map_err(|err| ToolError::Workspace(err.to_string()))?;
            if card.as_deref() != Some(card_id) {
                return Err(ToolError::Denied(format!(
                    "Session '{requested}' does not belong to card '{card_id}'."
                )));
            }
            requested.to_string()
        }
        None => sessions
            .first()
            .ok_or_else(|| {
                ToolError::Workspace(format!("Card '{card_id}' has no recorded run session."))
            })?
            .clone(),
    };
    let entries = controller
        .sessions
        .recorded_transcript(&session)
        .map_err(|err| ToolError::Workspace(err.to_string()))?;
    let total = entries.len();
    let page: Vec<Value> = entries
        .iter()
        .skip(offset as usize)
        .take(limit)
        .map(|entry| {
            json!({
                "index": entry.index,
                "at": entry.at,
                "role": entry.role,
                "text": cap(&entry.text, TRANSCRIPT_CAP),
                "reverted": entry.reverted,
            })
        })
        .collect();
    let next = offset as usize + page.len();
    ok(json!({
        "card_id": card_id,
        "session_id": session,
        "sessions": sessions,
        "session_count": sessions.len(),
        "total_entries": total,
        "offset": offset,
        "limit": limit,
        "entries": page,
        "next_offset": (next < total).then_some(next),
    }))
}

pub fn memory_search(args: &Value, ctx: &ToolContext<'_>) -> Result<ToolResult, ToolError> {
    if !crate::profiles::memory_tool_available(ctx.services.profile.as_deref(), "memory_search") {
        return Err(ToolError::EgressDenied(
            "memory_search is unavailable in this memory mode".into(),
        ));
    }
    let store = ctx
        .services
        .memory
        .as_ref()
        .ok_or_else(|| ToolError::Workspace("no memory store".to_string()))?;
    let query = string_arg(args, "query")?;
    if query.chars().count() > 500 {
        return Err(ToolError::BadArguments("query is too long".into()));
    }
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(8)
        .clamp(1, 32) as usize;
    let scope = match args.get("scope").and_then(Value::as_str) {
        None | Some("project") => match ctx.services.project.as_deref() {
            Some(id) => crate::memory_graph::MemoryScope::Project { id: id.into() },
            None => crate::memory_graph::MemoryScope::Global,
        },
        Some("user") => crate::memory_graph::MemoryScope::Global,
        Some(other) => {
            return Err(ToolError::BadArguments(format!(
                "scope must be project or user, got '{other}'"
            )))
        }
    };
    let hits = store
        .recall(
            query,
            &crate::memory_graph::MemoryFilter {
                scope: Some(scope),
                kind: None,
                tag: None,
                include_inactive: false,
                limit,
            },
        )
        .map_err(|err| ToolError::Workspace(err.to_string()))?;
    let rows: Vec<Value> = hits
        .iter()
        .map(|hit| {
            json!({
                "id": hit.entry.id,
                "title": hit.entry.title,
                "kind": hit.entry.kind,
                "scope": hit.entry.scope,
                "tags": hit.entry.tags,
                "status": hit.entry.status,
                "salience": hit.entry.salience,
                "confidence": hit.entry.confidence,
                "score": hit.score,
                "body": cap(&hit.entry.body, BODY_CAP),
            })
        })
        .collect();
    ok(json!({"hits": rows, "count": rows.len()}))
}
