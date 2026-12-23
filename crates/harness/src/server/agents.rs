use super::*;

impl Api {
    pub(super) fn handle_agents(
        &self,
        operation: crate::server::routes::Agents,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Agents::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetAgentsDefinitionsGlobal => match self.controller.agents.global_agents_revised() {
                Ok(agents) => ok(json!(crate::agents::revision_rows(agents))),
                Err(err) => bad(&err),
            },
            PostAgentsDefinitionsGlobal => {
                let definition: crate::agents::AgentDefinition = match serde_json::from_str(body) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.upsert_global(&definition) {
                    Ok(agent) => (201, serde_json::to_string(&agent).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            DeleteAgentsName => {
                let name = &parts[2];
                let scope = query_param(path, "scope").unwrap_or_else(|| "user".to_string());
                let parsed = if scope == "global" {
                    crate::agents::AgentScope::Global
                } else {
                    crate::agents::AgentScope::Project(scope)
                };
                match self.controller.agents.remove(name, parsed) {
                    Ok(()) => ok(json!({"name": name, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
            GetAgents => {
                let catalog = &self.controller.agents;
                let agents = match query_param_text(path, "project") {
                    Some(project) => catalog.list_for_project(&project),
                    None => catalog.list(),
                };
                match agents {
                    Ok(agents) => ok(json!({"agents": agents, "global": catalog.global().ok()})),
                    Err(err) => bad(&err),
                }
            }
            PatchAgentsPhaseModels => {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Settings {
                    name: String,
                    scope: crate::agents::AgentScope,
                    planner_model: Option<crate::model_routing::PhaseTarget>,
                    editor_model: Option<crate::model_routing::PhaseTarget>,
                }
                let settings: Settings = match serde_json::from_str(body) {
                    Ok(settings) => settings,
                    Err(err) => return bad(&err.to_string()),
                };
                let project = match &settings.scope {
                    crate::agents::AgentScope::Global => None,
                    crate::agents::AgentScope::Project(id) => Some(id.as_str()),
                };
                if let Err(err) = self.controller.validate_phase_targets(
                    project,
                    settings.planner_model.iter().chain(&settings.editor_model),
                ) {
                    return bad(&err);
                }
                match self.controller.agents.set_phase_models(
                    &settings.name,
                    &settings.scope,
                    settings.planner_model,
                    settings.editor_model,
                ) {
                    Ok(Some(agent)) => ok(json!(agent)),
                    Ok(None) => not_found("agent profile not found in this scope"),
                    Err(err) => bad(&err),
                }
            }
            PostAgents => {
                let definition: crate::agents::AgentDefinition = match serde_json::from_str(body) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.upsert(&definition) {
                    Ok(()) => (201, serde_json::to_string(&definition).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetAgentsGlobal => match self.controller.agents.global() {
                Ok(global) => ok(orchestrator_response(global)),
                Err(err) => bad(&err),
            },
            PutAgentsGlobal => {
                let definition: crate::agents::AgentDefinition = match serde_json::from_str(body) {
                    Ok(definition) => definition,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.set_global(&definition) {
                    Ok(()) => ok(json!(definition)),
                    Err(err) => bad(&err),
                }
            }
            PostAgentsGlobalReset => match self.controller.agents.reset_global() {
                Ok(()) => ok(orchestrator_response(
                    crate::agents::AgentRegistry::built_in_orchestrator(),
                )),
                Err(err) => bad(&err),
            },
        }
    }
}
