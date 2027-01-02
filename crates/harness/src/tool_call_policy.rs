//! Decisions at the tool dispatch seam. Waiting and executing stay with the caller.

use crate::board::Board;
use crate::editor_chat::{Editor, TOOLS as EDITOR_TOOLS};
use crate::harness_notice::{HarnessNoticeKind, PluginHook};
use crate::run_context::{RunContext, RunKind};
use crate::tool_permissions::{
    ApprovalDecision, ApprovalRequest, ApprovalState, PermissionStore, ToolCheck,
};
use crate::tools::{NetworkPolicy, ToolContext, ToolEgress};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(crate) struct Call<'a> {
    pub id: &'a str,
    pub tool: &'a str,
    pub args: &'a Value,
}

impl<'a> From<&'a crate::agent::ToolCall> for Call<'a> {
    fn from(call: &'a crate::agent::ToolCall) -> Self {
        Self {
            id: &call.id,
            tool: &call.name,
            args: &call.arguments,
        }
    }
}

pub(crate) enum Dispatch<'a> {
    Agent {
        editor: Option<&'a Editor<'a>>,
        plugins: Option<&'a crate::plugin_api::PluginStore>,
        notice: Option<&'a dyn Fn(HarnessNoticeKind)>,
        egress: &'a ToolEgress,
        cancellation: Option<&'a crate::subagents::Cancellation>,
        agent_proposal: Option<&'a Value>,
    },
    Inline,
    CustomCommand,
    RecipeCheck,
    Heartbeat,
    Parallel {
        editor: Option<&'a Editor<'a>>,
    },
    ParallelHook {
        plugins: Option<&'a crate::plugin_api::PluginStore>,
        notice: Option<&'a dyn Fn(HarnessNoticeKind)>,
        egress: &'a ToolEgress,
        cancellation: Option<&'a crate::subagents::Cancellation>,
    },
    Prefill,
    Redirect {
        initial: &'a str,
    },
}

#[derive(Debug)]
pub(crate) enum Decision<'a> {
    Allow(Allowance),
    Ask(Question<'a>),
    Deny(Denial),
}

#[derive(Debug)]
pub(crate) struct Allowance {
    pub bound: Option<Value>,
    pub approved: bool,
}

#[derive(Debug)]
pub(crate) enum Denial {
    /// The agent reports early platform and plan refusals as tool results.
    Early(String),
    Hook(String),
    Allowlist(String),
    Binding(String),
    Rule(String),
}

impl Denial {
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Early(reason)
            | Self::Hook(reason)
            | Self::Allowlist(reason)
            | Self::Binding(reason)
            | Self::Rule(reason) => reason.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    call_id: String,
    tool: String,
    args_hash: String,
    resources_hash: String,
    scope_hash: String,
}

impl Binding {
    fn new(run: &RunContext<'_>, call: Call<'_>, args: &Value, check: &ToolCheck) -> Self {
        let digest = |value: &Value| crate::types::revision_of(value.to_string().as_bytes());
        let scope = run.approval_scope();
        Self {
            call_id: call.id.into(),
            tool: call.tool.into(),
            args_hash: digest(args),
            resources_hash: digest(&json!(check.resources)),
            scope_hash: digest(&json!([
                run.agent(),
                scope.project,
                scope.session,
                scope.caller
            ])),
        }
    }
}

#[derive(Clone, Copy)]
enum Hook {
    ObserveToolCall,
    ControlToolCall,
    PermissionEvaluate,
}

#[derive(Debug)]
pub(crate) struct Question<'a> {
    request: ApprovalRequest,
    store: &'a PermissionStore,
    binding: Binding,
    check: ToolCheck,
    hooks: [bool; 3],
}

pub(crate) struct Answer {
    binding: Binding,
    check: ToolCheck,
    hooks: [bool; 3],
    decision: ApprovalDecision,
}

impl Question<'_> {
    /// The store records the operator's answer and validates the selected
    /// remember scope. The policy still requires a fresh decision to run.
    pub(crate) fn wait(
        self,
        wait: Duration,
        cancelled: impl Fn() -> bool,
        on_pending: impl FnOnce(&ApprovalRequest),
        on_heartbeat: Option<&dyn Fn()>,
    ) -> Result<Result<Answer, String>, String> {
        if self.request.state == ApprovalState::Pending {
            on_pending(&self.request);
        }
        let mut decision = self.store.take_decision(
            &self.request.id,
            Instant::now() + wait,
            &cancelled,
            on_heartbeat,
        )?;
        if cancelled() {
            let _ = self.store.deny(&self.request.id);
            return Err("session stopped".into());
        }
        if decision.is_none() && crate::agent_change_tool::exact_approval(&self.request.tool) {
            // Exact proposals cannot resume after the wait expires.
            if self.store.expire_pending(&self.request.id)? {
                let waited = if wait.subsec_nanos() > 0 {
                    format!("{} milliseconds", wait.as_millis())
                } else {
                    format!("{} seconds", wait.as_secs())
                };
                if self.request.tool == crate::sandbox_install::NAME {
                    return Err(format!("Install approval expired after {waited}. Nothing was installed. Report the missing dependency; do not repeat this request automatically."));
                }
                return Err(format!("The agent change approval expired after {waited}. Nobody decided. Call {} again to create a new approval request.", self.request.tool));
            } else {
                decision = self.store.take_decision(
                    &self.request.id,
                    Instant::now(),
                    &cancelled,
                    on_heartbeat,
                )?;
            }
        }
        Ok(match decision {
            None => Err(self.request.id),
            Some(decision) => Ok(Answer {
                binding: self.binding,
                check: self.check,
                hooks: self.hooks,
                decision,
            }),
        })
    }
}

/// Controller-state read tools exist for chat runs. Card, child, recipe and
/// other runs keep their schemas small; the chat guide carries the rule.
const CHAT_ONLY_TOOLS: &[&str] = &[
    "agents_list",
    "agent_show",
    "tool_catalog",
    "settings_show",
    "profiles_list",
    "profile_show",
    "permissions_show",
    "usage_show",
    "recipes_list",
    "providers_list",
    "provider_test",
    "card_transcript_read",
    "memory_search",
];

fn planning_tool(name: &str) -> bool {
    crate::event_memory::is_tool(name)
        || crate::working_context::is_tool(name)
        || crate::board_tools::WriteTool::find(name).is_some_and(|tool| tool.proposal())
        || matches!(
            name,
            "read"
                | "editor_read"
                | "update_plan"
                | "glob"
                | "grep"
                | "symbol_navigation"
                | "repo_map"
                | "diagnostics"
                | "ast"
                | "board_inspect"
                | "skills_list"
                | "skill_view"
                | "web_fetch"
                | "web_search"
                | "docs_list"
                | "docs_search"
                | "handbook_search"
                | "docs_read"
                | "plugin_settings"
                | "provider_models_list"
                | "provider_web_search"
                | "web_lookup"
                | "agents_list"
                | "agent_show"
                | "tool_catalog"
                | "settings_show"
                | "profiles_list"
                | "profile_show"
                | "permissions_show"
                | "usage_show"
                | "recipes_list"
                | "providers_list"
                | "provider_test"
                | "memory_search"
        )
}

fn check_plan(read_only: bool, name: &str, args: &Value) -> Result<(), String> {
    let query = match name {
        // No path means cargo check; AST rewrites and single-card inspection
        // are not queries in a plan phase.
        "diagnostics" => args["path"]
            .as_str()
            .is_some_and(|path| !path.trim().is_empty()),
        "ast" => {
            args["action"] == "search" && args.get("rewrite").is_none() && args["apply"] != true
        }
        "board_inspect" => args["card_id"]
            .as_str()
            .is_none_or(|id| id.trim().is_empty()),
        "board_create_card" => args.get("parent_id").is_none(),
        _ => planning_tool(name),
    };
    if read_only && !query {
        Err(format!("plan mode: read only ({name})"))
    } else {
        Ok(())
    }
}

fn shell_denied(run: &RunContext<'_>) -> Result<bool, Denial> {
    let project = run.project().unwrap_or_default();
    let mut sets = Vec::new();
    if let Some(store) = run.permissions() {
        sets.push(store.get(run.agent()).map_err(Denial::Rule)?);
        for ancestor in run.ancestors() {
            sets.push(store.get(ancestor).map_err(Denial::Rule)?);
        }
    }
    Ok(sets
        .iter()
        .chain(run.ceilings())
        .any(|set| !set.advertises(project, "managed_shell")))
}

/// A run that may ask for root: a chat or card worker on a system that can do
/// it. Plan mode, the heartbeat and read-only agents may not.
fn root_request_run(run: &RunContext<'_>) -> bool {
    cfg!(all(unix, not(target_os = "android")))
        && !run.platform().app_private()
        && run.kind() != RunKind::Heartbeat
        && !run.workspace_read_only()
}

/// Whether the prompt of a run names the root request tool.
pub(crate) fn offers_root_request(run: &RunContext<'_>) -> bool {
    let mut schema = vec![json!({"name": crate::root_access::TOOL, "input_schema": {}})];
    schema = visible_tools(run, schema, None, true, false).unwrap_or_default();
    !schema.is_empty()
}

/// Legacy aliases retained for dispatch compatibility but omitted from
/// advertised schemas so models see one canonical tool per operation.
const LEGACY_ALIAS_TOOLS: &[&str] = &["ask_operator", "web_lookup", "provider_models_list"];

pub(crate) fn visible_tools(
    run: &RunContext<'_>,
    schemas: Vec<Value>,
    editor: Option<&Editor<'_>>,
    advertise_ceilings: bool,
    narrow_plan_schemas: bool,
) -> Result<Vec<Value>, String> {
    let mut sets = Vec::new();
    if let Some(store) = run.permissions() {
        sets.push(store.get(run.agent())?);
        for ancestor in run.ancestors() {
            sets.push(store.get(ancestor)?);
        }
    }
    let providers = run.wiring().providers.or_else(|| {
        run.wiring()
            .interactions
            .map(|ctx| ctx.controller.providers.as_ref())
    });
    let mut visible = Vec::new();
    for mut schema in schemas {
        let Some(name) = schema["name"].as_str() else {
            continue;
        };
        let project = run.project().unwrap_or_default();
        if LEGACY_ALIAS_TOOLS.contains(&name) {
            continue;
        }
        if let Some(capability) = crate::provider_capabilities::Capability::ALL
            .into_iter()
            .find(|cap| cap.tool_name() == name)
        {
            let available = providers.is_some_and(|store| {
                crate::provider_capabilities::capable_providers(store, capability)
                    .is_ok_and(|list| !list.is_empty())
            });
            if !available {
                continue;
            }
        }
        if name == "handbook_search"
            && !run.wiring().interactions.is_some_and(|ctx| {
                crate::experiments::handbook::enabled(ctx.controller, project).unwrap_or(false)
            })
        {
            continue;
        }
        if !run.platform().allows_tool(name)
            || (CHAT_ONLY_TOOLS.contains(&name) && run.kind() != RunKind::Chat)
            || (crate::board_tools::WriteTool::find(name).is_some()
                && (run.permissions().is_none() || run.project().is_none()))
            || !crate::profiles::memory_tool_available(run.profile(), name)
            || crate::working_context::is_tool(name) && !run.self_managed_context()
            || (run.workspace_read_only() && !planning_tool(name))
            || (name == crate::root_access::TOOL && !root_request_run(run))
            || run
                .profile()
                .is_some_and(|profile| !profile.tool_available(name))
            || !run.allows(name)
            || (matches!(name, "resource_run" | "root_request")
                && (!run.allows("managed_shell")
                    || run
                        .profile()
                        .is_some_and(|profile| !profile.tool_available("managed_shell"))
                    || sets
                        .iter()
                        .any(|set| !set.advertises(project, "managed_shell"))
                    || (advertise_ceilings
                        && run
                            .ceilings()
                            .iter()
                            .any(|set| !set.advertises(project, "managed_shell")))))
            || (EDITOR_TOOLS.contains(&name) && editor.is_none_or(|editor| !editor.supports(name)))
            || sets.iter().any(|set| !set.advertises(project, name))
            || (advertise_ceilings
                && run
                    .ceilings()
                    .iter()
                    .any(|set| !set.advertises(project, name)))
        {
            continue;
        }
        if run.workspace_read_only() {
            match name {
                "board_inspect" if narrow_plan_schemas => {
                    schema["input_schema"] = json!({"type":"object","properties":{}})
                }
                "diagnostics" if narrow_plan_schemas => {
                    schema["input_schema"]["required"] = json!(["path"])
                }
                "ast" if narrow_plan_schemas => {
                    schema["input_schema"]["properties"]["action"]["enum"] = json!(["search"])
                }
                "board_create_card" => {
                    if let Some(fields) = schema["input_schema"]["properties"].as_object_mut() {
                        fields.remove("parent_id");
                    }
                }
                _ => {}
            }
        }
        visible.push(schema);
    }
    // Sort deterministically by tool name so prompt/KV caches across hosted
    // and local servers never miss due to non-deterministic tool ordering.
    visible.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["name"].as_str().unwrap_or_default())
    });
    Ok(visible)
}

pub(crate) fn egress_for(offline: bool, local_only: bool) -> ToolEgress {
    ToolEgress {
        policy: if offline {
            NetworkPolicy::Offline
        } else if local_only {
            NetworkPolicy::LocalOnly
        } else {
            NetworkPolicy::Online
        },
    }
}

pub(crate) fn plugin_http_allowed(
    run: &RunContext<'_>,
    board: Option<&Board>,
    egress: &ToolEgress,
) -> bool {
    if run.workspace_read_only() || egress.policy != NetworkPolicy::Online {
        return false;
    }
    let mut settings = match (board, run.project()) {
        (Some(board), Some(project)) => match board.project_settings(project) {
            Ok(settings) => settings,
            Err(_) => return false,
        },
        _ => Default::default(),
    };
    if let Some(profile) = run.profile() {
        profile.restrict_sandbox(&mut settings);
    }
    !settings.network_forbidden()
}

fn preflight(run: &RunContext<'_>, tool: &str, args: &Value) -> Result<(), Denial> {
    if CHAT_ONLY_TOOLS.contains(&tool) && run.kind() != RunKind::Chat {
        return Err(Denial::Early(format!(
            "tool {tool} is only available in chat runs"
        )));
    }
    if crate::working_context::is_tool(tool) && !run.self_managed_context() {
        return Err(Denial::Early(format!(
            "tool {tool} is unavailable in this context mode"
        )));
    }
    if !crate::profiles::memory_tool_available(run.profile(), tool) {
        return Err(Denial::Early(format!(
            "tool {tool} is unavailable in this memory mode"
        )));
    }
    run.platform().check_tool(tool).map_err(Denial::Early)?;
    check_plan(run.workspace_read_only(), tool, args).map_err(Denial::Early)
}

fn allowlist(run: &RunContext<'_>, tool: &str, editor: Option<&Editor<'_>>) -> Result<(), Denial> {
    if !run.allows(tool)
        || (matches!(tool, "resource_run" | "root_request") && !run.allows("managed_shell"))
        || (tool == crate::root_access::TOOL && !root_request_run(run))
        || (EDITOR_TOOLS.contains(&tool) && editor.is_none_or(|editor| !editor.supports(tool)))
    {
        return Err(Denial::Allowlist(format!(
            "tool {tool} is not allowed for agent {}",
            run.agent()
        )));
    }
    Ok(())
}

fn check_resources(
    run: &RunContext<'_>,
    ctx: &ToolContext<'_>,
    store: &PermissionStore,
    tool: &str,
    args: &Value,
) -> Result<ToolCheck, Denial> {
    if run.profile().is_some_and(|profile| {
        !profile.tool_available(tool)
            || (tool == "resource_run" && !profile.tool_available("managed_shell"))
    }) {
        return Err(Denial::Rule(format!(
            "tool {tool} is denied by the active profile"
        )));
    }
    let evaluate = |set: &crate::tool_permissions::PermissionSet| {
        let check = |name| {
            ToolCheck::evaluate(set, name, args, ctx).map_err(|err| {
                // Reject the call before execution. An absolute filename is a
                // correctable argument error, not a request to grant access.
                if name == "read"
                    && args["path"]
                        .as_str()
                        .is_some_and(|path| std::path::Path::new(path.trim()).is_absolute())
                {
                    return Denial::Early(
                        "Read refused. Use a project-relative path without '..'. Absolute paths are not supported. No file was read.".into(),
                    );
                }
                Denial::Rule(format!("invalid permission resource for {name}: {err}"))
            })
        };
        let mut effective = check(tool)?;
        if tool == "resource_run" {
            let shell = check("managed_shell")?;
            effective.denied |= shell.denied;
            for mut resource in shell.ask {
                // A shell rule can add Ask, but not broaden the resource
                // scope of a grant remembered under resource_run.
                resource.name = effective.resources.first().and_then(|r| r.name.clone());
                if set.matching_permission(run.project(), tool, &resource, None)
                    == Some(crate::tool_permissions::ToolPermission::Allow)
                    && set.literal_command_grant(run.project(), tool, &resource)
                {
                    continue;
                }
                if !effective.ask.contains(&resource) {
                    effective.ask.push(resource);
                }
            }
        }
        Ok::<_, Denial>(effective)
    };
    let set = store.get(run.agent()).map_err(Denial::Rule)?;
    let mut effective = evaluate(&set)?;
    if crate::board_tools::WriteTool::find(tool)
        .is_some_and(|tool| tool.requires_ask_by_default(args))
    {
        for resource in &effective.resources {
            let explicit = |set: &crate::tool_permissions::PermissionSet| {
                set.matching_permission(run.project(), tool, resource, None)
                    == Some(crate::tool_permissions::ToolPermission::Allow)
            };
            if !effective.ask.contains(resource)
                && !explicit(&set)
                && !run
                    .profile()
                    .filter(|p| p.specialist())
                    .is_some_and(|p| explicit(&p.config.permissions))
            {
                effective.ask.push(resource.clone());
            }
        }
    }
    let inherited = run
        .ceilings()
        .iter()
        .chain(
            run.profile()
                .filter(|p| p.specialist())
                .map(|p| &p.config.permissions),
        )
        .map(|set| Ok(std::borrow::Cow::Borrowed(set)))
        .chain(
            run.ancestors()
                .iter()
                .map(|ancestor| store.get(ancestor).map(std::borrow::Cow::Owned)),
        );
    for ceiling in inherited {
        let parent = evaluate(ceiling.map_err(Denial::Rule)?.as_ref())?;
        effective.denied |= parent.denied;
        for resource in parent.ask {
            if !effective.ask.contains(&resource) {
                effective.ask.push(resource);
            }
        }
    }
    Ok(effective)
}

fn check_agent_change_grant(
    run: &RunContext<'_>,
    store: &PermissionStore,
    tool: &str,
    check: &ToolCheck,
) -> Result<(), Denial> {
    let denied = || Denial::Rule(format!("tool {tool} is denied for agent {}", run.agent()));
    if check.denied {
        return Err(denied());
    }
    if !crate::chat_agent_create::supports(run)
        && !crate::agent_change_tool::chat_default(run, tool)
    {
        let project = run.project().ok_or_else(denied)?;
        let policy = store.get(run.agent()).map_err(Denial::Rule)?;
        if !check
            .resources
            .iter()
            .all(|r| policy.explicitly_allows_agent_change(project, tool, r))
        {
            return Err(denied());
        }
    }
    Ok(())
}

// Check permission before reading the target definition or its bindings.
// The full policy checks it again after the operator answers.
pub(crate) fn check_agent_proposal(
    run: &RunContext<'_>,
    ctx: &ToolContext<'_>,
    tool: &str,
    args: &Value,
) -> Result<(), Denial> {
    preflight(run, tool, args)?;
    allowlist(run, tool, None)?;
    let store = run
        .permissions()
        .ok_or_else(|| Denial::Rule("Agent changes require a permission-checked run.".into()))?;
    if ctx.services.project.as_deref() != run.project() {
        return Err(Denial::Early(
            "Agent change project context does not match.".into(),
        ));
    }
    check_agent_change_grant(
        run,
        store,
        tool,
        &check_resources(run, ctx, store, tool, args)?,
    )
}

// Check permission before resolving bundle inputs or staging an approval.
// The full policy checks again after the operator answers. A project grant
// enables requests only; it never authorizes an installation by itself.
pub(crate) fn check_install_proposal(
    run: &RunContext<'_>,
    ctx: &ToolContext<'_>,
    args: &Value,
) -> Result<(), Denial> {
    let tool = crate::sandbox_install::NAME;
    preflight(run, tool, args)?;
    allowlist(run, tool, None)?;
    let store = run
        .permissions()
        .ok_or_else(|| Denial::Rule("Installs require a permission-checked run.".into()))?;
    if ctx.services.project.as_deref() != run.project() {
        return Err(Denial::Early(
            "Install project context does not match.".into(),
        ));
    }
    let check = check_resources(run, ctx, store, tool, args)?;
    let policy = store.get(run.agent()).map_err(Denial::Rule)?;
    if check.denied
        || !run.project().is_some_and(|project| {
            check
                .resources
                .iter()
                .all(|r| policy.explicitly_allows_agent_change(project, tool, r))
        })
    {
        return Err(Denial::Rule(format!(
            "tool {tool} is denied for agent {}",
            run.agent()
        )));
    }
    Ok(())
}

/// A plan draft is the only permission-checked card run without a worker. Its
/// built-in roles run as `worker`.
fn builtin_plan_role(run: &RunContext<'_>) -> bool {
    let wiring = run.wiring();
    run.kind() == crate::run_context::RunKind::Card
        && run.agent() == "worker"
        && wiring.run_id.is_none()
        && wiring.interactions.is_some()
}

pub(crate) fn decide<'a>(
    run: &RunContext<'a>,
    ctx: &ToolContext<'_>,
    call: Call<'_>,
    dispatch: &Dispatch<'_>,
    answer: Option<Answer>,
) -> Decision<'a> {
    match decide_inner(run, ctx, call, dispatch, answer) {
        Ok(decision) => decision,
        // No card worker waits on a plan draft. Its built-in role gets a
        // refusal as a tool result and can finish its text.
        Err(Denial::Rule(reason)) if builtin_plan_role(run) => {
            Decision::Deny(Denial::Early(reason))
        }
        Err(denial) => Decision::Deny(denial),
    }
}

fn decide_inner<'a>(
    run: &RunContext<'a>,
    ctx: &ToolContext<'_>,
    call: Call<'_>,
    dispatch: &Dispatch<'_>,
    answer: Option<Answer>,
) -> Result<Decision<'a>, Denial> {
    let tool = call.tool;
    let args = call.args;
    let exact_create = tool == crate::chat_agent_create::NAME;
    let proposal = if crate::agent_change_tool::is_tool(tool) {
        preflight(run, tool, args)?;
        match dispatch {
            Dispatch::Agent {
                editor: None,
                agent_proposal: Some(preview),
                ..
            } if preview["kind"] == tool && ctx.services.project.as_deref() == run.project() => {
                Some(*preview)
            }
            _ => {
                return Err(Denial::Early(
                    "Agent changes require a recorded model proposal.".into(),
                ))
            }
        }
    } else if crate::extension_change_tool::is_tool(tool) {
        preflight(run, tool, args)?;
        match dispatch {
            Dispatch::Agent {
                editor: None,
                agent_proposal: Some(preview),
                ..
            } if crate::extension_change_tool::preview_kind(tool) == preview["kind"].as_str()
                && ctx.services.project.as_deref() == run.project() =>
            {
                Some(*preview)
            }
            _ => {
                return Err(Denial::Early(
                    "Extension proposals require a recorded model proposal.".into(),
                ))
            }
        }
    } else if tool == crate::sandbox_install::NAME {
        check_install_proposal(run, ctx, args)?;
        match dispatch {
            Dispatch::Agent {
                editor: None,
                agent_proposal: Some(preview),
                ..
            } if preview["kind"] == tool && ctx.services.project.as_deref() == run.project() => {
                Some(*preview)
            }
            _ => {
                return Err(Denial::Early(
                    "Install proposals require a recorded model proposal.".into(),
                ))
            }
        }
    } else {
        None
    };
    let exact_agent = exact_create || proposal.is_some();
    if exact_create {
        preflight(run, tool, args)?;
        if !matches!(dispatch, Dispatch::Agent { editor: None, .. })
            || !crate::chat_agent_create::supports(run)
            || ctx.services.project.as_deref() != run.project()
        {
            return Err(Denial::Early(crate::chat_agent_create::CHAT_ONLY.into()));
        }
        crate::chat_agent_create::definition(args, run.project().unwrap())
            .map_err(Denial::Early)?;
    }
    if crate::working_context::is_tool(tool) && !matches!(dispatch, Dispatch::Agent { .. }) {
        return Err(Denial::Early(format!(
            "tool {tool} needs an active model loop"
        )));
    }
    let denied = || Denial::Rule(format!("tool {tool} is denied for agent {}", run.agent()));
    // Root rights are never wider than the shell of the agent.
    if tool == crate::root_access::TOOL && shell_denied(run)? {
        return Err(denied());
    }
    let changed = || {
        Denial::Rule(format!(
            "tool {tool} permission changed while awaiting approval"
        ))
    };
    let allow = |bound, approved| Ok(Decision::Allow(Allowance { bound, approved }));
    let is_forge = matches!(tool, "forge_status" | "forge_wait");
    match dispatch {
        Dispatch::Agent { editor, .. } | Dispatch::Parallel { editor } => {
            preflight(run, tool, args)?;
            allowlist(run, tool, *editor)?;
        }
        Dispatch::Prefill => {
            preflight(run, tool, args)?;
            allowlist(run, "repo_map", None)?;
        }
        Dispatch::CustomCommand => {
            preflight(run, tool, args)?;
            allowlist(run, tool, None).map_err(|_| {
                Denial::Allowlist(format!("{tool} is not allowed for agent {}", run.agent()))
            })?;
        }
        Dispatch::RecipeCheck
        | Dispatch::Inline
        | Dispatch::ParallelHook { .. }
        | Dispatch::Redirect { .. } => {}
        Dispatch::Heartbeat => {
            if !heartbeat_accepts(run, tool) {
                return Err(Denial::Rule(
                    "This tool is not available to the heartbeat.".into(),
                ));
            }
        }
    }
    if matches!(dispatch, Dispatch::RecipeCheck) {
        preflight(run, tool, args)?;
    }
    // On recheck, bind again against the current forge target. The hook that
    // already observed this call is not repeated.
    // These receipts belong to the call ID in the question binding. Check
    // that binding before using a receipt to skip any individual hook.
    let mut hooks = answer.as_ref().map_or([false; 3], |answer| answer.hooks);
    let bind = || {
        (is_forge && matches!(dispatch, Dispatch::Agent { .. } | Dispatch::Inline))
            .then(|| crate::forge_wait::bind_arguments(ctx, args))
            .transpose()
            .map_err(Denial::Binding)
    };
    let rebound = if let Some(answer) = &answer {
        let bound = bind()?;
        let previous = &answer.binding;
        if previous.call_id != call.id
            || previous.tool != tool
            || previous.args_hash
                != crate::types::revision_of(
                    proposal
                        .or(bound.as_ref())
                        .unwrap_or(args)
                        .to_string()
                        .as_bytes(),
                )
        {
            return Err(changed());
        }
        Some(bound)
    } else {
        None
    };
    let mut emit = |hook: Hook, emit: &dyn Fn() -> Result<(), Denial>| -> Result<(), Denial> {
        if !hooks[hook as usize] {
            emit()?;
            hooks[hook as usize] = true;
        }
        Ok(())
    };
    let publish = |hook: PluginHook, outcome: &crate::plugin_api::HookOutcome, observer_failed| {
        if let Dispatch::Agent {
            notice: Some(notice),
            ..
        }
        | Dispatch::ParallelHook {
            notice: Some(notice),
            ..
        } = dispatch
        {
            if let Some(kind) = hook.notice(outcome, observer_failed) {
                notice(kind);
            }
        }
    };
    let observed_failure = std::cell::Cell::new(false);
    let call_hook = |control| {
        let (store, egress, cancellation) = match dispatch {
            Dispatch::Agent {
                plugins,
                egress,
                cancellation,
                ..
            }
            | Dispatch::ParallelHook {
                plugins,
                egress,
                cancellation,
                ..
            } => (*plugins, *egress, *cancellation),
            Dispatch::CustomCommand | Dispatch::RecipeCheck => (
                ctx.services.plugins.as_deref(),
                // No additional egress restriction from an inference run.
                &ToolEgress {
                    policy: NetworkPolicy::Online,
                },
                None,
            ),
            _ => return Ok(()),
        };
        if let Some(store) = store {
            let agent = if matches!(dispatch, Dispatch::ParallelHook { .. }) {
                &ctx.owner
            } else {
                run.agent()
            };
            let display = (crate::working_context::is_tool(tool)
                || crate::agent_change_tool::is_tool(tool))
            .then(|| crate::agent::display_tool_arguments(tool, args));
            let mut payload = json!({"tool":tool,"arguments":display.as_ref().unwrap_or(args),
                                      "agent":agent,"card_id":ctx.card_id});
            if matches!(
                dispatch,
                Dispatch::Agent { .. } | Dispatch::ParallelHook { .. }
            ) {
                payload["project_id"] = json!(run.project());
            }
            let hook = PluginHook::ToolCall;
            let event = crate::plugin_api::envelope(hook.name(), payload);
            let http = plugin_http_allowed(run, ctx.board.as_deref(), egress);
            let outcome = store.emit_in_context(hook.name(), &event, control, http, cancellation);
            if control {
                publish(hook, &outcome, observed_failure.get());
            } else {
                observed_failure.set(!outcome.errors.is_empty());
            }
            if let Some(reason) = outcome.blocked {
                return Err(Denial::Hook(match dispatch {
                    Dispatch::RecipeCheck => format!("Check blocked by plugin: {reason}"),
                    Dispatch::CustomCommand => format!("{tool} blocked by plugin: {reason}"),
                    Dispatch::ParallelHook { .. } => format!("{tool} blocked by plugin: {reason}"),
                    _ => format!("tool {tool} blocked by plugin: {reason}"),
                }));
            }
        }
        Ok(())
    };
    if matches!(
        dispatch,
        Dispatch::Agent { .. } | Dispatch::ParallelHook { .. }
    ) {
        emit(Hook::ObserveToolCall, &|| call_hook(false))?;
    }
    if matches!(
        dispatch,
        Dispatch::Agent { .. }
            | Dispatch::CustomCommand
            | Dispatch::RecipeCheck
            | Dispatch::ParallelHook { .. }
    ) {
        emit(Hook::ControlToolCall, &|| call_hook(true))?;
    }
    if matches!(dispatch, Dispatch::ParallelHook { .. }) {
        return allow(None, false);
    }
    let bound = match rebound {
        Some(bound) => bound,
        None => bind()?,
    };
    let args = bound.as_ref().unwrap_or(args);
    if matches!(dispatch, Dispatch::Inline) {
        allowlist(run, tool, None)?;
    }
    preflight(run, tool, args)?;
    let (needs_effect, canonical_card) =
        if let Some(write) = crate::board_tools::WriteTool::find(tool) {
            if run.permissions().is_none() {
                return Err(Denial::Rule(
                    "board writes require a permission-checked run".into(),
                ));
            }
            let project = run
                .project()
                .ok_or_else(|| Denial::Early("board writes require a project scope".into()))?;
            if ctx.services.project.as_deref() != Some(project) {
                return Err(Denial::Early(
                    "board write project context does not match".into(),
                ));
            }
            let board = ctx
                .board
                .as_ref()
                .ok_or_else(|| Denial::Early("board writes require a controller board".into()))?;
            let command = crate::board_tools::Command::parse(write, args).map_err(Denial::Early)?;
            board
                .agent_write_will_mutate(
                    &crate::board::agent_writes::Actor {
                        project,
                        agent: run.agent(),
                        session: run.session().unwrap_or_default(),
                        proposal: run.workspace_read_only(),
                    },
                    &command,
                    tool,
                    call.id,
                    args,
                )
                .map_err(|e| Denial::Early(e.to_string()))?
        } else {
            (true, None)
        };
    let Some(store) = run.permissions() else {
        if answer.is_some() {
            return Err(changed());
        }
        if matches!(dispatch, Dispatch::Prefill) {
            return Err(denied());
        }
        return allow(bound, false);
    };
    // Match per-card rules against the full ID even when an agent uses the
    // panel's short ID. Keep the original arguments for board replay keys.
    let canonical = canonical_card.map(|id| {
        let mut resolved = args.clone();
        resolved["card_id"] = Value::String(id);
        resolved
    });
    let mut check = check_resources(run, ctx, store, tool, canonical.as_ref().unwrap_or(args))?;
    if proposal.is_some() && tool != crate::sandbox_install::NAME {
        check_agent_change_grant(run, store, tool, &check)?;
    }
    if exact_agent {
        // A grant for another call cannot authorize this creation, even if
        // the current rules already Allow the resource.
        check.ask = check.resources.clone();
    }
    if let Dispatch::Redirect { initial } = dispatch {
        if check.denied {
            return Err(Denial::Rule(
                "web_fetch redirect is denied by host permission".into(),
            ));
        }
        let target = args["url"].as_str().unwrap_or_default();
        if !check.ask.is_empty()
            && crate::tool_permissions::host(initial) != crate::tool_permissions::host(target)
        {
            return Err(Denial::Rule(
                "web_fetch redirect requires approval; fetch the destination directly".into(),
            ));
        }
        return allow(None, false);
    }
    if check.denied {
        return Err(denied());
    }
    if matches!(dispatch, Dispatch::Parallel { .. } | Dispatch::Prefill) {
        return if check.ask.is_empty() {
            allow(bound, false)
        } else {
            Err(denied())
        };
    }
    let mut scope = run.approval_scope();
    if exact_agent {
        // The dispatcher supplies a controller call site, not a provider ID.
        scope.caller = call.id;
    }
    emit(Hook::PermissionEvaluate, &|| {
        if let Some(store) = &ctx.services.plugins {
            let display = (crate::working_context::is_tool(tool)
                || crate::agent_change_tool::is_tool(tool))
            .then(|| crate::agent::display_tool_arguments(tool, args));
            let hook = PluginHook::PermissionEvaluate;
            let event = crate::plugin_api::envelope(
                hook.name(),
                json!({"project_id":scope.project,"session_id":scope.session,
                       "agent":run.agent(),"tool":tool,"arguments":display.as_ref().unwrap_or(args)}),
            );
            let outcome = store.emit_with_http(hook.name(), &event, true, false);
            publish(hook, &outcome, false);
            if let Some(reason) = outcome.blocked {
                return Err(Denial::Rule(format!(
                    "tool {tool} blocked by plugin: {reason}"
                )));
            }
        }
        Ok(())
    })?;
    if !needs_effect {
        return allow(bound, false);
    }
    let remembered = || {
        if check.ask.is_empty() {
            Ok(true)
        } else if run.ancestors().is_empty()
            && run.ceilings().is_empty()
            && !run
                .profile()
                .is_some_and(crate::profiles::Profile::specialist)
        {
            store
                .session_allows(&scope, run.agent(), tool, &check.ask)
                .map_err(Denial::Rule)
        } else {
            Ok(false)
        }
    };
    let binding = Binding::new(run, call, proposal.unwrap_or(args), &check);
    if let Some(answer) = answer {
        if answer.binding != binding {
            return Err(changed());
        }
        let approved = match answer.decision {
            ApprovalDecision::Once => check
                .ask
                .iter()
                .all(|resource| answer.check.ask.contains(resource)),
            ApprovalDecision::Recheck => !exact_agent && remembered()?,
            ApprovalDecision::Denied => {
                return Err(Denial::Rule(format!(
                    "tool {tool} was denied by the operator"
                )))
            }
        };
        return if approved {
            allow(bound, true)
        } else {
            Err(changed())
        };
    }
    if !exact_agent && remembered()? {
        return allow(bound, false);
    }
    let request = if let Some(proposal) = proposal {
        store.request_with_proposal(
            run.agent(),
            tool,
            &binding.args_hash,
            &scope,
            &check.ask,
            proposal,
        )
    } else {
        store.request_inner(
            run.agent(),
            tool,
            &binding.args_hash,
            Some(&scope),
            &check.ask,
            exact_agent || !run.ancestors().is_empty() || !run.ceilings().is_empty(),
        )
    }
    .map_err(Denial::Rule)?;
    Ok(Decision::Ask(Question {
        request,
        store,
        binding,
        check,
        hooks,
    }))
}

pub(crate) fn heartbeat_accepts(run: &RunContext<'_>, tool: &str) -> bool {
    tool == "goal_update" && run.allows(tool)
}

pub(crate) fn check_forge_dispatch(
    run: &RunContext<'_>,
    tool: &str,
) -> Result<(), crate::tools::ToolError> {
    if matches!(tool, "forge_status" | "forge_wait") && run.permissions().is_none() {
        return Err(crate::tools::ToolError::EgressDenied(format!(
            "{tool} requires resource permissions"
        )));
    }
    Ok(())
}

pub(crate) fn check_redirect(
    run: &RunContext<'_>,
    ctx: &ToolContext<'_>,
    initial: &str,
    target: &str,
) -> Result<(), String> {
    let args = json!({"url":target});
    match decide(
        run,
        ctx,
        Call {
            id: "",
            tool: "web_fetch",
            args: &args,
        },
        &Dispatch::Redirect { initial },
        None,
    ) {
        Decision::Allow(_) => Ok(()),
        Decision::Deny(denial) => Err(denial.reason()),
        Decision::Ask(_) => unreachable!("redirects cannot ask"),
    }
}

/// A long-lived forge wait retains only the grant it started with.
pub(crate) struct ForgeGrant(Vec<crate::tool_permissions::PermissionResource>);

impl ForgeGrant {
    pub(crate) fn needed_approval(&self) -> bool {
        !self.0.is_empty()
    }
}

pub(crate) fn forge_permission(
    store: &PermissionStore,
    agent: &str,
    tool: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
    previous: Option<&ForgeGrant>,
) -> Result<ForgeGrant, crate::tools::ToolError> {
    use crate::tools::ToolError;
    let fresh = ToolCheck::evaluate(
        &store.get(agent).map_err(ToolError::Workspace)?,
        tool,
        args,
        ctx,
    )
    .map_err(ToolError::Workspace)?;
    if fresh.denied || previous.is_some_and(|grant| !fresh.ask.iter().all(|r| grant.0.contains(r)))
    {
        return Err(ToolError::EgressDenied(tool.into()));
    }
    Ok(ForgeGrant(fresh.ask))
}

pub(crate) fn parked_forge_allowed(
    set: &crate::tool_permissions::PermissionSet,
    args: &Value,
    ctx: &ToolContext<'_>,
    needed_approval: bool,
) -> bool {
    ToolCheck::evaluate(set, "forge_wait", args, ctx)
        .is_ok_and(|check| !check.denied && (needed_approval || check.ask.is_empty()))
}

// This registry interface also protects standalone callers that have no
// controller run. Keep the original tool errors at that public seam.
pub(crate) fn registry_gate(
    name: &str,
    args: &Value,
    ctx: &ToolContext<'_>,
    run: Option<&crate::tools::ToolRun<'_>>,
) -> Result<(), crate::tools::ToolError> {
    use crate::tools::ToolError;
    if name == crate::chat_agent_create::NAME {
        return Err(ToolError::EgressDenied(
            crate::chat_agent_create::CHAT_ONLY.into(),
        ));
    }
    if crate::agent_change_tool::is_tool(name) {
        return Err(ToolError::EgressDenied(
            "Agent changes require an exact approval in a recorded model run.".into(),
        ));
    }
    if name == crate::sandbox_install::NAME {
        return Err(ToolError::EgressDenied(
            "Installs require an exact approval in a recorded model run.".into(),
        ));
    }
    if crate::working_context::is_tool(name) {
        return Err(ToolError::EgressDenied(format!(
            "{name} needs an active model loop"
        )));
    }
    if CHAT_ONLY_TOOLS.contains(&name) && run.is_none_or(|run| run.kind != RunKind::Chat) {
        return Err(ToolError::EgressDenied(format!(
            "{name} is only available in chat runs"
        )));
    }
    if !crate::profiles::memory_tool_available(ctx.services.profile.as_deref(), name) {
        return Err(ToolError::EgressDenied(format!(
            "{name} is unavailable in this memory mode"
        )));
    }
    ctx.services
        .platform
        .check_tool(name)
        .map_err(ToolError::Workspace)?;
    if ctx.services.platform.app_private() {
        crate::platform::assert_phone_workspace(ctx.services.state_dir.as_deref(), &ctx.root)
            .map_err(ToolError::Workspace)?;
    }
    if EDITOR_TOOLS.contains(&name) {
        if run.is_none_or(|run| run.editor.is_none()) {
            return Err(ToolError::EgressDenied(
                "editor tools require an active editor chat".into(),
            ));
        }
    } else if ctx
        .services
        .profile
        .as_deref()
        .is_some_and(|profile| !profile.tool_available(name))
    {
        return Err(ToolError::EgressDenied(format!(
            "{name} is denied by the active profile"
        )));
    }
    check_plan(run.is_some_and(|run| run.plan_read_only), name, args)
        .map_err(ToolError::EgressDenied)
}

pub(crate) fn plugin_execution_http(settings: &crate::sandbox::ProjectSettings) -> bool {
    !settings.network_forbidden()
}

pub(crate) fn check_builtin_egress(
    name: &str,
    requires_network: bool,
    planning: bool,
    settings: &crate::sandbox::ProjectSettings,
) -> Result<(), crate::tools::ToolError> {
    if (requires_network || (planning && name == "provider_web_search"))
        && settings.network_forbidden()
    {
        return Err(crate::tools::ToolError::EgressDenied(name.into()));
    }
    Ok(())
}

pub(crate) fn check_assignment(
    run: Option<&crate::tools::ToolRun<'_>>,
    name: &str,
    args: &Value,
    writes_workspace: bool,
    plugin: bool,
) -> Result<(), crate::tools::ToolError> {
    use crate::tools::ToolError;
    let Some((controller, id)) = run.and_then(|run| {
        run.interaction
            .card_id
            .map(|id| (run.interaction.controller, id))
    }) else {
        return Ok(());
    };
    if writes_workspace
        && controller
            .board
            .has_assignments(id)
            .map_err(|err| ToolError::Workspace(err.to_string()))?
    {
        return Err(ToolError::EgressDenied(
            "The parent cannot edit the workspace after splitting its card.".into(),
        ));
    }
    if let Some(assignment) = controller
        .board
        .child_assignment(id)
        .map_err(|err| ToolError::Workspace(err.to_string()))?
    {
        if !assignment.tools.iter().any(|tool| tool == name) {
            return Err(ToolError::EgressDenied(if plugin {
                "tool is outside the child assignment".into()
            } else {
                format!("{name} exceeds the child card's authority")
            }));
        }
        if name == "attributed_edit"
            && !args["path"]
                .as_str()
                .is_some_and(|path| assignment.spec.files.iter().any(|claim| claim == path))
        {
            return Err(ToolError::EgressDenied(
                "Edit exceeds the child card's file claims".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PlatformCapabilities;
    use crate::profiles::{Profile, ProfileConfig};
    use crate::run_context::RunIdentity;
    use crate::tool_permissions::{PermissionSet, Remember, ToolPermission};
    use crate::tools::ToolServices;
    use crate::workspace::Workspace;
    use std::sync::Arc;

    fn setup() -> (ToolContext<'static>, PermissionStore) {
        let root = crate::types::scratch_root().canonicalize().unwrap();
        let services = ToolServices {
            project: Some("project".into()),
            ..Default::default()
        };
        (
            ToolContext {
                workspace: Arc::new(Workspace::new(root.clone())),
                root,
                card_id: "card".into(),
                owner: "worker".into(),
                services,
                board: None,
                journal: None,
            },
            PermissionStore::open_in_memory().unwrap(),
        )
    }

    fn specialist() -> Arc<Profile> {
        Arc::new(Profile {
            id: "specialist".into(),
            project_id: "project".into(),
            archived: false,
            config: ProfileConfig {
                permissions: PermissionSet::new(ToolPermission::Allow),
                ..ProfileConfig::default()
            },
        })
    }

    fn register_guard(ctx: &mut ToolContext<'_>) {
        let plugins = crate::plugin_api::PluginStore::open_in_memory().unwrap();
        let capabilities: Vec<String> = ["hooks:control", "hooks:observe", "storage"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        plugins
            .upsert(
                &crate::plugin_api::PluginManifest {
                    id: "guard".into(),
                    name: "Guard".into(),
                    version: "1.0.0".into(),
                    description: "Test hook order".into(),
                    capabilities: capabilities.clone(),
                    scope: crate::plugin_api::PluginScope::Global,
                    settings: vec![],
                },
                r#"function setup(e)
                    local function count(key)
                        local n = e.storage.get({key=key})
                        e.storage.set({key=key,value=(type(n) == "number" and n or 0)+1})
                    end
                    e.on({event="tool_call", handler=function() count("observe") end})
                    e.before({event="tool_call", handler=function(payload)
                        count("control")
                        if payload.arguments.hook then return {block=true,reason="hook ran"} end
                    end})
                    e.before({event="permission_evaluate", handler=function() count("permission") end})
                end"#,
                &json!({}),
            )
            .unwrap();
        plugins.enable("guard", true, &capabilities).unwrap();
        ctx.services.plugins = Some(Arc::new(plugins));
    }

    #[test]
    fn decide_checks_platform_plan_profile_and_inherited_rules() {
        use ToolPermission::{Allow, Ask, Deny};
        let (mut ctx, store) = setup();
        register_guard(&mut ctx);
        let egress = ToolEgress {
            policy: NetworkPolicy::Online,
        };
        let dispatch = Dispatch::Agent {
            editor: None,
            plugins: ctx.services.plugins.as_deref(),
            notice: None,
            egress: &egress,
            cancellation: None,
            agent_proposal: None,
        };
        let host = PlatformCapabilities::linux_for_test();
        let phone = PlatformCapabilities::android_for_test();
        #[rustfmt::skip]
        let cases = [
            (host, false, false, Allow, Allow, "managed_shell", json!({"command":"true"}), "allow"),
            (host, false, false, Ask, Allow, "read", json!({"path":"note.txt"}), "ask"),
            (host, false, false, Allow, Ask, "read", json!({"path":"note.txt"}), "ask"),
            (host, false, false, Ask, Deny, "read", json!({}), "deny"),
            (host, false, false, Deny, Ask, "read", json!({}), "deny"),
            (host, false, true, Ask, Ask, "web_fetch", json!({}), "profile"),
            (host, false, false, Ask, Ask, "read", json!({"hook":true}), "hook"),
            (host, true, false, Ask, Ask, "managed_shell", json!({"command":"true","hook":true}), "plan"),
            (phone, true, false, Ask, Ask, "managed_shell", json!({"command":"true","hook":true}), "phone"),
            (phone, true, false, Allow, Allow, "read", json!({}), "allow"),
            (host, true, false, Allow, Allow, "ast", json!({"action":"search"}), "allow"),
            (host, true, false, Allow, Allow, "ast", json!({"action":"search","rewrite":"x"}), "plan"),
            (host, true, false, Allow, Allow, "ast", json!({"action":"search","apply":true}), "plan"),
            (host, true, false, Allow, Allow, "diagnostics", json!({"path":"note.txt"}), "allow"),
            (host, true, false, Allow, Allow, "diagnostics", json!({"path":" "}), "plan"),
            (host, true, false, Allow, Allow, "board_inspect", json!({}), "allow"),
            (host, true, false, Allow, Allow, "board_inspect", json!({"card_id":"card"}), "plan"),
        ];
        for (index, (platform, planning, profile, agent, inherited, tool, args, expected)) in
            cases.into_iter().enumerate()
        {
            let agent_name = format!("worker-{index}");
            store.set(&agent_name, &PermissionSet::new(agent)).unwrap();
            let run = RunContext::card(
                RunIdentity {
                    platform,
                    profile: profile.then(specialist),
                    ..RunIdentity::of(&ctx, &agent_name, None)
                },
                Some(&store),
                planning,
                &[PermissionSet::new(inherited)],
                &[],
            );
            let call = Call {
                id: "call",
                tool,
                args: &args,
            };
            let actual = match decide(&run, &ctx, call, &dispatch, None) {
                Decision::Allow(_) => "allow",
                Decision::Ask(question) => {
                    assert_eq!(question.request.remember_options, [Remember::Once]);
                    "ask"
                }
                Decision::Deny(Denial::Early(reason))
                    if reason == crate::platform::PHONE_REFUSAL =>
                {
                    "phone"
                }
                Decision::Deny(Denial::Early(reason)) if reason.starts_with("plan mode: ") => {
                    "plan"
                }
                Decision::Deny(Denial::Rule(reason)) if reason.ends_with("active profile") => {
                    "profile"
                }
                Decision::Deny(Denial::Hook(reason)) if reason.ends_with("hook ran") => "hook",
                Decision::Deny(Denial::Rule(reason))
                    if reason == format!("tool {tool} is denied for agent {agent_name}") =>
                {
                    "deny"
                }
                other => panic!("case {index}: {other:?}"),
            };
            assert_eq!(actual, expected, "case {index}: {tool} {args}");
            assert_eq!(
                store.pending(Some(&agent_name)).unwrap().len(),
                usize::from(expected == "ask")
            );
        }
    }

    #[test]
    fn approved_question_is_bound_to_the_call_and_rechecks_the_phase() {
        let (ctx, store) = setup();
        store
            .set("worker", &PermissionSet::new(ToolPermission::Ask))
            .unwrap();
        let run = |plan| {
            RunContext::card(
                RunIdentity::of(&ctx, "worker", Some("session")),
                Some(&store),
                plan,
                &[],
                &[],
            )
        };
        let run_context = run(false);
        let egress = ToolEgress {
            policy: NetworkPolicy::Online,
        };
        let dispatch = Dispatch::Agent {
            editor: None,
            plugins: None,
            notice: None,
            egress: &egress,
            cancellation: None,
            agent_proposal: None,
        };
        let args = json!({"command":"true"});
        let other_args = json!({"command":"false"});
        let call = Call {
            id: "call",
            tool: "managed_shell",
            args: &args,
        };
        for (context, replay, expected) in [
            (
                &run_context,
                Call {
                    id: "different",
                    ..call
                },
                "permission changed",
            ),
            (
                &run_context,
                Call {
                    args: &other_args,
                    ..call
                },
                "permission changed",
            ),
            (
                &run_context,
                Call {
                    tool: "tests",
                    ..call
                },
                "permission changed",
            ),
            (&run(true), call, "plan mode: read only"),
        ] {
            let Decision::Ask(question) = decide(&run_context, &ctx, call, &dispatch, None) else {
                panic!("expected a question");
            };
            let answer = question
                .wait(
                    Duration::ZERO,
                    || false,
                    |request| {
                        store.approve(&request.id).unwrap();
                    },
                    None,
                )
                .unwrap()
                .unwrap();
            let Decision::Deny(deny) = decide(context, &ctx, replay, &dispatch, Some(answer))
            else {
                panic!("answer applied to the wrong call");
            };
            assert!(deny.reason().contains(expected));
        }

        // The raw arguments can be identical while a file resource changes.
        #[cfg(unix)]
        {
            let mut ctx = ctx;
            let root = ctx
                .root
                .join(format!("tool-policy-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&root).unwrap();
            ctx.root = root.clone();
            std::fs::write(root.join("a"), b"a").unwrap();
            std::fs::write(root.join("b"), b"b").unwrap();
            std::os::unix::fs::symlink("a", root.join("note.txt")).unwrap();
            let args = json!({"path":"note.txt"});
            let call = Call {
                id: "read",
                tool: "read",
                args: &args,
            };
            let Decision::Ask(question) = decide(&run_context, &ctx, call, &dispatch, None) else {
                panic!("expected a question");
            };
            let answer = question
                .wait(
                    Duration::ZERO,
                    || false,
                    |request| {
                        store.approve(&request.id).unwrap();
                    },
                    None,
                )
                .unwrap()
                .unwrap();
            std::fs::remove_file(root.join("note.txt")).unwrap();
            std::os::unix::fs::symlink("b", root.join("note.txt")).unwrap();
            let decision = decide(&run_context, &ctx, call, &dispatch, Some(answer));
            std::fs::remove_dir_all(root).unwrap();
            let Decision::Deny(denial) = decision else {
                panic!("the approved resource changed");
            };
            assert!(denial.reason().contains("permission changed"));
        }
    }

    #[test]
    fn visible_tools_intersects_the_run_limits() {
        let (ctx, store) = setup();
        let candidates = vec![
            "read",
            "grep",
            "ast",
            "web_fetch",
            "managed_shell",
            "plugin_settings",
        ];
        let schemas = || {
            candidates
                .iter()
                .map(|name| crate::tools::schema(name).unwrap())
                .collect()
        };
        let host = PlatformCapabilities::linux_for_test();
        let phone = PlatformCapabilities::android_for_test();
        let cases = [
            (
                host,
                false,
                false,
                &[][..],
                vec![
                    "ast",
                    "grep",
                    "managed_shell",
                    "plugin_settings",
                    "read",
                    "web_fetch",
                ],
            ),
            (
                host,
                true,
                false,
                &[][..],
                vec!["ast", "grep", "plugin_settings", "read", "web_fetch"],
            ),
            (
                host,
                true,
                true,
                &[][..],
                vec!["ast", "grep", "plugin_settings", "read"],
            ),
            (
                phone,
                true,
                false,
                &[][..],
                vec!["grep", "plugin_settings", "read", "web_fetch"],
            ),
            (phone, true, true, &["read".to_owned()][..], vec!["read"]),
        ];
        store
            .set("worker", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        for (platform, planning, profile, tools, expected) in cases {
            let run = RunContext::card(
                RunIdentity {
                    platform,
                    profile: profile.then(specialist),
                    ..RunIdentity::of(&ctx, "worker", None)
                },
                Some(&store),
                planning,
                &[],
                tools,
            );
            let visible = visible_tools(&run, schemas(), None, true, true).unwrap();
            assert_eq!(
                visible
                    .iter()
                    .map(|schema| schema["name"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                expected
            );
            if let Some(ast) = visible
                .iter()
                .find(|schema| schema["name"] == "ast")
                .filter(|_| planning)
            {
                assert_eq!(
                    ast["input_schema"]["properties"]["action"]["enum"],
                    json!(["search"])
                );
            }
        }
    }

    #[test]
    fn chat_only_state_tools_stay_out_of_non_chat_runs() {
        let (ctx, store) = setup();
        let state_tools = [
            "agents_list",
            "agent_show",
            "tool_catalog",
            "settings_show",
            "profiles_list",
            "profile_show",
            "permissions_show",
            "usage_show",
            "recipes_list",
            "providers_list",
            "provider_test",
            "card_transcript_read",
            "memory_search",
        ];
        let schemas = || {
            state_tools
                .iter()
                .chain(["read"].iter())
                .map(|name| crate::tools::schema(name).unwrap())
                .collect::<Vec<_>>()
        };
        store
            .set("worker", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let visible_names = |run: &RunContext<'_>| {
            visible_tools(run, schemas(), None, true, true)
                .unwrap()
                .iter()
                .map(|schema| schema["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };

        // A card run keeps its schema small: the state-read tools are chat
        // only, and a planning read-only card keeps plain read.
        let card = RunContext::card(
            RunIdentity {
                platform: PlatformCapabilities::linux_for_test(),
                ..RunIdentity::of(&ctx, "worker", None)
            },
            Some(&store),
            false,
            &[],
            &[],
        );
        assert_eq!(visible_names(&card), vec!["read".to_string()]);

        // Chat keeps the state-read tools when the policy allows them.
        let chat = RunContext::chat(
            RunIdentity {
                platform: PlatformCapabilities::linux_for_test(),
                ..RunIdentity::of(&ctx, "worker", Some("session"))
            },
            Some(&store),
            false,
            &[],
            &[],
        );
        let visible = visible_names(&chat);
        assert!(state_tools
            .iter()
            .all(|name| visible.contains(&name.to_string())));
    }

    #[test]
    fn fetch_redirect_does_not_reuse_an_ask_on_another_host() {
        let (ctx, store) = setup();
        let run = RunContext::chat(
            RunIdentity::of(&ctx, "worker", Some("session")),
            Some(&store),
            false,
            &[],
            &[],
        );
        for (base, target, expected) in [
            (ToolPermission::Allow, "https://other.example/two", None),
            (ToolPermission::Ask, "https://initial.example/two", None),
            (
                ToolPermission::Ask,
                "https://other.example/two",
                Some("requires approval"),
            ),
            (
                ToolPermission::Deny,
                "https://other.example/two",
                Some("denied by host permission"),
            ),
        ] {
            store.set("worker", &PermissionSet::new(base)).unwrap();
            let result = check_redirect(&run, &ctx, "https://initial.example/one", target);
            match expected {
                Some(reason) => assert!(result.unwrap_err().contains(reason)),
                None => assert_eq!(result, Ok(())),
            }
            assert!(store.pending(None).unwrap().is_empty());
        }
    }

    #[test]
    fn plugin_http_respects_phase_and_network_policy() {
        let (mut ctx, _) = setup();
        let board = Arc::new(crate::board::Board::open_in_memory().unwrap());
        let project = board.create_project("example").unwrap();
        ctx.services.project = Some(project.id.clone());
        ctx.board = Some(board.clone());
        for (plan, offline, local_only, policy, allowed) in [
            (false, false, false, NetworkPolicy::Online, true),
            (true, false, false, NetworkPolicy::Online, false),
            (false, true, false, NetworkPolicy::Online, false),
            (false, false, true, NetworkPolicy::Online, false),
            (false, false, false, NetworkPolicy::Offline, false),
            (false, false, false, NetworkPolicy::LocalOnly, false),
        ] {
            board
                .set_project_settings(
                    &project.id,
                    &crate::sandbox::ProjectSettings {
                        offline,
                        local_only,
                        ..Default::default()
                    },
                )
                .unwrap();
            let run = RunContext::chat(RunIdentity::of(&ctx, "worker", None), None, plan, &[], &[]);
            assert_eq!(
                plugin_http_allowed(&run, ctx.board.as_deref(), &ToolEgress { policy }),
                allowed
            );
        }
    }

    #[test]
    fn remembered_question_rechecks_current_rules() {
        let (mut ctx, store) = setup();
        register_guard(&mut ctx);
        let run = RunContext::chat(
            RunIdentity::of(&ctx, "worker", Some("session")),
            Some(&store),
            false,
            &[],
            &[],
        );
        let args = json!({"path":"note.txt"});
        let call = Call {
            id: "call",
            tool: "read",
            args: &args,
        };
        let egress = ToolEgress {
            policy: NetworkPolicy::Online,
        };
        let dispatch = Dispatch::Agent {
            editor: None,
            plugins: ctx.services.plugins.as_deref(),
            notice: None,
            egress: &egress,
            cancellation: None,
            agent_proposal: None,
        };
        store
            .set("worker", &PermissionSet::new(ToolPermission::Ask))
            .unwrap();
        let Decision::Ask(question) = decide(&run, &ctx, call, &dispatch, None) else {
            panic!("expected a question");
        };
        let answer = question
            .wait(
                Duration::ZERO,
                || false,
                |request| {
                    store.approve_with(&request.id, Remember::Session).unwrap();
                },
                None,
            )
            .unwrap()
            .unwrap();
        assert!(matches!(
            decide(&run, &ctx, call, &dispatch, Some(answer)),
            Decision::Allow(Allowance { approved: true, .. })
        ));
        let hook_count = |key| {
            ctx.services
                .plugins
                .as_ref()
                .unwrap()
                .storage_get("guard", "global", key)
                .unwrap()
        };
        for hook in ["observe", "control", "permission"] {
            assert_eq!(hook_count(hook), Some(json!(1)), "{hook}");
        }
        assert!(matches!(
            decide(
                &run,
                &ctx,
                Call {
                    id: "later",
                    ..call
                },
                &dispatch,
                None
            ),
            Decision::Allow(Allowance {
                approved: false,
                ..
            })
        ));
        for hook in ["observe", "control", "permission"] {
            assert_eq!(hook_count(hook), Some(json!(2)), "{hook}");
        }
        store
            .set("worker", &PermissionSet::new(ToolPermission::Deny))
            .unwrap();
        assert!(matches!(
            decide(
                &run,
                &ctx,
                Call {
                    id: "later",
                    ..call
                },
                &dispatch,
                None
            ),
            Decision::Deny(_)
        ));
    }

    fn install_preview() -> Value {
        json!({
            "kind": crate::sandbox_install::NAME,
            "source": "npm", "name": "fixture-tool", "version": "1.0.0",
            "reason": "Check the fixture", "project": "project", "agent": "worker",
            "workstation": "worker",
            "resolved": {"source": "npm", "name": "fixture-tool", "version": "1.0.0"}
        })
    }

    /// An install is an exact proposal: without its recorded preview nothing is
    /// stored, a plan cannot install, and even an explicit Allow still asks one
    /// operator. An inherited child run keeps the parent's denial.
    #[test]
    fn install_proposals_need_a_recorded_preview_and_one_operator() {
        let (ctx, store) = setup();
        store
            .set("worker", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let card = |planning| {
            RunContext::card(
                RunIdentity {
                    platform: PlatformCapabilities::linux_for_test(),
                    ..RunIdentity::of(&ctx, "worker", Some("session"))
                },
                Some(&store),
                planning,
                &[],
                &[],
            )
        };
        let run = card(false);
        let planning = card(true);
        let egress = ToolEgress {
            policy: NetworkPolicy::Online,
        };
        fn dispatch<'a>(egress: &'a ToolEgress, preview: Option<&'a Value>) -> Dispatch<'a> {
            Dispatch::Agent {
                editor: None,
                plugins: None,
                notice: None,
                egress,
                cancellation: None,
                agent_proposal: preview,
            }
        }
        let args = json!({"source":"npm","name":"fixture-tool","version":"1.0.0","reason":"Check the fixture"});
        let preview = install_preview();
        assert!(
            check_install_proposal(&run, &ctx, &args).is_err(),
            "a default Allow must not grant install requests"
        );
        let grant = serde_json::from_value(json!({"default":"allow","order":"last_match",
            "rules":[{"tool":"request_install","project":run.project(),"permission":"allow"}]}))
        .unwrap();
        store.set("worker", &grant).unwrap();
        let call = Call {
            id: "install-call",
            tool: crate::sandbox_install::NAME,
            args: &args,
        };
        // Without the recorded preview, or with one of another kind, nothing
        // runs and nothing is stored.
        for stale in [None, Some(&json!({"kind":"agent_edit"}))] {
            assert!(matches!(
                decide(&run, &ctx, call, &dispatch(&egress, stale), None),
                Decision::Deny(Denial::Early(_))
            ));
        }
        // A preview of the right kind but the wrong shape is refused by the
        // store before anything is stored.
        let widened = json!({"kind":crate::sandbox_install::NAME,"scope":"project"});
        assert!(matches!(
            decide(&run, &ctx, call, &dispatch(&egress, Some(&widened)), None),
            Decision::Deny(Denial::Rule(reason))
                if reason == "The approval does not have a valid exact preview."
        ));
        assert!(store.pending(Some("worker")).unwrap().is_empty());
        // A plan phase cannot install.
        assert!(matches!(
            decide(
                &planning,
                &ctx,
                call,
                &dispatch(&egress, Some(&preview)),
                None
            ),
            Decision::Deny(Denial::Early(reason)) if reason.starts_with("plan mode: ")
        ));
        // Even an explicit Allow cannot run an install without one operator
        // decision bound to the exact preview.
        let Decision::Ask(question) =
            decide(&run, &ctx, call, &dispatch(&egress, Some(&preview)), None)
        else {
            panic!("an install under Allow must still ask once");
        };
        assert_eq!(question.request.remember_options, [Remember::Once]);
        assert_eq!(question.request.proposal.as_ref(), Some(&preview));
        let answer = question
            .wait(
                Duration::ZERO,
                || false,
                |request| {
                    store.approve(&request.id).unwrap();
                },
                None,
            )
            .unwrap()
            .unwrap();
        assert!(matches!(
            decide(
                &run,
                &ctx,
                call,
                &dispatch(&egress, Some(&preview)),
                Some(answer)
            ),
            Decision::Allow(Allowance { approved: true, .. })
        ));
        // A denial rule blocks before any approval, and an inherited child run
        // keeps the parent's denial even when its own policy allows.
        store
            .set("worker", &PermissionSet::new(ToolPermission::Deny))
            .unwrap();
        assert!(matches!(
            decide(&run, &ctx, call, &dispatch(&egress, Some(&preview)), None),
            Decision::Deny(_)
        ));
        store
            .set("boss", &PermissionSet::new(ToolPermission::Deny))
            .unwrap();
        store.set("child", &grant).unwrap();
        let parent = RunContext::card(
            RunIdentity {
                platform: PlatformCapabilities::linux_for_test(),
                ..RunIdentity::of(&ctx, "boss", Some("parent-session"))
            },
            Some(&store),
            false,
            &[],
            &[],
        );
        let child = parent.child("child", "child-session", "parent-session", &[], &store);
        assert!(matches!(
            decide(&child, &ctx, call, &dispatch(&egress, Some(&preview)), None),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn chat_only_tools_are_denied_at_dispatch_in_card_and_subagent_runs() {
        let (ctx, store) = setup();
        store
            .set("worker", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        store
            .set("child", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let egress = ToolEgress {
            policy: NetworkPolicy::Online,
        };
        let dispatch = Dispatch::Agent {
            editor: None,
            plugins: None,
            notice: None,
            egress: &egress,
            cancellation: None,
            agent_proposal: None,
        };
        let card = RunContext::card(
            RunIdentity {
                platform: PlatformCapabilities::linux_for_test(),
                ..RunIdentity::of(&ctx, "worker", Some("card-session"))
            },
            Some(&store),
            false,
            &[],
            &[],
        );
        let child = card.child("child", "child-session", "card-session", &[], &store);
        assert!(card.kind() == RunKind::Card);
        assert!(child.kind() == RunKind::Child);
        assert_eq!(egress_for(true, false).policy, NetworkPolicy::Offline);
        assert_eq!(egress_for(true, true).policy, NetworkPolicy::Offline);
        assert_eq!(egress_for(false, true).policy, NetworkPolicy::LocalOnly);
        assert_eq!(egress_for(false, false).policy, NetworkPolicy::Online);
        for run in [&card, &child] {
            for tool in ["settings_show", "provider_test"] {
                let args = json!({});
                let call = Call {
                    id: "call",
                    tool,
                    args: &args,
                };
                assert!(
                    matches!(decide(run, &ctx, call, &dispatch, None), Decision::Deny(_)),
                    "{tool} must be denied in non-chat run"
                );
            }
        }
        assert_eq!(
            check_plan(true, "card_transcript_read", &json!({"card_id": "c1"})),
            Err("plan mode: read only (card_transcript_read)".into())
        );
    }

    #[test]
    fn visible_tools_hides_redundant_aliases_and_unconfigured_capability_tools() {
        let (ctx, store) = setup();
        store
            .set("worker", &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        let candidates = [
            "ask_operator",
            "question",
            "web_lookup",
            "web_search",
            "provider_models_list",
            "providers_list",
            "provider_web_search",
            "provider_image_generate",
            "provider_image_edit",
        ];
        let schemas = || {
            candidates
                .iter()
                .map(|name| crate::tools::schema(name).unwrap())
                .collect::<Vec<_>>()
        };
        let providers = crate::provider_config::ProviderStore::open_in_memory().unwrap();
        let make_run = || {
            RunContext::chat(
                RunIdentity {
                    platform: PlatformCapabilities::linux_for_test(),
                    ..RunIdentity::of(&ctx, "worker", Some("chat-session"))
                },
                Some(&store),
                false,
                &[],
                &[],
            )
            .with_wiring(crate::run_wiring::RunWiring {
                providers: Some(&providers),
                ..Default::default()
            })
        };
        let names = |run: &RunContext<'_>| {
            visible_tools(run, schemas(), None, true, true)
                .unwrap()
                .into_iter()
                .map(|schema| schema["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };

        // Without any capable providers, aliases and capability tools stay hidden.
        let without = make_run();
        assert_eq!(
            names(&without),
            vec!["providers_list", "question", "web_search"]
        );

        // Dispatch compatibility remains intact for legacy aliases.
        let egress = ToolEgress {
            policy: NetworkPolicy::Online,
        };
        let dispatch = Dispatch::Agent {
            editor: None,
            plugins: None,
            notice: None,
            egress: &egress,
            cancellation: None,
            agent_proposal: None,
        };
        for (tool, args) in [
            ("ask_operator", json!({"prompt": "ok?"})),
            ("web_lookup", json!({"query": "docs"})),
            ("provider_models_list", json!({})),
        ] {
            let call = Call {
                id: "alias",
                tool,
                args: &args,
            };
            assert!(
                matches!(
                    decide(&without, &ctx, call, &dispatch, None),
                    Decision::Allow(_)
                ),
                "{tool} must still dispatch for backwards compatibility"
            );
        }

        // Configuring capable providers surfaces only those capability tools.
        let mut provider = providers
            .create_with_protocol(
                "Gemini",
                crate::provider_config::ProviderKind::Local,
                "gemini-2.5-flash",
                Some("http://127.0.0.1:1"),
                crate::provider_config::AuthSource::None,
                crate::provider_config::ProviderProtocol::Gemini,
            )
            .unwrap();
        provider.models.extend([
            "capability:web_search".into(),
            "capability:image_generate".into(),
        ]);
        providers.upsert(&provider).unwrap();
        let with = make_run();
        assert_eq!(
            names(&with),
            vec![
                "provider_image_generate",
                "provider_web_search",
                "providers_list",
                "question",
                "web_search",
            ]
        );
    }
}
