//! Ultra-plan mode (card t_91ba88ec), slice 2: the planning swarm
//! orchestrator.
//!
//! A draft is a thin fan-out over the slice-1 [`run_role`] primitive, never
//! the recipe engine: the four default roles run in three phases - the
//! builder drafts alone, the critic, acceptance writer, researcher and any
//! operator-defined extra roles review and extend that draft under the
//! per-launch concurrency cap, and the coordinating planner merges everything
//! into the deliverable (markdown, sections and steps). The cost ceiling is
//! the slice-1 card-spending limit on one backing run card that every role
//! session links to, so the ceiling covers the whole launch. An unpriced
//! role model warns in the provenance and never blocks the run. A revision
//! re-runs only the roles the recorded feedback names and merges into a new
//! plan revision.

use crate::agents::{AgentDefinition, AgentScope};
use crate::board::plans::{
    DraftCompletion, DraftOutcome, DraftRun, PlanArtifact, PlanRole, PlanState, PlanStep, Sections,
    SpendSnapshot,
};
use crate::controller::Controller;
use crate::plans::{
    run_role, spend_snapshot, DraftError, DraftRequest, Role, RoleOutcome, RunFailure,
};
use crate::spending::CardLimit;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// The four default roles. They are code, not stored configuration.
const BUILDER: &str = "builder";
const CRITIC: &str = "critic";
const ACCEPTANCE: &str = "acceptance";
const RESEARCHER: &str = "researcher";
const ROLE_NAMES: [&str; 4] = [BUILDER, CRITIC, ACCEPTANCE, RESEARCHER];

/// The coordinating planner that merges the swarm's outputs. It is not a
/// role choice: every draft ends with it (or fails without it).
const PLANNER_NAME: &str = "planner";

/// The read-only tool ceiling for the critic and researcher roles.
const READ_ONLY_TOOLS: [&str; 3] = ["read", "glob", "grep"];

/// Fragment sizes, matching the recipe runtime's handoff limits: one role
/// output is clipped at 8 KiB in a merge prompt, and one role's view of the
/// builder's draft is clipped at 24 KiB.
const ROLE_OUTPUT_BYTES: usize = 8 * 1024;
const MERGE_INPUT_BYTES: usize = 24 * 1024;

const BUILDER_SYSTEM_PROMPT: &str = "\
You are the builder of a planning swarm in Entropy's ultra-plan mode. One
role drafts the plan document for the operator's request.

Write a single Markdown plan document that covers the goal, the approach,
the work steps, the risks, and an \"Acceptance criteria\" section of
checkable statements. Start with one level-1 heading that names the plan.
Your draft is work material: other swarm roles critique it and the
coordinating planner merges it into the deliverable. Make it complete and
honest.

Reply with the Markdown draft only: no questions, no commentary outside
the draft, and no claim of work that was not done. You have no tools.";

const CRITIC_SYSTEM_PROMPT: &str = "\
You are the critic of a planning swarm in Entropy's ultra-plan mode. You
receive the operator's request and the builder's draft of the plan.

Critique the draft: find the weaknesses, the errors, the risky or missing
considerations, and any claim the draft does not support. Be specific: name
the part of the draft you mean and what should change. You may use read-only
tools (read, glob, grep) to check the draft against the project checkout.

Reply with your critique only: Markdown data for the coordinating planner,
no commentary outside the critique.";

const ACCEPTANCE_SYSTEM_PROMPT: &str = "\
You are the acceptance writer of a planning swarm in Entropy's ultra-plan
mode. You receive the operator's request and the builder's draft of the plan.

Write the acceptance requirements: checkable statements that the finished
plan must satisfy. Every requirement must be objectively testable by the
operator; no vague statements.

Reply with the requirements only, one per line: data for the coordinating
planner, no commentary outside the list. You have no tools.";

const RESEARCHER_SYSTEM_PROMPT: &str = "\
You are the researcher of a planning swarm in Entropy's ultra-plan mode. You
receive the operator's request and the builder's draft of the plan.

Gather the references relevant to the plan: prior art, standards,
documentation, and pointers you find in the project checkout or that you
know to exist. You may use read-only tools (read, glob, grep).

Reply with the references only, one per entry: data for the coordinating
planner, no commentary outside the list.";

const PLANNER_SYSTEM_PROMPT: &str = "\
You are the coordinating planner of a planning swarm in Entropy's
ultra-plan mode. You receive the operator's request, the builder's draft,
and the other roles' outputs. Merge them into one final plan for the
operator to review.

Reply with a single JSON object and nothing else - no Markdown fences and
no commentary:

{\"markdown\": string, \"research_refs\": [string], \"stats\": [string], \
\"acceptance_criteria\": [string], \"steps\": [{\"id\": string, \"title\": \
string, \"description\": string, \"deps\": [string]}]}

- markdown: the complete final plan in Markdown, starting with one level-1 \
heading that names the plan. It must stand on its own for the operator.
- research_refs: the researcher's references, one per entry.
- stats: notable statistics or measurements from the swarm's outputs, only \
where the swarm produced them.
- acceptance_criteria: the acceptance writer's checkable requirements, one \
per entry.
- steps: the plan's work steps. Every step has a unique id, a title, a \
description, and deps: the ids of steps that must finish before it.

Keep the builder's draft as the backbone and fold in the critique, the
acceptance requirements, and the research references. Do not invent work
the swarm did not do. You have no tools.";

/// The per-launch concurrency gate: at most `limit` role runs in flight. A
/// hand-rolled counting gate keeps the cap independent of the provider
/// concurrency machinery, which bounds providers, not role runs.
struct RoleGate {
    limit: usize,
    in_use: AtomicUsize,
    cv: Condvar,
    mutex: Mutex<()>,
}

impl RoleGate {
    /// A zero limit would deadlock every role run (none could ever start,
    /// since `0 >= 0` holds forever), so the gate always admits at least one.
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit: limit.max(1),
            in_use: AtomicUsize::new(0),
            cv: Condvar::new(),
            mutex: Mutex::new(()),
        })
    }

    /// Block until a role slot is free and hold it until the returned permit
    /// drops.
    fn acquire(self: &Arc<Self>) -> RolePermit {
        let mut guard = self.mutex.lock().unwrap_or_else(|err| err.into_inner());
        while self.in_use.load(Ordering::SeqCst) >= self.limit {
            guard = self.cv.wait(guard).unwrap_or_else(|err| err.into_inner());
        }
        self.in_use.fetch_add(1, Ordering::SeqCst);
        RolePermit {
            gate: Arc::clone(self),
        }
    }
}

/// A held role slot. Dropping it releases the slot for the next role.
struct RolePermit {
    gate: Arc<RoleGate>,
}

impl Drop for RolePermit {
    fn drop(&mut self) {
        // The decrement must happen under the gate mutex, ordered against a
        // waiter's predicate check: a release landing between the check and
        // the wait would otherwise be a lost wakeup, and the waiter would
        // hang forever with the whole launch.
        let _guard = self
            .gate
            .mutex
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        self.gate.in_use.fetch_sub(1, Ordering::SeqCst);
        self.gate.cv.notify_one();
    }
}

/// One role the orchestrator runs: a label for provenance and revision naming,
/// the agent identity that executes it (its tool ceiling is the identity's
/// tool allowlist), and the task the role performs in the user prompt.
struct SwarmRole {
    label: String,
    agent: AgentDefinition,
    task: String,
    /// True when `agent` is a stored identity from the agents registry (an
    /// operator extra role). A stored identity runs under its stored
    /// permission policy, like any other run of that agent; the synthetic
    /// built-in roles are not stored and keep the allowlist ceiling alone.
    registered: bool,
}

/// The evidence of one role run: the recorded run, its spend, and the
/// completed output when there is one.
struct RoleEvidence {
    run: DraftRun,
    spend: SpendSnapshot,
    output: Option<String>,
}

fn builtin_agent(name: &str, system_prompt: &str, tools: &[&str]) -> AgentDefinition {
    AgentDefinition {
        name: name.into(),
        soul_md: String::new(),
        system_prompt: system_prompt.into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: tools.iter().map(|tool| (*tool).to_string()).collect(),
        scope: AgentScope::Global,
    }
}

fn builtin_role(name: &str) -> SwarmRole {
    match name {
        BUILDER => SwarmRole {
            label: BUILDER.into(),
            agent: builtin_agent(BUILDER, BUILDER_SYSTEM_PROMPT, &[]),
            task: "Draft the plan now.".into(),
            registered: false,
        },
        CRITIC => SwarmRole {
            label: CRITIC.into(),
            agent: builtin_agent(CRITIC, CRITIC_SYSTEM_PROMPT, &READ_ONLY_TOOLS),
            task: "Critique the builder's draft now.".into(),
            registered: false,
        },
        ACCEPTANCE => SwarmRole {
            label: ACCEPTANCE.into(),
            agent: builtin_agent(ACCEPTANCE, ACCEPTANCE_SYSTEM_PROMPT, &[]),
            task: "Write the acceptance requirements for this plan now.".into(),
            registered: false,
        },
        RESEARCHER => SwarmRole {
            label: RESEARCHER.into(),
            agent: builtin_agent(RESEARCHER, RESEARCHER_SYSTEM_PROMPT, &READ_ONLY_TOOLS),
            task: "Gather the references for this plan now.".into(),
            registered: false,
        },
        _ => unreachable!("builtin role {name}"),
    }
}

/// An extra role runs as its stored agent identity; the operator's prompt is
/// the task. The agent must resolve in the plan's project.
fn extra_role(
    c: &Controller,
    plan: &PlanArtifact,
    name: &str,
    prompt: &str,
    agent: &str,
) -> Result<SwarmRole, DraftError> {
    let identity = c
        .agents
        .resolve(agent, &plan.project_id)
        .map_err(DraftError::Invalid)?
        .ok_or_else(|| {
            DraftError::Invalid(format!(
                "The role '{name}' names the agent '{agent}', which is not available in this project."
            ))
        })?;
    Ok(SwarmRole {
        label: name.into(),
        agent: identity,
        task: prompt.into(),
        registered: true,
    })
}

/// The roles to re-run for a revision, in feedback order: the built-in names
/// from code and the recorded extras from the stored roster.
fn named_revision_roles(
    c: &Controller,
    plan: &PlanArtifact,
    names: &[String],
) -> Result<Vec<SwarmRole>, DraftError> {
    names
        .iter()
        .map(|name| {
            if ROLE_NAMES.contains(&name.as_str()) {
                Ok(builtin_role(name))
            } else {
                let extra = plan
                    .roles
                    .iter()
                    .find(|role| role.name == *name)
                    .ok_or_else(|| {
                        DraftError::Invalid(format!("The role '{name}' was not run for this plan."))
                    })?;
                extra_role(c, plan, &extra.name, &extra.prompt, &extra.agent)
            }
        })
        .collect()
}

/// Whole-word, case-insensitive search: the feedback must name a role, not
/// contain its letters by accident. Matching advances on character
/// boundaries, so a role name with multibyte characters never slices
/// mid-codepoint.
fn names_role(rationale_lower: &str, role_lower: &str) -> bool {
    let bytes = rationale_lower.as_bytes();
    let needle = role_lower.as_bytes();
    let mut start = 0;
    while start < rationale_lower.len() {
        let Some(hit) = rationale_lower[start..].find(role_lower) else {
            break;
        };
        let offset = start + hit;
        let before = offset > 0 && bytes[offset - 1].is_ascii_alphanumeric();
        let end = offset + needle.len();
        let after = end < bytes.len() && bytes[end].is_ascii_alphanumeric();
        if !before && !after {
            return true;
        }
        // Advance past the first character of the rejected match: a byte
        // offset + 1 can land inside a multibyte character.
        start = rationale_lower[offset..]
            .char_indices()
            .nth(1)
            .map_or(rationale_lower.len(), |(next, _)| offset + next);
    }
    false
}

/// The role names a revision may name: the built-in roles from code and the
/// plan's recorded extra roles. The review decision and the draft entry
/// validate the feedback against this one list.
pub(crate) fn known_revision_roles(plan: &PlanArtifact) -> Vec<String> {
    ROLE_NAMES
        .iter()
        .copied()
        .chain(plan.roles.iter().map(|role| role.name.as_str()))
        .map(str::to_owned)
        .collect()
}

pub(crate) fn named_roles(rationale: &str, available: &[String]) -> Vec<String> {
    let lowered = rationale.to_lowercase();
    available
        .iter()
        .filter(|name| names_role(&lowered, &name.to_lowercase()))
        .cloned()
        .collect()
}

/// The error of the first run that did not complete, for the honest 409.
fn first_failure(evidence: &[RoleEvidence]) -> Option<String> {
    evidence.iter().find_map(|item| item.run.error.clone())
}

fn clip(text: &str, bytes: usize) -> String {
    let safe = crate::traces::TraceStore::redact(text);
    let kept = crate::types::excerpt(&safe, bytes);
    if kept.len() < safe.len() {
        format!("{kept}\n[truncated]")
    } else {
        safe
    }
}

fn builder_prompt(plan: &PlanArtifact) -> String {
    format!(
        "The operator's request:\n{}\n\nDraft the plan now.",
        plan.source_prompt
    )
}

fn fanout_prompt(plan: &PlanArtifact, draft: &str, task: &str) -> String {
    format!(
        "You are working in a planning swarm on the plan \"{}\".\n\n\
         The operator's request:\n{}\n\n\
         The builder's draft so far:\n{}\n\n\
         {}\n\n\
         Your reply is data for the coordinating planner, not for the \
         operator: no commentary outside your output.",
        plan.title,
        plan.source_prompt,
        clip(draft, MERGE_INPUT_BYTES),
        task
    )
}

fn revision_role_prompt(plan: &PlanArtifact, current: &str, feedback: &str, task: &str) -> String {
    format!(
        "You are working in a planning swarm on the plan \"{}\".\n\n\
         The operator's request:\n{}\n\n\
         The current plan draft:\n{}\n\n\
         The operator requested a revision. Their feedback, which you must \
         address:\n{}\n\n\
         {}\n\n\
         Your reply is data for the coordinating planner, not for the \
         operator: no commentary outside your output.",
        plan.title,
        plan.source_prompt,
        clip(current, MERGE_INPUT_BYTES),
        feedback,
        task
    )
}

fn role_outputs_block(outputs: &[(&str, &str)]) -> String {
    let mut block = String::new();
    for (label, output) in outputs {
        block.push_str(&format!(
            "\n== {label} ==\n{}\n",
            clip(output, ROLE_OUTPUT_BYTES)
        ));
    }
    block
}

fn merge_prompt(plan: &PlanArtifact, draft: &str, outputs: &[(&str, &str)]) -> String {
    format!(
        "Merge the planning swarm's work into the final plan for the plan \
         \"{}\".\n\n\
         The operator's request:\n{}\n\n\
         The builder's draft:\n{}\n\n\
         The swarm's role outputs:\n{}
         Produce the final plan JSON now.",
        plan.title,
        plan.source_prompt,
        clip(draft, MERGE_INPUT_BYTES),
        role_outputs_block(outputs)
    )
}

/// The current plan's structured content as planner data: the references,
/// statistics, acceptance criteria and steps - with their ids and deps -
/// that a revision merge must carry into the new revision unless the
/// feedback names a change. Without it, an acceptance-only revision could
/// drop a reference, a step id or a dependency that lives only in these
/// fields.
///
/// The two halves carry separate budgets. The prose sections clip at the
/// ordinary merge budget; the steps are delivered in full whatever the
/// sections weigh, so a plan with large references can never push the step
/// graph out of the planner's view. The steps are still redacted like any
/// other prompt data; only the size limit is dropped.
fn structured_plan_block(plan: &PlanArtifact) -> String {
    format!(
        "{}{}",
        clip(&structured_sections_block(plan), MERGE_INPUT_BYTES),
        crate::traces::TraceStore::redact(&structured_steps_block(plan))
    )
}

/// The prose half of the structured plan: the references, statistics and
/// acceptance criteria, one entry per line.
fn structured_sections_block(plan: &PlanArtifact) -> String {
    let list = |items: &[String]| {
        if items.is_empty() {
            "- (none)\n".to_owned()
        } else {
            items
                .iter()
                .map(|item| format!("- {item}\n"))
                .collect::<String>()
        }
    };
    let mut block = String::new();
    block.push_str("Research references:\n");
    block.push_str(&list(&plan.sections.research_refs));
    block.push_str("Statistics:\n");
    block.push_str(&list(&plan.sections.stats));
    block.push_str("Acceptance criteria:\n");
    block.push_str(&list(&plan.sections.acceptance_criteria));
    block
}

/// The step half of the structured plan: every step with its id, title,
/// description and deps. This is the part a revision must never lose.
fn structured_steps_block(plan: &PlanArtifact) -> String {
    let mut block = String::new();
    block.push_str("Steps:\n");
    if plan.steps.is_empty() {
        block.push_str("- (none)\n");
    }
    for step in &plan.steps {
        let deps = if step.deps.is_empty() {
            "(none)".to_owned()
        } else {
            step.deps.join(", ")
        };
        block.push_str(&format!(
            "- id: {}\n  title: {}\n  description: {}\n  deps: {}\n",
            step.id, step.title, step.description, deps
        ));
    }
    block
}

fn revision_merge_prompt(
    plan: &PlanArtifact,
    current: &str,
    feedback: &str,
    outputs: &[(&str, &str)],
) -> String {
    format!(
        "Produce a new revision of the plan for the plan \"{}\".\n\n\
         The operator's request:\n{}\n\n\
         The current plan:\n{}\n\n\
         The current plan's structured content:\n{}\n\
         The operator requested a revision. Their feedback:\n{}\n\n\
         Revise only what the feedback names; keep the rest of the plan \
         intact. The structured content above carries the plan's step ids, \
         step dependencies and references: the new revision must keep them \
         unless the feedback asks you to change them.\n\n\
         Re-run role outputs:\n{}
         Produce the final plan JSON for the new revision.",
        plan.title,
        plan.source_prompt,
        clip(current, MERGE_INPUT_BYTES),
        structured_plan_block(plan),
        feedback,
        role_outputs_block(outputs)
    )
}

/// The merged deliverable the coordinating planner must return.
struct MergedPlan {
    markdown: String,
    sections: Sections,
    steps: Vec<PlanStep>,
}

fn string_array(value: &serde_json::Value, key: &str) -> Result<Vec<String>, String> {
    match value.get(key).filter(|item| !item.is_null()) {
        None => Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("The plan JSON field {key} must hold strings."))
            })
            .collect(),
        Some(_) => Err(format!("The plan JSON field {key} must be an array.")),
    }
}

/// The merge contract: one JSON object, one enclosing code fence tolerated;
/// malformed output is a failed draft rather than a silent partial.
fn parse_merge_output(text: &str) -> Result<MergedPlan, String> {
    let trimmed = text.trim();
    let json_text = match trimmed.strip_prefix("```") {
        Some(rest) => {
            let body = rest.split_once('\n').map_or(rest, |(_, body)| body).trim();
            body.strip_suffix("```").unwrap_or(body).trim()
        }
        None => trimmed,
    };
    let value: serde_json::Value = serde_json::from_str(json_text).map_err(|_| {
        "The coordinating planner did not return the plan JSON contract.".to_owned()
    })?;
    let markdown = value
        .get("markdown")
        .and_then(serde_json::Value::as_str)
        .filter(|markdown| !markdown.trim().is_empty())
        .ok_or("The plan JSON must carry a non-empty markdown document.")?
        .to_owned();
    let sections = Sections {
        research_refs: string_array(&value, "research_refs")?,
        stats: string_array(&value, "stats")?,
        acceptance_criteria: string_array(&value, "acceptance_criteria")?,
    };
    let mut steps = Vec::new();
    match value.get("steps").filter(|item| !item.is_null()) {
        None => {}
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                let step = item
                    .as_object()
                    .ok_or("Every plan step must be an object.")?;
                let field = |key: &str| {
                    step.get(key)
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| format!("Every plan step needs a {key}."))
                };
                let deps = match step.get("deps").filter(|deps| !deps.is_null()) {
                    None => Vec::new(),
                    Some(serde_json::Value::Array(items)) => items
                        .iter()
                        .map(|item| {
                            item.as_str()
                                .map(str::to_owned)
                                .ok_or_else(|| "Step dependencies must be step ids.".to_owned())
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                    Some(_) => return Err("Step deps must be an array.".to_owned()),
                };
                steps.push(PlanStep {
                    id: field("id")?,
                    title: field("title")?,
                    description: field("description")?,
                    deps,
                });
            }
        }
        Some(_) => return Err("The plan JSON field steps must be an array.".to_owned()),
    }
    let mut seen = std::collections::BTreeSet::new();
    for step in &steps {
        if step.id.is_empty() || !seen.insert(step.id.clone()) {
            return Err("Plan step ids must be unique and non-empty.".to_owned());
        }
    }
    for step in &steps {
        for dep in &step.deps {
            if !seen.contains(dep) {
                return Err(format!(
                    "Plan step '{}' depends on unknown step '{}'.",
                    step.id, dep
                ));
            }
        }
    }
    Ok(MergedPlan {
        markdown,
        sections,
        steps,
    })
}

/// The outcome of a merge run: the merged plan on success, or the honest
/// failure reason. A merge that completed without output is a failure too.
fn merge_outcome(reason: Option<String>, text: Option<String>) -> Result<MergedPlan, String> {
    match reason {
        Some(reason) => Err(reason),
        None => match text {
            Some(text) => parse_merge_output(&text),
            None => Err("The coordinating planner returned no output.".to_owned()),
        },
    }
}

/// A run that never reached a model: the evidence names the role and why it
/// did not run.
fn skipped_run(card: &crate::board::Card, role: &SwarmRole, reason: String) -> RoleEvidence {
    RoleEvidence {
        run: DraftRun {
            card: card.id.clone(),
            session: String::new(),
            model: "unresolved".into(),
            role: Some(role.label.clone()),
            outcome: DraftOutcome::Failed,
            error: Some(reason),
            warning: None,
            at: chrono::Utc::now(),
        },
        spend: SpendSnapshot::default(),
        output: None,
    }
}

/// Run one role: prepare its session, run it under the slice-1 machinery,
/// and record its spend. An unpriced model warns but never blocks.
fn run_role_evidence(
    c: &Controller,
    plan: &PlanArtifact,
    card: &crate::board::Card,
    settings: &crate::sandbox::ProjectSettings,
    role: &SwarmRole,
    prompt: String,
) -> RoleEvidence {
    let session = match c.sessions.create(
        &role.agent.name,
        &plan.project_id,
        &format!("Plan draft ({}): {}", role.label, plan.title),
    ) {
        Ok(session) => session,
        Err(err) => {
            return RoleEvidence {
                run: DraftRun {
                    card: card.id.clone(),
                    session: String::new(),
                    model: "unresolved".into(),
                    role: Some(role.label.clone()),
                    outcome: DraftOutcome::Failed,
                    error: Some(err.to_string()),
                    warning: None,
                    at: chrono::Utc::now(),
                },
                spend: SpendSnapshot::default(),
                output: None,
            }
        }
    };
    if let Err(err) = c.sessions.link_card(&card.id, &session.id) {
        return RoleEvidence {
            run: DraftRun {
                card: card.id.clone(),
                session: session.id.clone(),
                model: "unresolved".into(),
                role: Some(role.label.clone()),
                outcome: DraftOutcome::Failed,
                error: Some(err.to_string()),
                warning: None,
                at: chrono::Utc::now(),
            },
            spend: SpendSnapshot::default(),
            output: None,
        };
    }
    let result = run_role(
        c,
        plan,
        card,
        &session.id,
        &Role {
            agent: role.agent.clone(),
            prompt,
            registered: role.registered,
        },
        settings,
    );
    let spend = spend_snapshot(c, &plan.project_id, &session.id);
    let model_label = match &result.model {
        Some((name, model)) => format!("{name}:{model}"),
        None => "unresolved".into(),
    };
    let (outcome, error, output) = match result.outcome {
        RoleOutcome::Completed(text) => (DraftOutcome::Completed, None, Some(text)),
        RoleOutcome::Failed(RunFailure::StoppedAtCostCeiling(reason)) => {
            (DraftOutcome::StoppedAtCostCeiling, Some(reason), None)
        }
        RoleOutcome::Failed(RunFailure::Failed(message)) => {
            (DraftOutcome::Failed, Some(message), None)
        }
    };
    let warning = (spend.unpriced_calls > 0).then(|| {
        format!(
            "The {} role ran on a model without a price on record ({}); its \
             usage is tracked, but it does not count toward the run's dollar \
             ceiling.",
            role.label, model_label
        )
    });
    RoleEvidence {
        run: DraftRun {
            card: card.id.clone(),
            session: session.id.clone(),
            model: model_label,
            role: Some(role.label.clone()),
            outcome,
            error,
            warning,
            at: chrono::Utc::now(),
        },
        spend,
        output,
    }
}

fn add_spend(total: &mut SpendSnapshot, spend: SpendSnapshot) {
    total.known_usd = (total.known_usd + spend.known_usd).min(f64::MAX);
    total.priced_calls += spend.priced_calls;
    total.unpriced_calls += spend.unpriced_calls;
}

/// Record a failed launch: the run evidence stays durable, and the failure
/// reason is reported honestly. A revision launch returns the plan to
/// `revision_requested` so a retry resumes the revision instead of
/// launching a full swarm.
fn record_failed(
    c: &Controller,
    plan_id: &str,
    conflict: impl Fn(crate::board::BoardError) -> DraftError,
    evidence: &[RoleEvidence],
    spend: SpendSnapshot,
    reason: String,
    revision: bool,
) -> Result<PlanArtifact, DraftError> {
    let runs: Vec<DraftRun> = evidence.iter().map(|item| item.run.clone()).collect();
    c.board
        .fail_plan_draft(plan_id, runs, spend, revision)
        .map_err(conflict)?;
    Err(DraftError::Conflict(reason))
}

fn record_completed(
    c: &Controller,
    plan_id: &str,
    conflict: impl Fn(crate::board::BoardError) -> DraftError,
    evidence: &[RoleEvidence],
    spend: SpendSnapshot,
    merged: MergedPlan,
) -> Result<PlanArtifact, DraftError> {
    let runs: Vec<DraftRun> = evidence.iter().map(|item| item.run.clone()).collect();
    c.board
        .complete_plan_draft(
            plan_id,
            DraftCompletion {
                markdown: merged.markdown,
                sections: merged.sections,
                steps: merged.steps,
                runs,
                spend,
            },
        )
        .map_err(conflict)
}

/// Draft one plan artifact with the planning swarm. The state machine lives
/// in the board store: this records the intent before the first model call,
/// then writes the merged outcome (or the failures) as durable evidence.
pub(crate) fn draft(
    c: &Controller,
    plan_id: &str,
    request: &DraftRequest,
) -> Result<PlanArtifact, DraftError> {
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

    // Resolve the roster before any intent is recorded: an unknown extra role
    // agent fails the request without touching the plan.
    let extras: Result<Vec<SwarmRole>, DraftError> = request
        .roles
        .iter()
        .map(|extra| extra_role(c, &plan, &extra.name, &extra.prompt, &extra.agent))
        .collect();
    let extras = extras?;

    let revision = plan.state == PlanState::RevisionRequested;
    let feedback = if revision {
        plan.review
            .as_ref()
            .and_then(|review| review.rationale.clone())
    } else {
        None
    };
    let named: Vec<SwarmRole> = if revision {
        let rationale = feedback.clone().unwrap_or_default();
        let available = known_revision_roles(&plan);
        let names = named_roles(&rationale, &available);
        if names.is_empty() {
            return Err(DraftError::Invalid(format!(
                "The revision feedback names no swarm role. Name the roles \
                 to re-run: {}.",
                available.join(", ")
            )));
        }
        named_revision_roles(c, &plan, &names)?
    } else {
        Vec::new()
    };

    // Reject an undraftable plan state before any setup. begin_plan_draft
    // enforces this in its transaction too, but checking here first means an
    // ineligible draft (for example on an already-approved plan) never leaves
    // an orphan backing card behind on each rejected retry.
    if !matches!(
        plan.state,
        PlanState::Drafting | PlanState::RevisionRequested | PlanState::Rejected
    ) {
        return Err(DraftError::Conflict(
            "This plan is not waiting for a draft.".into(),
        ));
    }

    // One backing card per launch: every role session links to it, so the
    // slice-1 card-spending ceiling covers the whole swarm. Setup runs
    // before the intent is committed: a transient failure here returns the
    // error with the plan untouched, so a revision retry still finds the
    // plan in revision_requested and resumes the revision, instead of a
    // Drafting plan a retry would run as a full swarm.
    let card = match c.board.create_card(
        &plan.project_id,
        &format!("Draft plan: {}", plan.title),
        &format!("Planning swarm draft for plan artifact {}.", plan.id),
        0,
        &[],
    ) {
        Ok(card) => card,
        Err(err) => return Err(conflict(err)),
    };
    // The per-run ceiling is a launch-time choice: the request may carry it;
    // otherwise the plan's stored ceiling applies.
    let ceiling = request.cost_ceiling_usd.or(plan.cost_ceiling_usd);
    if let Some(ceiling) = ceiling {
        if let Err(err) = c.board.save_card_spending(
            &card.id,
            &CardLimit {
                limit_usd: Some(ceiling),
            },
        ) {
            return Err(conflict(err));
        }
    }

    // Persist the intent before the first model call. A full draft records
    // the extra-role roster it was launched with; a revision reuses the
    // recorded one.
    let roster: Vec<PlanRole> = request
        .roles
        .iter()
        .map(|extra| PlanRole {
            name: extra.name.clone(),
            prompt: extra.prompt.clone(),
            agent: extra.agent.clone(),
        })
        .collect();
    let plan = c
        .board
        .begin_plan_draft(plan_id, if revision { None } else { Some(&roster) })
        .map_err(conflict)?;

    let mut evidence: Vec<RoleEvidence> = Vec::new();
    let mut spend = SpendSnapshot::default();
    let planner = SwarmRole {
        label: PLANNER_NAME.into(),
        agent: builtin_agent(PLANNER_NAME, PLANNER_SYSTEM_PROMPT, &[]),
        task: String::new(),
        registered: false,
    };

    if revision {
        // Re-run only the roles the feedback names, then merge the new role
        // outputs into a new revision of the recorded plan.
        let rationale = feedback.clone().unwrap_or_default();
        let mut outputs: Vec<(String, String)> = Vec::new();
        for role in &named {
            let item = run_role_evidence(
                c,
                &plan,
                &card,
                &settings,
                role,
                revision_role_prompt(&plan, &plan.markdown, &rationale, &role.task),
            );
            add_spend(&mut spend, item.spend);
            let reason = item.run.error.clone();
            let output = item.output.clone();
            evidence.push(item);
            if let Some(reason) = reason {
                return record_failed(c, plan_id, conflict, &evidence, spend, reason, revision);
            }
            outputs.push((role.label.clone(), output.unwrap_or_default()));
        }
        let merge_inputs: Vec<(&str, &str)> = outputs
            .iter()
            .map(|(label, text)| (label.as_str(), text.as_str()))
            .collect();
        let merge = run_role_evidence(
            c,
            &plan,
            &card,
            &settings,
            &planner,
            revision_merge_prompt(&plan, &plan.markdown, &rationale, &merge_inputs),
        );
        add_spend(&mut spend, merge.spend);
        let reason = merge.run.error.clone();
        let text = merge.output.clone();
        evidence.push(merge);
        // A revision must never drop the stored step graph by accident:
        // the merge prompt carries the steps in full, so an empty or
        // missing step list in the response is a contract failure, not a
        // plan with no steps. Refuse it - the same recovery as any failed
        // revision returns the plan to revision_requested with the
        // feedback and roster intact, so the operator can retry.
        return match merge_outcome(reason, text) {
            Ok(merged) if merged.steps.is_empty() && !plan.steps.is_empty() => record_failed(
                c,
                plan_id,
                conflict,
                &evidence,
                spend,
                format!(
                    "The revision merge returned no steps while the plan \
                         has {} step(s); the stored step graph was not \
                         replaced. Repeat the revision with feedback that \
                         keeps the steps or names the change.",
                    plan.steps.len()
                ),
                revision,
            ),
            Ok(merged) => record_completed(c, plan_id, conflict, &evidence, spend, merged),
            Err(err) => record_failed(c, plan_id, conflict, &evidence, spend, err, revision),
        };
    }

    // Phase 1: the builder drafts alone.
    let builder = builtin_role(BUILDER);
    let builder_evidence =
        run_role_evidence(c, &plan, &card, &settings, &builder, builder_prompt(&plan));
    add_spend(&mut spend, builder_evidence.spend);
    let draft_text = match &builder_evidence.output {
        Some(text) => text.clone(),
        None => {
            evidence.push(builder_evidence);
            let reason = first_failure(&evidence)
                .unwrap_or_else(|| "The builder role did not complete.".into());
            return record_failed(c, plan_id, conflict, &evidence, spend, reason, revision);
        }
    };
    evidence.push(builder_evidence);

    // Phase 2: the fan-out roles run under the per-launch concurrency cap.
    // A failed role stops the launch: queued roles are recorded as not run.
    let fanout: Vec<SwarmRole> = ROLE_NAMES[1..]
        .iter()
        .map(|name| builtin_role(name))
        .chain(extras.into_iter())
        .collect();
    let gate = RoleGate::new(request.swarm_size);
    let aborted = Arc::new(AtomicBool::new(false));
    // The workers borrow the launch context; the references are what the move
    // closures capture (a reference is Copy, an owned value would move).
    let (plan_ref, card_ref, settings_ref, draft_ref) = (&plan, &card, &settings, &draft_text);
    let fanout_results: Vec<RoleEvidence> = std::thread::scope(|threads| {
        let handles: Vec<_> = fanout
            .iter()
            .map(|role| {
                let gate = Arc::clone(&gate);
                let aborted = Arc::clone(&aborted);
                threads.spawn(move || {
                    // At most `swarm_size` role runs are in flight at once.
                    let _permit = gate.acquire();
                    if aborted.load(Ordering::SeqCst) {
                        return skipped_run(
                            card_ref,
                            role,
                            "The swarm stopped after an earlier role failed; \
                             this role did not run."
                                .to_owned(),
                        );
                    }
                    let item = run_role_evidence(
                        c,
                        plan_ref,
                        card_ref,
                        settings_ref,
                        role,
                        fanout_prompt(plan_ref, draft_ref, &role.task),
                    );
                    if item.run.error.is_some() {
                        aborted.store(true, Ordering::SeqCst);
                    }
                    item
                })
            })
            .collect();
        handles
            .into_iter()
            .zip(&fanout)
            .map(|(handle, role)| {
                handle.join().unwrap_or_else(|_| {
                    skipped_run(
                        card_ref,
                        role,
                        "The swarm worker stopped unexpectedly.".to_owned(),
                    )
                })
            })
            .collect()
    });
    let mut fanout_failed: Option<String> = None;
    for item in fanout_results {
        add_spend(&mut spend, item.spend);
        if fanout_failed.is_none() {
            if let Some(reason) = &item.run.error {
                fanout_failed = Some(reason.clone());
            }
        }
        evidence.push(item);
    }
    if let Some(reason) = fanout_failed {
        return record_failed(c, plan_id, conflict, &evidence, spend, reason, revision);
    }

    // Phase 3: the coordinating planner merges every role output.
    let mut outputs: Vec<(String, String)> = Vec::new();
    for (index, item) in evidence.iter().enumerate().skip(1) {
        if let Some(text) = &item.output {
            outputs.push((fanout[index - 1].label.clone(), text.clone()));
        }
    }
    let merge_inputs: Vec<(&str, &str)> = outputs
        .iter()
        .map(|(label, text)| (label.as_str(), text.as_str()))
        .collect();
    let merge = run_role_evidence(
        c,
        &plan,
        &card,
        &settings,
        &planner,
        merge_prompt(&plan, &draft_text, &merge_inputs),
    );
    add_spend(&mut spend, merge.spend);
    let reason = merge.run.error.clone();
    let text = merge.output.clone();
    evidence.push(merge);
    match merge_outcome(reason, text) {
        Ok(merged) => record_completed(c, plan_id, conflict, &evidence, spend, merged),
        Err(err) => record_failed(c, plan_id, conflict, &evidence, spend, err, revision),
    }
}
