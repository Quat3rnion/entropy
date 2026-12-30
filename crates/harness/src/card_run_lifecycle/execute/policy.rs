use super::*;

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
    #[serde(default)]
    pub instructions: Vec<String>,
}

/// The controller's execution policy for an automatic run.
#[derive(Default)]
pub struct CardRunPolicy {
    /// A specialist schedule may only start a card with this owner.
    pub expected_profile: Option<String>,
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
    /// Time a phase can wait in the live run before releasing the worker slot.
    pub phase_queue_wait: Option<Duration>,
    /// Explicit external ACP target for this run. When set, one ACP turn
    /// replaces the hosted model loop; there is no provider fallback.
    pub acp: Option<crate::acp_client::card::AcpCardTarget>,
}

pub(super) fn policy_for(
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

/// Resolve the configured first model the same way before and after dispatch.
pub(super) fn card_model_targets(
    controller: &crate::controller::Controller,
    card: &Card,
    specialist: &crate::profiles::Profile,
    agent: Option<&crate::agents::AgentDefinition>,
    phase: Option<&PhaseTarget>,
    policy: ProjectPolicy,
) -> Result<Option<(crate::provider_config::ProviderConfig, Vec<ModelTarget>)>, String> {
    if let Some(target) = phase {
        return controller
            .phase_targets(&card.project_id, target, policy.local_only)
            .map(Some)
            .ok_or_else(|| "The selected model phase has no usable provider.".into());
    }
    if let Some(target) = specialist.config.model.as_ref() {
        return controller
            .phase_targets(
                &card.project_id,
                target,
                policy.local_only || policy.offline,
            )
            .map(Some)
            .ok_or_else(|| "The owner profile has no usable model.".into());
    }
    if let Some(target) = agent.and_then(|a| a.explicit_default_model()) {
        return controller
            .phase_targets(
                &card.project_id,
                &target,
                policy.local_only || policy.offline,
            )
            .map(Some)
            .ok_or_else(|| "The agent's saved model is unavailable.".into());
    }
    Ok(controller.agent_provider(
        &card.project_id,
        &card.id,
        agent.map_or("worker", |agent| agent.name.as_str()),
    ))
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct RunEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) failure_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) no_change: Option<String>,
    pub(super) attempt_id: String,
    pub(super) instructions: Vec<String>,
    pub(super) error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) block_kind: Option<crate::board::BlockKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) retry_class: Option<crate::board::auto_retry::RetryClass>,
    pub(super) files_changed: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) focus_paths: Vec<String>,
    pub(super) failed_checks: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) assembled_deliverables: String,
}

pub(crate) fn consecutive_failures(board: &crate::board::Board, card: &str) -> Result<u32, String> {
    let mut failures = 0u32;
    for event in board
        .events(card)
        .map_err(|err| err.to_string())?
        .into_iter()
        .rev()
    {
        if event.kind == "attempt.run_outcome" {
            let outcome: RunEvidence =
                serde_json::from_str(&event.detail).map_err(|err| err.to_string())?;
            if outcome.block_kind == Some(crate::board::BlockKind::ProviderQuota) {
                continue;
            }
            if outcome.error.is_none() {
                break;
            }
            failures = failures.saturating_add(1);
        }
    }
    Ok(failures)
}

pub(super) fn bounded(text: &str) -> String {
    const LIMIT: usize = 1024;
    let safe = crate::traces::TraceStore::redact(text);
    if safe.len() <= LIMIT {
        safe
    } else {
        let end = crate::instructions::floor_boundary(&safe, LIMIT - " [truncated]".len());
        format!("{} [truncated]", &safe[..end])
    }
}

pub(super) fn changed_files(deltas: &[crate::attribution::Delta]) -> String {
    bounded(
        &deltas
            .iter()
            .map(|delta| delta.path.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|path| path.escape_debug().to_string())
            .collect::<Vec<_>>()
            .join(", "),
    )
}

pub(super) fn previous_attempts(
    board: &crate::board::Board,
    card: &str,
    current: &str,
) -> Result<String, String> {
    let unselected = board.best_of_unselected(card).map_err(|e| e.to_string())?;
    let mut number = 0;
    let mut id = String::new();
    let mut evidence: Option<RunEvidence> = None;
    let mut review = VecDeque::new();
    let mut requested = None;
    let mut recent = VecDeque::new();
    for event in board.events(card).map_err(|err| err.to_string())? {
        match event.kind.as_str() {
            "attempt.reserved" => {
                if unselected.contains(&event.detail) {
                    continue;
                }
                if number > 0 {
                    if recent.len() == 2 {
                        recent.pop_front();
                    }
                    recent.push_back((number, evidence.take(), std::mem::take(&mut review)));
                }
                if event.detail == current {
                    break;
                }
                id = event.detail;
                number += 1;
            }
            "attempt.run_outcome" => {
                evidence = serde_json::from_str::<RunEvidence>(&event.detail)
                    .ok()
                    .filter(|row| row.attempt_id == id);
            }
            "review.changes_requested" | "auto_review.rework_ready" => {
                if let Ok(detail) = serde_json::from_str::<Value>(&event.detail) {
                    if let Some(feedback) = detail["feedback"].as_str() {
                        requested = Some((number, feedback.to_owned()));
                    } else if let Some(text) =
                        detail["rationale"].as_str().filter(|text| !text.is_empty())
                    {
                        if review.len() == 2 {
                            review.pop_front();
                        }
                        let author = detail["reviewer"]
                            .as_str()
                            .filter(|name| !name.is_empty())
                            .unwrap_or("Operator");
                        review.push_back(bounded(&format!("{author}: {text}")));
                    }
                }
            }
            _ => {}
        }
    }
    let mut summary = String::new();
    for (number, evidence, review) in recent {
        let error = evidence.as_ref().and_then(|row| row.error.as_deref());
        let feedback = requested.as_ref().filter(|(attempt, _)| *attempt == number);
        if let Some(error) = error {
            let _ = write!(
                summary,
                "\n\nPrevious attempt {number} failed:\nError: {error}"
            );
        } else if !review.is_empty() && feedback.is_none() {
            let _ = write!(
                summary,
                "\n\nPrevious attempt {number} received review feedback:"
            );
        } else if feedback.is_none() {
            continue;
        }
        if let Some(row) = evidence {
            if !row.files_changed.is_empty() {
                let _ = write!(summary, "\nFiles changed: {}", row.files_changed);
            }
            for (check, output) in row.failed_checks {
                let _ = write!(summary, "\nCheck {check}:\n{output}");
            }
        }
        for comment in review {
            let _ = write!(summary, "\nOperator review: {comment}");
        }
        if let Some((_, feedback)) = feedback {
            let _ = write!(summary, "\n\n{feedback}");
        }
    }
    Ok(summary)
}

pub(super) fn finish_run(
    board: &crate::board::Board,
    evidence: &RunEvidence,
) -> Result<CardStatus, String> {
    finish_run_with_candidate(board, evidence, None)
}

pub(super) fn finish_run_with_candidate(
    board: &crate::board::Board,
    evidence: &RunEvidence,
    candidate: Option<crate::board::review::Candidate<'_>>,
) -> Result<CardStatus, String> {
    let detail = serde_json::to_string(evidence).map_err(|error| error.to_string())?;
    board
        .finish_card_run_in(
            &evidence.attempt_id,
            &detail,
            evidence.error.as_deref().map(|reason| {
                (
                    evidence
                        .block_kind
                        .unwrap_or(crate::board::BlockKind::Transient),
                    reason,
                )
            }),
            candidate,
            None,
        )
        .map_err(|error| error.to_string())
}

pub(super) fn before_model_failure(
    controller: &crate::controller::Controller,
    card: &Card,
    worker: &crate::lifecycle::WorkerRun,
    reason: &str,
) -> Result<CardRunOutcome, String> {
    let evidence = RunEvidence {
        attempt_id: worker.attempt_id.clone(),
        error: Some(bounded(reason)),
        ..Default::default()
    };
    if !crate::card_run_lifecycle::state::project_worker(
        &controller.board,
        &worker.attempt_id,
        TerminalKind::Blocked,
    )
    .map_err(|error| error.to_string())?
    {
        let _ = controller
            .lifecycle
            .terminal(&worker.id, TerminalKind::Blocked);
    }
    let card_state = finish_run(&controller.board, &evidence)?;
    Ok(CardRunOutcome {
        card_id: card.id.clone(),
        status: "failed".into(),
        card_state,
        steps: 0,
        checks: json!({}),
        error: evidence.error,
        steps_summary: Vec::new(),
        instructions: Vec::new(),
    })
}

/// Queue admission belongs to the live attempt. Never leave an item for the
/// drainer to replay after a stopped or unknown attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PhaseHandoff {
    pub queue_id: String,
    pub session_id: String,
    pub phase: RunPhase,
    pub model: ModelTarget,
    pub(super) fallbacks: Vec<ModelTarget>,
    pub(super) draft: Option<Draft>,
    pub(super) editor_after_planner: Option<PhaseTarget>,
    pub(super) profile_fingerprint: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) autonomous_settings: Option<ProjectSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) autonomous_attempt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) autonomous_route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) split_base_revision: Option<String>,
}

pub(super) fn profile_fingerprint(
    profile: Option<&crate::agents::AgentDefinition>,
    specialist: &crate::profiles::Profile,
) -> Result<Option<[u8; 32]>, String> {
    use sha2::{Digest, Sha256};
    if specialist.specialist() {
        return serde_json::to_vec(&(profile, specialist))
            .map(|data| Some(Sha256::digest(data).into()))
            .map_err(|err| err.to_string());
    }
    profile
        .map(|profile| {
            serde_json::to_vec(profile)
                .map(|data| Sha256::digest(data).into())
                .map_err(|err| err.to_string())
        })
        .transpose()
}

/// Resolve the effective worker independently of the reviewer. A profile
/// must not change (or resolve a different definition) between setup and
/// admission. Only the controller's General worker needs no named row.
pub(super) fn implementer_identity(
    c: &crate::controller::Controller,
    card: &Card,
    profile: &crate::profiles::Profile,
    agent: Option<&crate::agents::AgentDefinition>,
    routes: &Value,
) -> Result<Identity, String> {
    use crate::agents::AgentScope;
    use sha2::{Digest, Sha256};
    let (live, profile_generation) = if profile.specialist() {
        let (profile, generation) = c
            .profiles
            .specialist_snapshot(&card.project_id, &card.owner_profile)?;
        (profile, Some(generation))
    } else {
        (
            c.active_profile(&card.project_id, &card.owner_profile)?,
            None,
        )
    };
    if live.archived
        || serde_json::to_value(&live).map_err(|e| e.to_string())?
            != serde_json::to_value(profile).map_err(|e| e.to_string())?
    {
        return Err("The implementer profile changed before admission.".into());
    }
    let (kind, name, scope, generation) = match agent {
        Some(agent) => {
            if profile.specialist()
                && (profile.config.agent.as_deref() != Some(agent.name.as_str())
                    || agent.name == c.agents.global()?.name
                    || c.profile_agent(profile)? != *agent)
            {
                return Err("The specialist no longer resolves to its named implementer.".into());
            }
            let resolved = c.agents.resolve(&agent.name, &card.project_id)?;
            let expected = if profile.specialist() {
                resolved.clone()
            } else {
                resolved.filter(|live| live == agent)
            };
            let stored = expected
                .as_ref()
                .map(|expected| c.agents.exact_named(&expected.name, &expected.scope))
                .transpose()?
                .flatten()
                .filter(|stored| expected.as_ref() == Some(&stored.definition));
            let Some(stored) = stored else {
                return Err("The named implementer definition is no longer available.".into());
            };
            if stored.definition.scope != agent.scope {
                return Err("The implementer agent scope changed before admission.".into());
            }
            (
                "named",
                agent.name.clone(),
                agent.scope.clone(),
                Some(stored.generation),
            )
        }
        None if !profile.specialist() => (
            "general",
            "worker".into(),
            AgentScope::Project(card.project_id.clone()),
            None,
        ),
        None => return Err("The specialist implementer has no named agent.".into()),
    };
    let override_ = c.overrides.get(&card.id).map_err(|e| e.to_string())?;
    let permission = if !c.permissions.saved(&name)?
        && (!profile.specialist() || profile.config.agent.is_none())
    {
        crate::tool_permissions::PermissionSet::new(crate::tool_permissions::ToolPermission::Allow)
    } else {
        c.permissions.get(&name)?
    };
    let mut inputs = json!({
        "kind": kind, "profile": live, "profile_generation": profile_generation,
        "scope": scope, "agent": agent, "generation": generation,
        "routes": routes, "override": override_,
        "permissions": permission, "ceilings": c.specialist_ceilings(profile, true)?,
    });
    inputs.sort_all_objects();
    let mut hash = Sha256::new();
    hash.update(b"entropy:implementation-binding:v1\0");
    hash.update(serde_json::to_vec(&inputs).map_err(|e| e.to_string())?);
    Ok(Identity {
        profile_id: profile.id.clone(),
        agent_name: name,
        scope,
        fingerprint: hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    })
}

// Model routes may check credential availability. Capture them outside the
// definition lock and use only non-secret identity fingerprints durably.
pub(super) fn implementer_routes(
    c: &crate::controller::Controller,
    card: &Card,
    profile: &crate::profiles::Profile,
    agent: Option<&crate::agents::AgentDefinition>,
    settings: &ProjectSettings,
    policy: &CardRunPolicy,
) -> Result<Value, String> {
    let override_ = c.overrides.get(&card.id).map_err(|e| e.to_string())?;
    let planner_target = override_
        .as_ref()
        .and_then(|row| row.planner_model.as_ref())
        .or_else(|| agent.and_then(|row| row.planner_model.as_ref()));
    let editor_target = override_
        .as_ref()
        .and_then(|row| row.editor_model.as_ref())
        .or_else(|| agent.and_then(|row| row.editor_model.as_ref()));
    let direct_target = profile
        .config
        .model
        .clone()
        .or_else(|| agent.and_then(crate::agents::AgentDefinition::explicit_default_model));
    let local_only = settings.local_only || policy.inference.is_some_and(|p| p.local_only);
    let offline = settings.offline || policy.offline || policy.inference.is_some_and(|p| p.offline);
    let phase_route = |target: &PhaseTarget| {
        c.phase_targets(&card.project_id, target, local_only)
            .map(|(provider, fallbacks)| {
                let fallback_configs: Vec<_> = fallbacks
                    .iter()
                    .map(|target| c.providers.get(&target.provider_id).ok().flatten())
                    .collect();
                (provider, fallbacks, fallback_configs)
            })
    };
    let routed_default = if policy.router_builder.is_some() {
        None
    } else {
        let name = agent.map_or("worker", |agent| agent.name.as_str());
        c.agent_provider(&card.project_id, &card.id, name)
    };
    let default_route = routed_default.map(|(provider, fallbacks)| {
        let fallback_configs: Vec<_> = fallbacks
            .iter()
            .map(|target| c.providers.get(&target.provider_id).ok().flatten())
            .collect();
        (provider, fallbacks, fallback_configs)
    });
    Ok(json!({
        "settings": settings,
        "planner": planner_target.and_then(phase_route),
        "editor": editor_target.and_then(phase_route),
        "direct": direct_target.as_ref().and_then(|target| {
            c.phase_targets(&card.project_id, target, local_only || offline)
                .map(|(provider, fallbacks)| {
                    let fallback_configs: Vec<_> = fallbacks.iter()
                        .map(|target| c.providers.get(&target.provider_id).ok().flatten())
                        .collect();
                    (provider, fallbacks, fallback_configs)
                })
        }),
        "default": default_route,
        "inference": format!("{:?}", policy.inference),
        "scripted_router": policy.router_builder.is_some(),
        "offline": offline, "network": policy.network,
    }))
}

pub(super) fn route_fingerprint(
    c: &crate::controller::Controller,
    provider: &crate::provider_config::ProviderConfig,
    fallbacks: &[ModelTarget],
) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let configs: Vec<_> = fallbacks
        .iter()
        .map(|target| c.providers.get(&target.provider_id))
        .collect::<Result<_, _>>()
        .map_err(|error| error.to_string())?;
    let mut value = json!((provider, fallbacks, configs));
    value.sort_all_objects();
    let mut hash = Sha256::new();
    hash.update(b"entropy:implementation-model-route:v1\0");
    hash.update(serde_json::to_vec(&value).map_err(|error| error.to_string())?);
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(super) fn check_autonomous_model_policy(
    board: &crate::board::Board,
    sessions: &crate::sessions::SessionRegistry,
    project: &str,
    card: &str,
    attempt: &str,
    session: &str,
    binding: &Pending,
) -> Result<(), String> {
    let changed = || "The autonomous implementation inputs changed before model I/O.".to_string();
    if !board
        .autonomous_attempt_matches(project, card, attempt, session, binding)
        .map_err(|error| error.to_string())?
        || sessions
            .get(session)
            .map_err(|error| error.to_string())?
            .is_none_or(|live| {
                live.status != SessionStatus::Running
                    || live.project != project
                    || live.card_id.as_deref() != Some(card)
                    || live.profile_id != binding.implementer.profile_id
                    || live.agent != binding.implementer.agent_name
                    || live.parent_id.is_some()
            })
    {
        return Err(changed());
    }
    Ok(())
}
