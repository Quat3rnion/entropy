//! Automatic card execution: the controller runs the agent loop end to end.
//!
//! `run_card` closes the last execution gap: tick reserves the card, the
//! controller builds the card's tool context (project directory or worktree,
//! model route, tool permissions, memory, skills), runs the loop to
//! completion, verifies the resulting deltas in clean checkouts, and lands
//! the card on done, review or blocked with the evidence recorded. Every
//! transition is the same one a worker via the CLI would take.

use crate::agent::{AgentLoop, ProjectPolicy, RunOptions};
use crate::board::{Card, CardStatus};
use crate::tools::{ToolContext, ToolRegistry, ToolServices};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardRunOutcome {
    pub card_id: String,
    /// Includes `waiting_for_operator` when an interaction pauses the run.
    pub status: String,
    /// done | review | blocked | running (unchanged)
    pub card_state: CardStatus,
    pub steps: usize,
    pub checks: Value,
    pub error: Option<String>,
    pub steps_summary: Vec<Value>,
}

/// The controller's execution policy for an automatic run.
#[derive(Default)]
pub struct CardRunPolicy {
    pub offline: bool,
    /// Project policy inference route override; default scripted for tests,
    /// resolved from the model route when a provider is configured.
    pub inference: Option<ProjectPolicy>,
    /// Tool-egression for the run.
    pub network: bool,
    /// In-run approval wait.
    pub approval_wait: Option<Duration>,
    /// Builds the loop's router per run: scripted for deterministic tests, or
    /// provider-backed for real runs. A fresh router per run keeps the loop
    /// free of cross-run state.
    pub router_builder: Option<Box<dyn Fn() -> crate::agent::InferenceRouter + Send + Sync>>,
    /// The agent definition for the run (tool allowlist, prompts).
    pub agent: Option<crate::agents::AgentDefinition>,
}

fn policy_for(
    controller: &crate::controller::Controller,
    card: &Card,
    run: &CardRunPolicy,
) -> ProjectPolicy {
    if let Some(forced) = run.inference {
        return forced;
    }
    // A provider-backed model route means hosted inference; otherwise the
    // loop runs scripted (no model configured is a configuration state, and
    // the run lands blocked with that reason).
    let has_model = controller
        .chat_provider(&card.project_id, None, None)
        .is_some();
    if has_model && !run.offline {
        ProjectPolicy::hosted()
    } else {
        ProjectPolicy::scripted()
    }
}

fn tool_context<'a>(
    controller: &'a crate::controller::Controller,
    card: &Card,
    directory: PathBuf,
) -> ToolContext<'a> {
    let workspace = Arc::new(crate::workspace::Workspace::new(directory.clone()));
    ToolContext {
        root: directory,
        workspace,
        card_id: card.id.clone(),
        owner: "controller".to_string(),
        services: ToolServices {
            memory: Some(controller.memory.clone()),
            extensions: Some(controller.extensions.clone()),
            schedules: Some(controller.schedules.clone()),
            plugins: Some(controller.plugins.clone()),
            lsp: Some(controller.lsp.clone()),
            providers: Some(controller.providers.as_ref()),
            agent: Some("controller".to_string()),
            project: Some(card.project_id.clone()),
            attachment_scope: None,
        },
        board: Some(controller.board.clone()),
        journal: Some(Arc::new(crate::journal::Journal::open_in_memory().unwrap())),
    }
}

/// Run one card end to end. The card must be in Triage/Ready/Todo; the
/// controller readies it, reserves it via tick, runs the loop, verifies and
/// lands it. A card already running is reported unchanged.
/// Finish any open attempt on the card so the next dispatch is not refused
/// with "already running". The circuit breaker counts these finished failed
/// attempts from the event log.
fn release_open_attempt(controller: &crate::controller::Controller, card_id: &str) {
    if let Ok(attempts) = controller.board.attempts(card_id) {
        for attempt in attempts.iter().filter(|a| a.finished_at.is_none()) {
            let _ = controller.board.retry_attempt(&attempt.id);
        }
    }
}

pub fn run_card(
    controller: &crate::controller::Controller,
    card_id: &str,
    run: &CardRunPolicy,
) -> Result<CardRunOutcome, String> {
    let card = controller.board.card(card_id).map_err(|e| e.to_string())?;
    if card.status == CardStatus::Running {
        return Ok(CardRunOutcome {
            card_id: card.id.clone(),
            status: "already_running".to_string(),
            card_state: card.status.clone(),
            steps: 0,
            checks: json!({}),
            error: Some("the card is already reserved; a run is in progress".to_string()),
            steps_summary: Vec::new(),
        });
    }
    if card.status == CardStatus::Blocked {
        let pending = controller.interactions.list(crate::interactions::Filter {
            card: Some(card_id),
            state: Some(crate::interactions::State::Pending),
            ..Default::default()
        })?;
        let item = pending
            .into_iter()
            .find_map(|item| {
                match controller
                    .board
                    .owns_interaction_block(card_id, &item.block_reason())
                {
                    Ok(true) => Some(Ok(item)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error.to_string())),
                }
            })
            .transpose()?;
        if let Some(item) = item {
            return Ok(CardRunOutcome {
                card_id: card.id,
                status: "waiting_for_operator".into(),
                card_state: card.status,
                steps: 0,
                checks: json!({}),
                error: Some(item.block_reason()),
                steps_summary: Vec::new(),
            });
        }
    }
    let directory = controller
        .board
        .project(&card.project_id)
        .map_err(|e| e.to_string())?
        .directory
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .ok_or_else(|| "the project has no enrolled directory".to_string())?;

    // Worktree execution: provision the card's isolated worktree when the
    // override asks for it.
    let directory = {
        let override_ = controller
            .overrides
            .get(card_id)
            .map_err(|e| e.to_string())?;
        let wants_worktree = override_.as_ref().map(|o| o.worktree).unwrap_or(false);
        if wants_worktree {
            let record = controller.card_worktree(card_id)?;
            PathBuf::from(record["path"].as_str().unwrap_or_default().to_string())
        } else {
            directory
        }
    };

    // Readied then reserved through the same dispatch path a worker uses.
    // A card already Ready (or triaged back and re-promoted) stays as is.
    let current = controller.board.card(card_id).map_err(|e| e.to_string())?;
    if current.status != CardStatus::Ready {
        controller.board.ready(card_id).map_err(|e| e.to_string())?;
    }
    let tick = controller.tick(&card.project_id)?;
    if !tick.reserved.iter().any(|id| id == card_id) {
        let reason = tick
            .waiting
            .get(card_id)
            .cloned()
            .unwrap_or_else(|| "not eligible after readying".to_string());
        return Ok(CardRunOutcome {
            card_id: card.id.clone(),
            status: "blocked".to_string(),
            card_state: controller
                .board
                .card(card_id)
                .map_err(|e| e.to_string())?
                .status,
            steps: 0,
            checks: json!({}),
            error: Some(format!("dispatch did not reserve the card: {reason}")),
            steps_summary: Vec::new(),
        });
    }

    let agent_name = run
        .agent
        .as_ref()
        .map(|agent| agent.name.clone())
        .unwrap_or_else(|| "worker".to_string());
    let worker = controller
        .lifecycle
        .run_for_card(card_id)
        .map_err(|error| error.to_string())?
        .ok_or("reserved card has no worker run")?;
    let mut ctx = tool_context(controller, &card, directory.clone());
    let mut policy = policy_for(controller, &card, run);
    policy.offline |= run.offline;
    // Without an injected router the run uses the configured provider, the
    // same model chat uses, and holds a concurrency permit for its duration.
    let mut _permit = None;
    let mut context_budget = None;
    let loop_ = match &run.router_builder {
        Some(builder) => AgentLoop::new(builder(), ToolRegistry::builtins()),
        None => match controller.agent_provider(&card.project_id, &card.id, &agent_name) {
            Some(provider) if !run.offline => {
                match controller.gate.try_acquire(&provider.id) {
                    Ok(permit) => _permit = Some(permit),
                    Err(busy) => {
                        let reason = busy.to_string();
                        release_open_attempt(controller, &card.id);
                        let _ = controller.board.block_card(
                            &card.id,
                            crate::board::BlockKind::Transient,
                            &reason,
                        );
                        return Ok(CardRunOutcome {
                            card_id: card.id.clone(),
                            status: "failed".to_string(),
                            card_state: controller
                                .board
                                .card(&card.id)
                                .map_err(|e| e.to_string())?
                                .status,
                            steps: 0,
                            checks: json!({}),
                            error: Some(reason),
                            steps_summary: Vec::new(),
                        });
                    }
                }
                let secret = controller
                    .providers
                    .resolve_secret(&provider.id)
                    .map_err(|e| e.to_string())?;
                let schemas = ToolRegistry::builtins()
                    .names()
                    .into_iter()
                    .filter_map(crate::tools::schema)
                    .collect();
                policy.inference = crate::chat_tools::ProviderAdapter::route_for(&provider);
                let adapter =
                    crate::chat_tools::ProviderAdapter::new(provider, secret, schemas, None)
                        .with_context_sink(crate::chat_tools::ContextSink {
                            ledger: controller.usage.clone(),
                            scope: "card".to_string(),
                            scope_id: card.id.clone(),
                        });
                // Compact before the model's own limit when it is known.
                context_budget = adapter
                    .window()
                    .map(|window| (window as usize).saturating_mul(3) / 4);
                AgentLoop::new(
                    crate::agent::InferenceRouter::new(vec![Box::new(adapter)]),
                    ToolRegistry::builtins(),
                )
            }
            _ => AgentLoop::new(
                crate::agent::InferenceRouter::new(vec![Box::new(
                    crate::agent::ScriptedModel::new(Vec::new()),
                )]),
                ToolRegistry::builtins(),
            ),
        },
    };
    let answers =
        controller
            .interactions
            .deferred_answers(&card.project_id, Some(card_id), None)?;
    let mut goal = format!("{}\n\n{}", card.title, card.body);
    if !answers.is_empty() {
        goal.push_str("\n\n");
        goal.push_str(&crate::interactions::operator_answers(&answers));
    }
    // The operator chose "allow everything" for workers; seed that once so
    // enforcing the store does not deny every tool. A saved set (edited in
    // Agents) is never overwritten.

    if !controller.permissions.saved(&agent_name).unwrap_or(true) {
        let _ = controller.permissions.set(
            &agent_name,
            &crate::tool_permissions::PermissionSet {
                default: crate::tool_permissions::ToolPermission::Allow,
                rules: Vec::new(),
            },
        );
    }
    // Each run gets a session, linked to the card, so its transcript (model
    // turns, tool calls and results) can be read back from the card.
    let session = controller
        .sessions
        .create(&agent_name, &card.project_id, &card.title)
        .ok();
    if let Some(session) = &session {
        let _ = controller.sessions.link_card(&card.id, &session.id);
        ctx.services.attachment_scope = Some((controller.attachments.clone(), session.id.clone()));
    }
    let options = RunOptions {
        agent: run.agent.as_ref(),
        providers: Some(controller.providers.as_ref()),
        permissions: Some(&controller.permissions),
        approval_wait: run.approval_wait,
        interaction_wait: run.approval_wait,
        interactions: Some(crate::tools::InteractionContext {
            controller,
            card_id: Some(card_id),
            session_id: session.as_ref().map(|session| session.id.as_str()),
        }),
        lifecycle: Some(&controller.lifecycle),
        run_id: Some(&worker.id),
        route_key: Some(&card.id),
        context_budget,
        sessions: session.as_ref().map(|_| controller.sessions.as_ref()),
        session_id: session.as_ref().map(|session| session.id.as_str()),
        traces: Some(controller.traces.as_ref()),
        usage: Some(controller.usage.as_ref()),
        usage_kind: crate::usage::UsageKind::Card,
        ..RunOptions::default()
    };
    // The options carry the agent, its permissions and the approval wait;
    // a plain run() dropped them all.
    let steps = loop_.run_with(&goal, policy, &ctx, options);

    let steps = match steps {
        Ok(steps) => {
            controller.interactions.mark_delivered(&answers)?;
            steps
        }
        Err(crate::agent::AgentError::InteractionPending(id)) => {
            let item = controller
                .interactions
                .get(&id)?
                .ok_or("interaction not found")?;
            let reason = item.block_reason();
            let released = controller
                .board
                .release_for_interaction(&worker.attempt_id, &reason)
                .map_err(|error| error.to_string())?;
            if released {
                // The answer can arrive after the bounded wait but before the
                // board block. Check again after committing the block.
                let item = controller
                    .interactions
                    .get(&id)?
                    .ok_or("interaction not found")?;
                if item.state == crate::interactions::State::Pending {
                    let _ = controller.notifications.append(
                        crate::notifications::NotificationKind::Question,
                        "Waiting for the operator",
                        &reason,
                        Some(card_id),
                        item.session_id.as_deref(),
                    );
                } else {
                    controller.resume_interaction(&item)?;
                }
                controller.interactions.mark_delivered(&answers)?;
            }
            return Ok(CardRunOutcome {
                card_id: card.id,
                status: "waiting_for_operator".into(),
                card_state: controller
                    .board
                    .card(card_id)
                    .map_err(|error| error.to_string())?
                    .status,
                steps: 0,
                checks: json!({}),
                error: Some(reason),
                steps_summary: Vec::new(),
            });
        }
        Err(err) => {
            // The run failed: block the card with the reason so the operator
            // sees it, instead of leaving it running.
            let reason = err.to_string();
            // Release the reserved attempt while the card is still Running;
            // blocking first would leave the attempt stuck open and the next
            // dispatch refused with "already running".
            release_open_attempt(controller, &card.id);
            let _ =
                controller
                    .board
                    .block_card(&card.id, crate::board::BlockKind::Transient, &reason);
            return Ok(CardRunOutcome {
                card_id: card.id.clone(),
                status: "failed".to_string(),
                card_state: controller
                    .board
                    .card(&card.id)
                    .map_err(|e| e.to_string())?
                    .status,
                steps: 0,
                checks: json!({}),
                error: Some(reason),
                steps_summary: Vec::new(),
            });
        }
    };
    // Verify the deltas in clean checkouts.
    let deltas = ctx.workspace.deltas_for(&card.id);
    let repo = crate::fixture::DisposableRepo::wrap(directory.clone());
    let verification =
        crate::verifier::verify_with_deltas(&repo, &card.id, &deltas, "cargo test --quiet");
    let outcome_name = |outcome: Option<&crate::verifier::CheckOutcome>| match outcome {
        Some(crate::verifier::CheckOutcome::Passed) => "passed",
        Some(crate::verifier::CheckOutcome::Failed) => "failed",
        _ => "not_run",
    };
    let checks = json!({
        "regression": outcome_name(verification.as_ref().ok().map(|v| &v.candidate)),
        "base": outcome_name(verification.as_ref().ok().map(|v| &v.base)),
        "candidate_revision": verification.as_ref().ok().map(|v| v.candidate_revision.clone()).unwrap_or_default(),
    });

    let steps_summary: Vec<Value> = steps
        .iter()
        .map(|step| {
            json!({
                "tool": step.tool,
                "output_bytes": step.result.output.len(),
            })
        })
        .collect();

    let candidate_passed = verification
        .as_ref()
        .map(|v| v.candidate == crate::verifier::CheckOutcome::Passed)
        .unwrap_or(false);
    let outcome_status = if candidate_passed {
        // Land on review: the operator decides done. A card with no contract
        // can be completed directly by the controller policy; review keeps a
        // human in the loop by default.
        let _ = controller
            .board
            .request_review(&card.id)
            .map_err(|e| e.to_string());
        "review"
    } else {
        let reason = format!(
            "verification did not pass (regression {}); deltas kept for inspection",
            checks["regression"]
        );
        release_open_attempt(controller, card.id.as_str());
        let _ = controller
            .board
            .block_card(&card.id, crate::board::BlockKind::Transient, &reason)
            .map_err(|e| e.to_string());
        "blocked"
    };
    Ok(CardRunOutcome {
        card_id: card.id.clone(),
        status: outcome_status.to_string(),
        card_state: controller
            .board
            .card(&card.id)
            .map_err(|e| e.to_string())?
            .status,
        steps: steps.len(),
        checks,
        error: None,
        steps_summary,
    })
}
