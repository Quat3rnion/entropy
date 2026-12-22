//! Exact, guarded changes to stored named agent definitions.

use crate::agents::{encode_named_edit, AgentDefinition, AgentScope, StoredAgentDefinition};
use crate::board::{Card, CardStatus};
use crate::controller::Controller;
use crate::interactions::{Filter, State};
use crate::model_routing::PhaseTarget;
use crate::scheduler::{Schedule, ScheduleTarget};
use crate::sessions::{Session, SessionStatus};

#[derive(Default)]
pub(crate) struct AgentDefinitionPatch {
    pub(crate) system_prompt: Option<String>,
    pub(crate) soul_md: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) planner_model: Option<Option<PhaseTarget>>,
    pub(crate) editor_model: Option<Option<PhaseTarget>>,
}

#[derive(Debug)]
pub(crate) struct PreparedAgentDefinitionChange {
    expected: StoredAgentDefinition,
    next: Option<AgentDefinition>,
    changed_model: bool,
}

impl PreparedAgentDefinitionChange {
    pub(crate) fn revision(&self) -> &str {
        &self.expected.generation
    }

    pub(crate) fn expected(&self) -> &AgentDefinition {
        &self.expected.definition
    }

    pub(crate) fn next(&self) -> Option<&AgentDefinition> {
        self.next.as_ref()
    }
}

impl Controller {
    pub(crate) fn stored_agent_for_change(
        &self,
        name: &str,
        scope: &AgentScope,
    ) -> Result<StoredAgentDefinition, String> {
        if let AgentScope::Project(project) = scope {
            self.board.project(project).map_err(error)?;
        }
        self.agents
            .exact_named(name, scope)?
            .ok_or_else(|| "No named agent is stored in this exact scope.".into())
    }

    pub(crate) fn prepare_agent_definition_update(
        &self,
        name: &str,
        scope: &AgentScope,
        patch: AgentDefinitionPatch,
    ) -> Result<PreparedAgentDefinitionChange, String> {
        let expected = self.stored_agent_for_change(name, scope)?;
        let mut next = expected.definition.clone();
        if let Some(prompt) = patch.system_prompt {
            next.system_prompt = prompt;
        }
        if let Some(soul) = patch.soul_md {
            next.soul_md = soul;
        }
        if let Some(model) = patch.model.filter(|model| model != &next.model) {
            next.model = self.resolve_agent_model(&model)?;
        }
        if let Some(planner) = patch.planner_model {
            next.planner_model = planner;
        }
        if let Some(editor) = patch.editor_model {
            next.editor_model = editor;
        }
        if next == expected.definition {
            return Err("The agent edit does not change the stored definition.".into());
        }
        let changed_model = next.model != expected.definition.model;
        self.validate_definition_edit(&next, changed_model)?;
        Ok(PreparedAgentDefinitionChange {
            expected,
            next: Some(next),
            changed_model,
        })
    }

    /// Resolve a display name only when preparing the proposal. The preview
    /// and subsequent validation use a fixed provider ID, never a name lookup.
    fn resolve_agent_model(&self, selection: &str) -> Result<String, String> {
        if selection.trim() != selection {
            return Err("The model selection cannot start or end with whitespace.".into());
        }
        if selection.is_empty() || selection.starts_with("route:") {
            return Ok(selection.into());
        }
        let (provider, model) = selection.split_once('/').ok_or(
            "Use route:<key> or <provider>/<model-id>. Call provider_models_list for valid choices.",
        )?;
        if self.providers.get(provider).map_err(error)?.is_some() {
            return Ok(selection.into());
        }
        let providers = self.providers.list().map_err(error)?;
        let name = provider.to_lowercase();
        let mut matching = providers.iter().filter(|p| p.name.to_lowercase() == name);
        let selected = matching.next().ok_or(
            "The selected model provider does not exist. Call provider_models_list for valid <provider>/<model> choices.",
        )?;
        if matching.next().is_some() {
            return Err("The provider display name is ambiguous. Call provider_models_list and use the provider ID.".into());
        }
        Ok(format!("{}/{model}", selected.id))
    }

    pub(crate) fn prepare_agent_definition_delete(
        &self,
        name: &str,
        scope: &AgentScope,
    ) -> Result<PreparedAgentDefinitionChange, String> {
        let expected = self.stored_agent_for_change(name, scope)?;
        self.agents.if_unpinned(&expected.definition, || {
            self.check_agent_unused(&expected.definition)
        })?;
        Ok(PreparedAgentDefinitionChange {
            expected,
            next: None,
            changed_model: false,
        })
    }

    pub(crate) fn execute_agent_definition_change(
        &self,
        change: &PreparedAgentDefinitionChange,
    ) -> Result<(), String> {
        let expected = change.expected();
        if let AgentScope::Project(project) = &expected.scope {
            self.board.project(project).map_err(error)?;
        }
        if let Some(next) = change.next() {
            self.agents.with_definition_bindings(|| {
                self.validate_definition_edit(next, change.changed_model)?;
                self.agents.change_named(&change.expected, Some(next))
            })
        } else {
            self.agents.if_unpinned(expected, || {
                self.check_agent_unused(expected)?;
                self.agents.change_named(&change.expected, None)
            })
        }
    }

    pub(crate) fn validate_definition_edit(
        &self,
        next: &AgentDefinition,
        changed_model: bool,
    ) -> Result<(), String> {
        encode_named_edit(next)?;
        self.validate_agent_phase_targets(next)?;
        if !changed_model || next.model.is_empty() {
            return Ok(());
        }
        let target = if let Some(route) = next.model.strip_prefix("route:") {
            PhaseTarget::Route {
                route: route.into(),
            }
        } else if let Some((provider_id, model)) = next.model.split_once('/') {
            let project = scope_project(&next.scope);
            if self
                .routes
                .get(&next.model)
                .map_err(error)?
                .is_some_and(|route| {
                    route
                        .project_id
                        .as_deref()
                        .is_none_or(|scope| Some(scope) == project)
                })
            {
                return Err("This model selection conflicts with a model route key.".into());
            }
            PhaseTarget::Direct {
                provider_id: provider_id.into(),
                model: model.into(),
            }
        } else {
            return Err("Use route:<key> or <provider-id>/<model-id> for the model.".into());
        };
        if next.model.trim() != next.model {
            return Err("The model selection cannot start or end with whitespace.".into());
        }
        self.validate_phase_targets(scope_project(&next.scope), [&target])
            .map_err(|err| {
                if matches!(target, PhaseTarget::Direct { .. }) {
                    format!("{err} Call provider_models_list for valid <provider>/<model> choices.")
                } else {
                    err
                }
            })
    }

    fn check_agent_unused(&self, agent: &AgentDefinition) -> Result<(), String> {
        let project = scope_project(&agent.scope);
        let sessions = self.sessions.list(project).map_err(error)?;
        let open_sessions: Vec<&Session> = sessions
            .iter()
            .filter(|session| {
                matches!(
                    session.status,
                    SessionStatus::Running | SessionStatus::Waiting | SessionStatus::Unknown
                )
            })
            .collect();
        for session in &open_sessions {
            // A running identity is historical, not a fresh registry lookup.
            check_recorded_name(agent, &session.agent, "an active session")?;
        }
        for interaction in self.interactions.list(Filter {
            project,
            state: Some(State::Pending),
            ..Default::default()
        })? {
            check_recorded_name(agent, &interaction.agent, "a pending interaction")?;
        }
        let projects: Vec<String> = match project {
            Some(project) => vec![project.into()],
            None => self
                .board
                .projects()
                .map_err(error)?
                .into_iter()
                .map(|p| p.id)
                .collect(),
        };
        for project in &projects {
            for profile in self.profiles.list(project)? {
                self.check_standing_name(
                    agent,
                    project,
                    profile.config.agent.as_deref(),
                    "a saved profile",
                )?;
            }
            for goal in crate::goals::list(&self.schedules, project)? {
                if goal.active() {
                    self.check_standing_name(agent, project, Some(goal.owner()), "an active goal")?;
                }
            }
            for card in self.board.cards(project).map_err(error)? {
                if !matches!(
                    card.status,
                    CardStatus::Done | CardStatus::Canceled | CardStatus::Archived
                ) {
                    self.check_card_binding(agent, &card)?;
                }
            }
        }
        for worker in self.lifecycle.list().map_err(error)? {
            if worker.terminal.is_some()
                || !matches!(
                    worker.state,
                    crate::lifecycle::RunState::Active | crate::lifecycle::RunState::Stale
                )
            {
                continue;
            }
            let card = self.board.card(&worker.card_id).map_err(error)?;
            if project.is_some_and(|project| card.project_id != project) {
                continue;
            }
            let recorded = open_sessions.iter().any(|s| {
                s.card_id.as_deref() == Some(&card.id) && s.created_at >= worker.started_at
            });
            if !recorded {
                return Err("Cannot determine the agent for an active worker.".into());
            }
        }
        for job in self
            .board
            .best_of_jobs("queued,running", false)
            .map_err(error)?
        {
            if project.is_none_or(|project| project == job.project) {
                self.check_standing_name(
                    agent,
                    &job.project,
                    job.choice.agent.as_deref().or(Some("worker")),
                    "a best-of attempt",
                )?;
            }
        }
        for schedule in self.schedules.list(project)? {
            self.check_schedule_binding(agent, &schedule)?;
        }
        for (provider, _) in self.queue.depths()? {
            for item in self.queue.items(&provider)? {
                if project.is_none_or(|project| project == item.project_id) {
                    self.check_queued_binding(agent, &item)?;
                }
            }
        }
        Ok(())
    }

    fn check_card_binding(&self, agent: &AgentDefinition, card: &Card) -> Result<(), String> {
        let project = &card.project_id;
        if let Some(assignment) = self.board.child_assignment(&card.id).map_err(error)? {
            self.check_standing_name(
                agent,
                project,
                Some(&assignment.spec.owner),
                "a delegated card",
            )?;
        }
        if card.recipe.is_some() {
            let snapshot = self.board.recipe_snapshot(&card.id).map_err(error)?;
            self.check_recipe_binding(agent, project, &snapshot, "a recipe card")?;
        } else if card.owner_profile == crate::profiles::GENERAL {
            self.check_standing_name(agent, project, Some("worker"), "a card")?;
        } else {
            let profile = self.profiles.get(project, &card.owner_profile)?;
            self.check_standing_name(agent, project, profile.config.agent.as_deref(), "a card")?;
        }
        if let Some(intent) = self.board.model_phase_wait(&card.id).map_err(error)? {
            let handoff: crate::card_run::PhaseHandoff =
                serde_json::from_str(&intent).map_err(error)?;
            let session = self
                .sessions
                .get(&handoff.session_id)
                .map_err(error)?
                .filter(|session| {
                    session.project == *project && session.card_id.as_deref() == Some(&card.id)
                })
                .ok_or("Cannot determine the agent for a queued model phase.")?;
            check_recorded_name(agent, &session.agent, "a queued model phase")?;
        }
        if let Some((kind, payload)) = self.board.active_forge_block(&card.id).map_err(error)? {
            if kind == "waiting_on_forge" {
                let parked: crate::forge_wait::Parked =
                    serde_json::from_str(&payload).map_err(error)?;
                if let Some(name) = parked.agent() {
                    check_recorded_name(agent, name, "a parked forge run")?;
                }
            }
        }
        Ok(())
    }

    fn check_standing_name(
        &self,
        agent: &AgentDefinition,
        project: &str,
        name: Option<&str>,
        usage: &str,
    ) -> Result<(), String> {
        if name != Some(agent.name.as_str()) {
            return Ok(());
        }
        match self.agents.resolve(&agent.name, project)? {
            Some(resolved) if resolved.scope == agent.scope => Err(in_use(usage)),
            Some(_) => Ok(()),
            None => Err(format!("Cannot determine the agent for {usage}.")),
        }
    }

    fn check_recipe_binding(
        &self,
        agent: &AgentDefinition,
        project: &str,
        snapshot: &crate::recipes::Snapshot,
        usage: &str,
    ) -> Result<(), String> {
        snapshot.visit_agents(|name| self.check_standing_name(agent, project, Some(name), usage))
    }

    fn check_schedule_binding(
        &self,
        agent: &AgentDefinition,
        schedule: &Schedule,
    ) -> Result<(), String> {
        let project = &schedule.project_id;
        match &schedule.target {
            ScheduleTarget::Prompt { text } => {
                if schedule.profile_id != crate::profiles::GENERAL {
                    // Specialist schedules use the saved profile; only
                    // General Chat dispatches command agents and mentions.
                    return Ok(());
                }
                if let Some((command, _)) = crate::custom_commands::invocation(self, project, text)?
                {
                    self.check_standing_name(
                        agent,
                        project,
                        command.agent.as_deref(),
                        "a prompt schedule",
                    )?;
                }
                let mention = crate::subagents::mentioned_agent(self, project, text)?;
                self.check_standing_name(
                    agent,
                    project,
                    mention.as_ref().map(|(name, _)| name.as_str()),
                    "a prompt schedule",
                )
            }
            ScheduleTarget::Card { id } => {
                let card = self.board.card(id).map_err(error)?;
                if card.project_id != *project {
                    return Err("Cannot determine the agent for a card schedule.".into());
                }
                self.check_card_binding(agent, &card)
            }
            ScheduleTarget::Recipe {
                name,
                parameters,
                recipe_agents,
                ..
            } => {
                // New schedules persist the agent bindings reviewed at
                // creation. Reading them keeps an unloadable recipe from
                // blocking an unrelated agent's deletion.
                if let Some(recipe_agents) = recipe_agents {
                    for bound in recipe_agents {
                        self.check_standing_name(
                            agent,
                            project,
                            Some(&bound),
                            "a recipe schedule",
                        )?;
                    }
                    return Ok(());
                }
                // Schedules saved before bindings were persisted carry no
                // stored list. A recipe that fails to load is not proof of
                // no binding: keep failing closed for those.
                let snapshot = crate::recipes::prepare(self, project, name, parameters.clone())
                    .map_err(|_| "Cannot verify a recipe schedule's agent bindings. Repair or remove that schedule before deleting this agent.")?;
                self.check_recipe_binding(agent, project, &snapshot, "a recipe schedule")
            }
            // Goal owners are checked directly, and host probes do not run agents.
            ScheduleTarget::Goal { .. } | ScheduleTarget::HostProbe { .. } => Ok(()),
        }
    }

    fn check_queued_binding(
        &self,
        agent: &AgentDefinition,
        item: &crate::provider_queue::QueuedItem,
    ) -> Result<(), String> {
        let unknown = || "Cannot determine the agent for a provider queue entry.".to_string();
        match item.kind.as_str() {
            "schedule" => {
                let schedule = self.schedules.get(&item.target_id)?.ok_or_else(unknown)?;
                if schedule.project_id != item.project_id {
                    return Err(unknown());
                }
                self.check_schedule_binding(agent, &schedule)
            }
            "card" | "card_phase" | "recipe" => {
                let id = if item.kind == "recipe" {
                    item.target_id.split_once('/').ok_or_else(unknown)?.0
                } else {
                    &item.target_id
                };
                let card = self.board.card(id).map_err(error)?;
                if card.project_id != item.project_id
                    || (item.kind == "recipe" && card.recipe.is_none())
                {
                    return Err(unknown());
                }
                if item.kind == "card_phase" {
                    let intent = self
                        .board
                        .model_phase_wait(id)
                        .map_err(error)?
                        .ok_or_else(unknown)?;
                    let handoff: crate::card_run::PhaseHandoff =
                        serde_json::from_str(&intent).map_err(error)?;
                    if handoff.queue_id != item.id || handoff.model.provider_id != item.provider_id
                    {
                        return Err(unknown());
                    }
                }
                self.check_card_binding(agent, &card)
            }
            "best_of" => {
                let job = self
                    .board
                    .queued_best_of(&item.target_id)
                    .map_err(error)?
                    .ok_or_else(unknown)?;
                if job.project != item.project_id {
                    return Err(unknown());
                }
                self.check_standing_name(
                    agent,
                    &job.project,
                    job.choice.agent.as_deref().or(Some("worker")),
                    "a queued best-of attempt",
                )
            }
            _ => Err(unknown()),
        }
    }
}

fn scope_project(scope: &AgentScope) -> Option<&str> {
    match scope {
        AgentScope::Project(project) => Some(project),
        AgentScope::Global => None,
    }
}

fn check_recorded_name(agent: &AgentDefinition, name: &str, usage: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err(format!("Cannot determine the agent for {usage}."));
    }
    if name == agent.name {
        return Err(in_use(usage));
    }
    Ok(())
}

fn in_use(usage: &str) -> String {
    format!("The agent is in use by {usage}.")
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentRegistry;

    #[test]
    fn update_only_changes_the_exact_named_definition() {
        let c = Controller::open_fixture(&Controller::scratch("agent-definition-edit"), 1).unwrap();
        let project = c.board.create_project("Edit").unwrap().id;
        let mut agent = AgentRegistry::built_in_orchestrator();
        agent.name = "specialist".into();
        agent.tool_allow = vec!["fs_read".into()];
        c.create_named_agent(&agent).unwrap();
        let patch = || AgentDefinitionPatch {
            soul_md: Some("New instructions".into()),
            ..Default::default()
        };
        assert!(c
            .prepare_agent_definition_update(
                &agent.name,
                &AgentScope::Project(project.clone()),
                patch()
            )
            .is_err());
        assert!(c
            .prepare_agent_definition_delete("orchestrator", &AgentScope::Global)
            .is_err());
        let edit = c
            .prepare_agent_definition_update(&agent.name, &agent.scope, patch())
            .unwrap();
        assert_eq!(edit.expected(), &agent);
        c.execute_agent_definition_change(&edit).unwrap();
        agent.soul_md = "New instructions".into();
        assert_eq!(
            c.agents.resolve(&agent.name, &project).unwrap(),
            Some(agent)
        );
    }

    #[test]
    fn edit_accepts_an_unchanged_legacy_model_but_rejects_a_new_one() {
        let c = Controller::open_fixture(&Controller::scratch("agent-legacy-model"), 1).unwrap();
        let mut agent = AgentRegistry::built_in_orchestrator();
        agent.name = "specialist".into();
        agent.model = "reader-route".into();
        c.create_named_agent(&agent).unwrap();
        let patch = |model: &str| AgentDefinitionPatch {
            system_prompt: Some("Review the tests.".into()),
            model: Some(model.into()),
            ..Default::default()
        };
        assert!(c
            .prepare_agent_definition_update(&agent.name, &agent.scope, patch("another-route"))
            .is_err());
        let edit = c
            .prepare_agent_definition_update(&agent.name, &agent.scope, patch("reader-route"))
            .unwrap();
        c.execute_agent_definition_change(&edit).unwrap();
        agent.system_prompt = "Review the tests.".into();
        assert_eq!(
            c.stored_agent_for_change(&agent.name, &agent.scope)
                .unwrap()
                .definition,
            agent
        );
    }

    #[test]
    fn delete_rechecks_a_live_pin_and_a_standing_schedule() {
        let c =
            Controller::open_fixture(&Controller::scratch("agent-definition-delete"), 1).unwrap();
        let project = c.board.create_project("Delete").unwrap().id;
        let mut agent = AgentRegistry::built_in_orchestrator();
        agent.name = "specialist".into();
        c.create_named_agent(&agent).unwrap();
        let deletion = c
            .prepare_agent_definition_delete(&agent.name, &agent.scope)
            .unwrap();
        let (snapshot, pin) = c
            .agents
            .pin_agent_use(&project, || {
                let selected = c.agents.resolve(&agent.name, &project)?.unwrap();
                let name = selected.name.clone();
                Ok((selected, name))
            })
            .unwrap();
        assert_eq!(snapshot, agent);
        assert!(c
            .execute_agent_definition_change(&deletion)
            .unwrap_err()
            .contains("active run"));
        drop(pin);
        let schedule = c
            .schedules
            .create_prompt(
                &project,
                "@specialist Check the backlog",
                crate::scheduler::ScheduleKind::Interval { seconds: 60 },
                chrono::Utc::now(),
            )
            .unwrap();
        assert!(c
            .execute_agent_definition_change(&deletion)
            .unwrap_err()
            .contains("prompt schedule"));
        c.schedules.delete(&schedule.id).unwrap();
        c.execute_agent_definition_change(&deletion).unwrap();
        assert!(c.agents.resolve(&agent.name, &project).unwrap().is_none());
    }

    #[test]
    fn an_unloadable_recipe_schedule_does_not_block_an_unrelated_agent_deletion() {
        let c = Controller::open_fixture(&Controller::scratch("agent-recipe-schedule-delete"), 1)
            .unwrap();
        let project = c.board.create_project("Recipe delete").unwrap().id;
        let library = c.dir.join("recipes");
        std::fs::create_dir_all(&library).unwrap();
        let recipe = library.join("unrelated.toml");
        std::fs::write(
            &recipe,
            "name = \"unrelated\"\nversion = 1\ndescription = \"Unrelated recipe\"\nagent = \"orchestrator\"\nprompt = \"Do the thing\"\n",
        )
        .unwrap();
        let schedule = crate::recipes::schedule(
            &c,
            &project,
            "unrelated",
            std::collections::BTreeMap::new(),
            crate::scheduler::ScheduleKind::Interval { seconds: 3600 },
        )
        .unwrap();
        // The recipe file is removed after the schedule was reviewed. The
        // schedule stays and must not gate an unrelated agent's deletion.
        std::fs::remove_file(&recipe).unwrap();
        let mut victim = AgentRegistry::built_in_orchestrator();
        victim.name = "unrelated-helper".into();
        c.create_named_agent(&victim).unwrap();
        let deletion = c
            .prepare_agent_definition_delete(&victim.name, &victim.scope)
            .expect("an unrelated agent must not be blocked by an unloadable recipe schedule");
        c.execute_agent_definition_change(&deletion)
            .expect("the unrelated deletion must complete");
        assert!(c.agents.resolve(&victim.name, &project).unwrap().is_none());
        c.schedules.delete(&schedule.id).unwrap();
    }

    #[test]
    fn a_bound_recipe_schedule_still_blocks_deletion_when_the_recipe_cannot_load() {
        let c = Controller::open_fixture(&Controller::scratch("agent-recipe-schedule-bound"), 1)
            .unwrap();
        let project = c.board.create_project("Recipe bound").unwrap().id;
        let mut victim = AgentRegistry::built_in_orchestrator();
        victim.name = "recipe-runner".into();
        c.create_named_agent(&victim).unwrap();
        let library = c.dir.join("recipes");
        std::fs::create_dir_all(&library).unwrap();
        let recipe = library.join("bound.toml");
        std::fs::write(
            &recipe,
            format!(
                "name = \"bound\"\nversion = 1\ndescription = \"Bound recipe\"\nagent = \"{}\"\nprompt = \"Do the thing\"\n",
                victim.name
            ),
        )
        .unwrap();
        let schedule = crate::recipes::schedule(
            &c,
            &project,
            "bound",
            std::collections::BTreeMap::new(),
            crate::scheduler::ScheduleKind::Interval { seconds: 3600 },
        )
        .unwrap();
        // The recipe file is gone, but the persisted binding still names the
        // agent, so the deletion must stay blocked.
        std::fs::remove_file(&recipe).unwrap();
        let error = c
            .prepare_agent_definition_delete(&victim.name, &victim.scope)
            .unwrap_err();
        assert!(error.contains("a recipe schedule"), "{error}");
        c.schedules.delete(&schedule.id).unwrap();
        c.execute_agent_definition_change(
            &c.prepare_agent_definition_delete(&victim.name, &victim.scope)
                .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn legacy_recipe_schedules_without_stored_bindings_use_the_documented_fallback() {
        let c = Controller::open_fixture(&Controller::scratch("agent-recipe-schedule-legacy"), 1)
            .unwrap();
        let project = c.board.create_project("Recipe legacy").unwrap().id;
        let mut victim = AgentRegistry::built_in_orchestrator();
        victim.name = "legacy-runner".into();
        c.create_named_agent(&victim).unwrap();
        let library = c.dir.join("recipes");
        std::fs::create_dir_all(&library).unwrap();
        // A target saved by an older build: no recipe_agents field at all,
        // exactly like a pre-existing schedules row.
        let legacy = |name: String| crate::scheduler::ScheduleTarget::Recipe {
            name,
            parameters: std::collections::BTreeMap::new(),
            fingerprint: "legacy-fingerprint".into(),
            recipe_agents: None,
        };
        let bound_recipe = library.join("legacy-bound.toml");
        std::fs::write(
            &bound_recipe,
            format!(
                "name = \"legacy-bound\"\nversion = 1\ndescription = \"Legacy bound recipe\"\nagent = \"{}\"\nprompt = \"Do the thing\"\n",
                victim.name
            ),
        )
        .unwrap();
        let schedule = c
            .schedules
            .create_for_profile(
                &legacy("legacy-bound".into()),
                &project,
                crate::scheduler::ScheduleKind::Interval { seconds: 3600 },
                chrono::Utc::now(),
                crate::profiles::GENERAL,
            )
            .unwrap();
        // The recipe still loads and names the agent: the fallback gates.
        let error = c
            .prepare_agent_definition_delete(&victim.name, &victim.scope)
            .unwrap_err();
        assert!(error.contains("a recipe schedule"), "{error}");
        // The recipe file is gone: the fallback must not read that as
        // "no binding" and allow the deletion.
        std::fs::remove_file(&bound_recipe).unwrap();
        let error = c
            .prepare_agent_definition_delete(&victim.name, &victim.scope)
            .unwrap_err();
        assert!(
            error.contains("Cannot verify a recipe schedule's agent bindings"),
            "{error}"
        );
        c.schedules.delete(&schedule.id).unwrap();
        // An unrelated legacy schedule with a loadable recipe does not gate.
        let other_recipe = library.join("legacy-other.toml");
        std::fs::write(
            &other_recipe,
            "name = \"legacy-other\"\nversion = 1\ndescription = \"Legacy other recipe\"\nagent = \"orchestrator\"\nprompt = \"Do the thing\"\n",
        )
        .unwrap();
        let other = c
            .schedules
            .create_for_profile(
                &legacy("legacy-other".into()),
                &project,
                crate::scheduler::ScheduleKind::Interval { seconds: 3600 },
                chrono::Utc::now(),
                crate::profiles::GENERAL,
            )
            .unwrap();
        let deletion = c
            .prepare_agent_definition_delete(&victim.name, &victim.scope)
            .unwrap();
        c.execute_agent_definition_change(&deletion).unwrap();
        c.schedules.delete(&other.id).unwrap();
    }

    #[test]
    fn deletion_checks_the_full_agent_name_in_a_prompt_schedule() {
        let c = Controller::open_fixture(&Controller::scratch("agent-mention"), 1).unwrap();
        let project = c.board.create_project("Main").unwrap().id;
        let mut agent = AgentRegistry::built_in_orchestrator();
        agent.name = "Build Reviewer".into();
        agent.scope = AgentScope::Project(project.clone());
        c.agents.upsert(&agent).unwrap();
        c.schedules
            .create_prompt(
                &project,
                "@Build Reviewer Check the backlog",
                crate::scheduler::ScheduleKind::Interval { seconds: 60 },
                chrono::Utc::now(),
            )
            .unwrap();
        assert!(c
            .prepare_agent_definition_delete(&agent.name, &agent.scope)
            .unwrap_err()
            .contains("prompt schedule"));
    }
}
