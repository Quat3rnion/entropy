//! Ultra-plan mode (card t_91ba88ec), slice 1: the single-agent draft.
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
//! Slice-2 seam: a [`Role`] is one agent draft (identity plus prompt).
//! [`draft`] runs exactly the planner role; a swarm runs the role runner per
//! role under its own cap and merges the results into the artifact.

use crate::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ProjectPolicy, RunOptions,
};
use crate::agents::{AgentDefinition, AgentScope};
use crate::board::plans::{DraftOutcome, DraftRun, PlanArtifact, SpendSnapshot};
use crate::chat_tools::{Failover, ProviderAdapter};
use crate::controller::Controller;
use crate::run_budget::{RunBudget, RunMeter};
use crate::run_context::{RunContext, RunIdentity};
use crate::run_wiring::RunWiring;
use crate::spending::CardLimit;
use crate::subagents::Cancellation;
use crate::tools::{InteractionContext, ToolContext, ToolRegistry};
use crate::usage::UsageKind;
use crate::workspace::Workspace;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// The built-in planner identity. It leaves model selection to routing and
/// grants no tools: slice 1 is a writing task, research roles come later.
const PLANNER_NAME: &str = "planner";

const PLANNER_SYSTEM_PROMPT: &str = "\
You are the planner for Entropy's ultra-plan mode. One planning agent drafts
the plan document for the operator's request.

Write a single Markdown plan document that covers the goal, the approach,
the work steps, the risks, and an \"Acceptance criteria\" section of
checkable statements. Start with one level-1 heading that names the plan.
The document must stand on its own for the operator who reviews it.

Reply with the Markdown document only: no questions, no commentary outside
the document, and no claim of work that was not done. You have no tools.";

/// One agent draft: the identity that runs and the prompt it receives. A
/// swarm role is one of these plus its own cost and tool ceilings, added in
/// a later slice.
pub(crate) struct Role {
    pub agent: AgentDefinition,
    pub prompt: String,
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
}

impl DraftError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotFound(message) | Self::Conflict(message) => message.clone(),
        }
    }
}

fn planner_role(plan: &PlanArtifact) -> Role {
    Role {
        agent: AgentDefinition {
            name: PLANNER_NAME.into(),
            soul_md: String::new(),
            system_prompt: PLANNER_SYSTEM_PROMPT.into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: Vec::new(),
            scope: AgentScope::Global,
        },
        prompt: plan.source_prompt.clone(),
    }
}

/// Draft one plan artifact with the single planner role. The state machine
/// lives in the board store: this records the intent before the first model
/// call, then writes the outcome (or the failure) as durable evidence.
pub(crate) fn draft(c: &Controller, plan_id: &str) -> Result<PlanArtifact, DraftError> {
    let conflict = |err: crate::board::BoardError| DraftError::Conflict(err.to_string());
    let plan = c
        .board
        .plan_artifact(plan_id)
        .map_err(conflict)?
        .ok_or_else(|| DraftError::NotFound(format!("plan artifact {plan_id}")))?;
    let settings = c
        .board
        .project_settings(&plan.project_id)
        .map_err(|err| DraftError::Conflict(err.to_string()))?;
    if settings.offline {
        return Err(DraftError::Conflict(
            "The project has inference offline.".into(),
        ));
    }
    // Persist the intent before the first effect.
    let plan = c.board.begin_plan_draft(plan_id).map_err(conflict)?;

    let card = match c.board.create_card(
        &plan.project_id,
        &format!("Draft plan: {}", plan.title),
        &format!("Single-agent plan draft for plan artifact {}.", plan.id),
        0,
        &[],
    ) {
        Ok(card) => card,
        Err(err) => return Err(conflict(err)),
    };
    if let Some(ceiling) = plan.cost_ceiling_usd {
        if let Err(err) = c.board.save_card_spending(
            &card.id,
            &CardLimit {
                limit_usd: Some(ceiling),
            },
        ) {
            return Err(conflict(err));
        }
    }
    let session = match c.sessions.create(
        PLANNER_NAME,
        &plan.project_id,
        &format!("Draft plan: {}", plan.title),
    ) {
        Ok(session) => session,
        Err(err) => {
            let _ = c.board.fail_plan_draft(
                &plan.id,
                failed_run(&card.id, "", "unresolved", err.to_string()),
                SpendSnapshot::default(),
            );
            return Err(DraftError::Conflict(err.to_string()));
        }
    };
    if let Err(err) = c.sessions.link_card(&card.id, &session.id) {
        let _ = c.board.fail_plan_draft(
            &plan.id,
            failed_run(&card.id, &session.id, "unresolved", err.to_string()),
            SpendSnapshot::default(),
        );
        return Err(DraftError::Conflict(err.to_string()));
    }

    let result = run_role(
        c,
        &plan,
        &card,
        &session.id,
        &planner_role(&plan),
        &settings,
    );
    let spend = spend_snapshot(c, &plan.project_id, &session.id);
    let model = result.model;
    let model_label = model
        .as_ref()
        .map(|(name, model)| format!("{name}:{model}"))
        .unwrap_or_else(|| "unresolved".into());
    match result.outcome {
        RoleOutcome::Completed(markdown) => c
            .board
            .complete_plan_draft(
                &plan.id,
                &markdown,
                DraftRun {
                    card: card.id.clone(),
                    session: session.id.clone(),
                    model: model_label,
                    outcome: DraftOutcome::Completed,
                    error: None,
                    at: chrono::Utc::now(),
                },
                spend,
            )
            .map_err(conflict),
        RoleOutcome::Failed(failure) => {
            let (outcome, message) = match failure {
                RunFailure::StoppedAtCostCeiling(reason) => {
                    (DraftOutcome::StoppedAtCostCeiling, reason)
                }
                RunFailure::Failed(message) => (DraftOutcome::Failed, message),
            };
            c.board
                .fail_plan_draft(
                    &plan.id,
                    DraftRun {
                        card: card.id.clone(),
                        session: session.id.clone(),
                        model: model_label,
                        outcome,
                        error: Some(message.clone()),
                        at: chrono::Utc::now(),
                    },
                    spend,
                )
                .map_err(conflict)?;
            Err(DraftError::Conflict(message))
        }
    }
}

fn failed_run(card: &str, session: &str, model: &str, error: String) -> DraftRun {
    DraftRun {
        card: card.into(),
        session: session.into(),
        model: model.into(),
        outcome: DraftOutcome::Failed,
        error: Some(error),
        at: chrono::Utc::now(),
    }
}

/// The spend recorded for one draft session, priced like Stats.
fn spend_snapshot(c: &Controller, project: &str, session: &str) -> SpendSnapshot {
    crate::spending::session_view(c, project, session)
        .ok()
        .and_then(|view| view.get("spend").cloned())
        .and_then(|spend| serde_json::from_value(spend).ok())
        .unwrap_or_default()
}

/// The outcome of one role draft plus the model identity for provenance.
struct RoleResult {
    outcome: RoleOutcome,
    model: Option<(String, String)>,
}

/// Run one role as a plan draft: the session is already created and linked,
/// one AgentLoop runs under the project RunMeter and the provider
/// ConcurrencyGate, and the final assistant message is captured as the
/// deliverable. A later slice calls this per swarm role with role-specific
/// ceilings.
fn run_role(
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
    let catalogue = RunContext::recipe_step(
        RunIdentity::new(
            c.platform,
            &plan.project_id,
            &role.agent.name,
            None,
            &card.id,
        ),
        &c.permissions,
        // The artifact deliverable is markdown, not the card-plan JSON
        // contract, so the planner does not run in plan-output mode.
        false,
        &[],
        &[],
        &[],
    );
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
    let run_context = RunContext::recipe_step(
        RunIdentity::new(
            c.platform,
            &plan.project_id,
            &role.agent.name,
            Some(session_id),
            &card.id,
        ),
        &c.permissions,
        false,
        &[],
        &[],
        &[],
    )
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
    let outcome = match loop_.run_with_instructions(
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
    ) {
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
