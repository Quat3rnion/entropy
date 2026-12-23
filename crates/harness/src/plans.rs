//! Ultra-plan mode (card t_91ba88ec), slice 2: the plan draft surface.
//!
//! One planner agent turns a plan artifact's `source_prompt` into the
//! deliverable markdown. The runner reuses the recipe-step inference pattern
//! (crate::recipes::runtime): create a session, link it to a run card, run
//! one AgentLoop under the project's RunMeter and the provider
//! ConcurrencyGate, and capture the final assistant message into the plan as
//! durable evidence. The cost ceiling reuses the existing spending machinery:
//! it is stored as a per-run card limit, and the request admission path
//! (spending::assess through the adapter) stops the run when recorded spend
//! reaches it.
//!
//! A draft is now a planning swarm (crate::plans_swarm): the four default
//! roles and any operator-defined extra roles run as [`run_role`] calls under
//! the per-launch concurrency cap, and the coordinating planner merges their
//! outputs into the deliverable. This module keeps the artifact-facing draft
//! surface and the role primitive; the fan-out lives in plans_swarm.

use crate::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ProjectPolicy, RunOptions,
};
use crate::agents::AgentDefinition;
use crate::board::plans::{PlanArtifact, SpendSnapshot};
use crate::chat_tools::{Failover, ProviderAdapter};
use crate::controller::Controller;
use crate::run_budget::{RunBudget, RunMeter};
use crate::run_context::{RunContext, RunIdentity};
use crate::run_wiring::RunWiring;
use crate::subagents::Cancellation;
use crate::tools::{InteractionContext, ToolContext, ToolRegistry};
use crate::usage::UsageKind;
use crate::workspace::Workspace;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// One agent draft: the identity that runs and the prompt it receives. A
/// swarm role is one of these; the identity's tool allowlist is the role's
/// tool ceiling (empty means no tools).
pub(crate) struct Role {
    pub agent: AgentDefinition,
    pub prompt: String,
    /// True when `agent` is a stored identity from the agents registry (an
    /// operator extra role). A stored identity runs under its stored
    /// permission policy, like any other run of that agent, so a policy
    /// denial stays a denial. The synthetic built-in swarm roles are not
    /// stored: the store denies unknown agents by default and would filter
    /// out their tools, so they keep the allowlist ceiling alone.
    pub registered: bool,
}

/// Why a draft run did not produce a deliverable.
pub(crate) enum RunFailure {
    /// The existing spending machinery stopped the run at a ceiling.
    StoppedAtCostCeiling(String),
    Failed(String),
}

/// The result of one role draft before it is written to the artifact.
pub(crate) enum RoleOutcome {
    Completed(String),
    Failed(RunFailure),
}

pub(crate) enum DraftError {
    NotFound(String),
    Conflict(String),
    /// The request itself is wrong (an unknown role agent, revision
    /// feedback that names no role). The plan is untouched.
    Invalid(String),
}

impl DraftError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotFound(message) | Self::Conflict(message) | Self::Invalid(message) => {
                message.clone()
            }
        }
    }
}

/// The default number of role runs in flight when a launch does not choose
/// one. The cap is a per-launch choice, never a stored project setting.
pub(crate) const DEFAULT_SWARM_SIZE: usize = 2;
/// The most operator-defined extra roles one launch may add.
pub(crate) const MAX_EXTRA_ROLES: usize = 8;
/// The most role runs one launch may have in flight.
pub(crate) const MAX_SWARM_SIZE: usize = 32;

/// The role names the swarm owns; an extra role may not take one.
pub(crate) const RESERVED_ROLE_NAMES: [&str; 5] =
    ["builder", "critic", "acceptance", "researcher", "planner"];

/// One operator-defined extra role of a launch: a label, the task prompt the
/// role receives, and the stored agent identity it runs as.
#[derive(Debug, Clone)]
pub(crate) struct ExtraRole {
    pub name: String,
    pub prompt: String,
    pub agent: String,
}

/// The per-launch choices of a swarm draft. None of them is a stored project
/// setting: the operator chooses them when launching the draft.
#[derive(Debug, Default)]
pub(crate) struct DraftRequest {
    /// Operator-defined extra roles, in addition to the four defaults.
    pub roles: Vec<ExtraRole>,
    /// The most role runs in flight (the swarm size cap).
    pub swarm_size: usize,
    /// The cost ceiling for this launch; `None` falls back to the ceiling
    /// stored with the plan.
    pub cost_ceiling_usd: Option<f64>,
}

impl DraftRequest {
    /// Parse the draft request body. A missing, empty or null body is the
    /// default launch: the four default roles, the default cap, the stored
    /// ceiling. Only a present non-object, non-null body is a bad request.
    pub(crate) fn from_payload(payload: &serde_json::Value) -> Result<Self, String> {
        // A null body is the same request as an empty one: the client had
        // nothing to say. Only a present non-object, non-null body is wrong.
        let empty = serde_json::Map::new();
        let payload = if payload.is_null() {
            &empty
        } else {
            payload
                .as_object()
                .ok_or("The draft body must be a JSON object.")?
        };
        let mut request = DraftRequest::default();
        match payload.get("roles") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Array(items)) => {
                if items.len() > MAX_EXTRA_ROLES {
                    return Err(format!(
                        "A launch may add at most {MAX_EXTRA_ROLES} extra roles."
                    ));
                }
                for item in items {
                    let role = item
                        .as_object()
                        .ok_or("Every extra role must be a JSON object.")?;
                    let text = |key: &str, limit: usize| -> Result<String, String> {
                        let value = role
                            .get(key)
                            .and_then(serde_json::Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .ok_or_else(|| format!("Every extra role needs a {key}."))?
                            .to_owned();
                        if value.len() > limit || value.contains('\0') {
                            return Err(format!(
                                "The extra role {key} must be 1 to {limit} bytes without NUL."
                            ));
                        }
                        Ok(value)
                    };
                    let name = text("name", 96)?;
                    if RESERVED_ROLE_NAMES.contains(&name.as_str()) {
                        return Err(format!(
                            "The role name '{name}' belongs to the built-in swarm roles."
                        ));
                    }
                    if request.roles.iter().any(|role| role.name == name) {
                        return Err(format!("The extra role name '{name}' is a duplicate."));
                    }
                    let prompt = text("prompt", 65_536)?;
                    let agent = text("agent", 96)?;
                    request.roles.push(ExtraRole {
                        name,
                        prompt,
                        agent,
                    });
                }
            }
            Some(_) => return Err("roles must be an array of role objects.".into()),
        }
        match payload.get("swarm_size") {
            None | Some(serde_json::Value::Null) => request.swarm_size = DEFAULT_SWARM_SIZE,
            Some(value) => {
                let size = value.as_u64().ok_or("swarm_size must be a whole number.")?;
                if !(1..=MAX_SWARM_SIZE as u64).contains(&size) {
                    return Err(format!(
                        "swarm_size must be between 1 and {MAX_SWARM_SIZE}."
                    ));
                }
                request.swarm_size = size as usize;
            }
        }
        match payload.get("cost_ceiling_usd") {
            None | Some(serde_json::Value::Null) => request.cost_ceiling_usd = None,
            Some(value) => {
                let ceiling = value
                    .as_f64()
                    .ok_or("cost_ceiling_usd must be a number or null.")?;
                crate::spending::valid(Some(ceiling))?;
                request.cost_ceiling_usd = Some(ceiling);
            }
        }
        Ok(request)
    }
}

/// Draft one plan artifact with the planning swarm. The orchestration lives
/// in plans_swarm; this entry keeps the artifact-facing surface in one place.
pub(crate) fn draft(
    c: &Controller,
    plan_id: &str,
    request: &DraftRequest,
) -> Result<PlanArtifact, DraftError> {
    crate::plans_swarm::draft(c, plan_id, request)
}

/// The spend recorded for one draft session, priced like Stats.
pub(crate) fn spend_snapshot(c: &Controller, project: &str, session: &str) -> SpendSnapshot {
    crate::spending::session_view(c, project, session)
        .ok()
        .and_then(|view| view.get("spend").cloned())
        .and_then(|spend| serde_json::from_value(spend).ok())
        .unwrap_or_default()
}

/// The outcome of one role draft plus the model identity for provenance.
pub(crate) struct RoleResult {
    pub(crate) outcome: RoleOutcome,
    pub(crate) model: Option<(String, String)>,
}

/// Run one role as a plan draft: the session is already created and linked,
/// one AgentLoop runs under the project RunMeter and the provider
/// ConcurrencyGate, and the final assistant message is captured as the
/// deliverable. The swarm orchestrator calls this per role; the role's tool
/// ceiling is its agent identity's tool allowlist. Every role also runs under
/// a stored permission policy: an operator extra role under that of its
/// agent, a built-in role under that of `worker`.
pub(crate) fn run_role(
    c: &Controller,
    plan: &PlanArtifact,
    card: &crate::board::Card,
    session_id: &str,
    role: &Role,
    settings: &crate::sandbox::ProjectSettings,
) -> RoleResult {
    let policy = ProjectPolicy {
        inference: InferenceRoute::Local,
        offline: false,
        local_only: settings.local_only,
    };
    let (provider, fallbacks) = match c.subagent_targets(&plan.project_id, &role.agent, policy) {
        Some(targets) => targets,
        None => {
            return RoleResult {
                outcome: RoleOutcome::Failed(RunFailure::Failed(format!(
                    "No usable model for the {} planner.",
                    role.agent.name
                ))),
                model: None,
            }
        }
    };
    let model = (provider.name.clone(), provider.model.clone());
    let credential = match c.providers.admit_model_credential(&provider, true) {
        Ok(credential) => credential,
        Err(err) => {
            return RoleResult {
                outcome: RoleOutcome::Failed(RunFailure::Failed(format!(
                    "The planner credential is not available: {err}"
                ))),
                model: Some(model),
            }
        }
    };
    let route = ProviderAdapter::route_for(&provider);
    // The artifact deliverable is markdown, not the card-plan JSON contract,
    // and a role's tool ceiling is its identity's allowlist: an empty
    // allowlist grants no tools. A built-in role is not a stored agent: its
    // permission identity is `worker` and its own name stays the label.
    let tools = role.agent.tool_allow.clone();
    let identity = if role.registered {
        role.agent.name.as_str()
    } else {
        "worker"
    };
    // As for a first card run: a policy that nobody saved is allow.
    if !role.registered && !c.permissions.saved(identity).unwrap_or(true) {
        let _ = c.permissions.set(
            identity,
            &crate::tool_permissions::PermissionSet::new(
                crate::tool_permissions::ToolPermission::Allow,
            ),
        );
    }
    let permissions = Some(c.permissions.as_ref());
    let role_tools = |identity: RunIdentity| {
        RunContext::card(identity, permissions, false, &[], &tools).restrict_to(&tools)
    };
    let catalogue = role_tools(RunIdentity::new(
        c.platform,
        &plan.project_id,
        identity,
        None,
        &card.id,
    ));
    let schemas = match crate::subagents::schemas(c, &catalogue, None, false, false) {
        Ok(schemas) => schemas,
        Err(err) => {
            return RoleResult {
                outcome: RoleOutcome::Failed(RunFailure::Failed(err)),
                model: Some(model),
            }
        }
    };
    let cancellation = Cancellation::new(&c.sessions, session_id);
    // Each draft uses the project's run budget, like a recipe step.
    let budget = RunBudget::from_settings(settings);
    let meter = RunMeter::new(budget);
    let deadline = budget.deadline(Instant::now());
    let cancellation = cancellation.with_deadline(deadline);
    let board = c.board.clone();
    let project = plan.project_id.clone();
    let plan_id = plan.id.clone();
    let guard_settings = settings.clone();
    let adapter = ProviderAdapter::new_admitted(provider, credential, schemas, None)
        .with_failover(
            None,
            Failover {
                providers: c.providers.clone(),
                gate: c.gate.clone(),
                queue: c.queue.clone(),
                local_only: settings.local_only,
            },
            fallbacks,
        )
        .with_cancellation(cancellation)
        .with_run_meter(meter.clone())
        .with_send_validation(move || {
            crate::chat_tools::live_project_inference(&board, &project, &guard_settings)?;
            // A run whose plan is no longer drafting cannot overwrite it.
            match board.plan_artifact(&plan_id) {
                Ok(Some(artifact))
                    if artifact.state == crate::board::plans::PlanState::Drafting => {}
                Ok(_) => {
                    return Err(
                        "The plan is no longer drafting; the draft was not recorded.".into(),
                    )
                }
                Err(err) => return Err(err.to_string()),
            }
            Ok(())
        });
    let run_context = role_tools(RunIdentity::new(
        c.platform,
        &plan.project_id,
        identity,
        Some(session_id),
        &card.id,
    ))
    .with_wiring(RunWiring {
        sessions: Some(&c.sessions),
        session_id: Some(session_id),
        traces: Some(&c.traces),
        usage: Some(&c.usage),
        usage_kind: UsageKind::Card,
        interactions: Some(InteractionContext {
            controller: c,
            card_id: Some(&card.id),
            session_id: Some(session_id),
        }),
        providers: Some(&c.providers),
        plugins: Some(&c.plugins),
        ..RunWiring::default()
    });
    // The planner has no tools, so the workspace only anchors a root. A
    // project checkout is used when the project has one, like chat.
    let root_path = c
        .board
        .project(&plan.project_id)
        .ok()
        .and_then(|project| c.workspace_root(&project).ok())
        .flatten();
    let root = root_path
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::types::scratch_root().join("plan-drafts"));
    let _ = std::fs::create_dir_all(&root);
    let ctx = ToolContext {
        root: root.clone(),
        workspace: Arc::new(Workspace::new(root)),
        card_id: card.id.clone(),
        owner: role.agent.name.clone(),
        services: match c.tool_services(&run_context) {
            Ok(services) => services,
            Err(err) => {
                return RoleResult {
                    outcome: RoleOutcome::Failed(RunFailure::Failed(err)),
                    model: Some(model),
                }
            }
        },
        board: Some(c.board.clone()),
        journal: None,
    };
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(adapter)]),
        ToolRegistry::for_platform(c.platform),
    );
    let options = RunOptions {
        agent: Some(&role.agent),
        deadline,
        run_meter: Some(meter),
        ..RunOptions::default()
    };
    let outcome = loop_.run_with_instructions(
        &role.prompt,
        ProjectPolicy {
            inference: route,
            offline: false,
            local_only: settings.local_only,
        },
        &ctx,
        &run_context,
        options,
        None,
    );
    // A draft does not resume, so an unanswered question is over.
    for request in c.permissions.pending(Some(identity)).unwrap_or_default() {
        if request.session.as_deref() == Some(session_id) {
            let _ = c.permissions.deny(&request.id);
        }
    }
    let outcome = match outcome {
        Ok(_) => match c.sessions.last_assistant(session_id) {
            Ok(Some(markdown)) if !markdown.trim().is_empty() => RoleOutcome::Completed(markdown),
            Ok(_) => {
                RoleOutcome::Failed(RunFailure::Failed("The planner returned no answer.".into()))
            }
            Err(err) => RoleOutcome::Failed(RunFailure::Failed(err.to_string())),
        },
        Err(AgentError::SpendingPaused(reason)) => {
            RoleOutcome::Failed(RunFailure::StoppedAtCostCeiling(reason))
        }
        Err(err) => RoleOutcome::Failed(RunFailure::Failed(err.to_string())),
    };
    RoleResult {
        outcome,
        model: Some(model),
    }
}
