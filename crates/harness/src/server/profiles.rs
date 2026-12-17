use super::{bad, ok, Api};
use serde_json::{json, Value};

impl Api {
    pub(super) fn handle_profiles(
        &self,
        operation: crate::server::routes::Profiles,
        project: &str,
        rest: &[&str],
        body: &str,
    ) -> (u16, String) {
        use crate::server::routes::Profiles::*;
        let c = &self.controller;
        if let Err(err) = c.board.project(project) {
            return bad(&err.to_string());
        }
        let result: Result<(u16, Value), String> = (|| match operation {
            GetProjectsProjectProfilesIdUserModel => {
                let id = &rest[0];
                let p = c.profiles.get(project, id)?;
                let mut model = c.upkeep.model(&p)?;
                model["jobs"] = json!(c
                    .upkeep
                    .jobs(project, Some(id))?
                    .into_iter()
                    .filter(|job| matches!(job.work, crate::user_model::Work::Extract { .. }))
                    .collect::<Vec<_>>());
                Ok((200, model))
            }
            PutProjectsProjectProfilesIdUserModel => {
                let id = &rest[0];
                let p = c.active_profile(project, id)?;
                let data: Value = serde_json::from_str(body).map_err(crate::user_model::error)?;
                c.upkeep.set_auto_accept(
                    &p,
                    data["auto_accept"]
                        .as_bool()
                        .ok_or("Set auto_accept to true or false.")?,
                )?;
                Ok((200, c.upkeep.model(&p)?))
            }
            PostProjectsProjectProfilesIdUserModelExtract => {
                let id = &rest[0];
                let p = c.active_profile(project, id)?;
                let data: Value = serde_json::from_str(body).map_err(crate::user_model::error)?;
                Ok((
                    202,
                    json!(c.queue_extraction(
                        &p,
                        data["session_id"].as_str().ok_or("Select a session.")?,
                        data["provider_id"].as_str()
                    )?),
                ))
            }
            PutProjectsProjectProfilesIdUserModelFactsFact => {
                let fact = &rest[3];
                let id = &rest[0];
                let p = c.active_profile(project, id)?;
                Ok((
                    200,
                    c.upkeep.edit(
                        &p,
                        fact,
                        serde_json::from_str(body).map_err(crate::user_model::error)?,
                    )?,
                ))
            }
            DeleteProjectsProjectProfilesIdUserModelFactsFact => {
                let fact = &rest[3];
                let id = &rest[0];
                let p = c.profiles.get(project, id)?;
                c.upkeep.delete(&p, fact)?;
                Ok((200, json!({"deleted":fact})))
            }
            GetProjectsProjectProfiles => {
                let profiles = c.profiles.list(project)?;
                let schedules = c.schedules.list(Some(project))?;
                Ok((200, json!({"profiles": profiles, "schedules": schedules})))
            }
            PutProjectsProjectProfilesGeneralHarness => {
                let options = serde_json::from_str(body).map_err(|err| err.to_string())?;
                c.profiles.set_general_harness_options(project, options)?;
                Ok((200, json!(options)))
            }
            GetProjectsProjectProfilesChoices => Ok((
                200,
                json!({
                    "agents": c.agents.list_for_project(project)?,
                    "orchestrator": c.agents.global()?.name,
                    "skills": c.active_skills(project).iter()
                        .filter(|s| !crate::skills_hub::is_managed(s))
                        .map(|s| json!({"id":s.id,"name":s.name})).collect::<Vec<_>>(),
                    "secret_refs": c.secrets.named_refs(project)?,
                }),
            )),
            PostProjectsProjectProfiles => {
                let config = serde_json::from_str(body).map_err(|err| err.to_string())?;
                let profile = c.save_profile(project, rest.first().copied(), config)?;
                Ok((if rest.is_empty() { 201 } else { 200 }, json!(profile)))
            }
            PostProjectsProjectProfilesIdClone => {
                let id = &rest[0];
                let value: Value = serde_json::from_str(body).map_err(|err| err.to_string())?;
                let profile = c.profiles.get(project, id)?;
                if !profile.specialist() {
                    return Err("Create a specialist instead of cloning General.".into());
                }
                let mut config = profile.config;
                config.auto_assign = false;
                config.assignment_required = false;
                config.assignment_rules.clear();
                config.name = value["name"].as_str().unwrap_or("").into();
                Ok((201, json!(c.save_profile(project, None, config)?)))
            }
            PostProjectsProjectProfilesIdArchive => {
                let id = &rest[0];
                Ok((200, json!(c.archive_profile(project, id)?)))
            }
            GetProjectsProjectProfilesIdMemory => {
                let id = &rest[0];
                let profile = c.profiles.get(project, id)?;
                let store = c.profile_memory(&profile)?;
                let entries = store.list(&Default::default()).map_err(|e| e.to_string())?;
                Ok((200, json!(entries)))
            }
            PostProjectsProjectProfilesIdMemory => {
                let id = &rest[0];
                let profile = c.active_profile(project, id)?;
                let store = c.profile_memory(&profile)?;
                let mut entry: crate::memory_graph::MemoryEntry =
                    serde_json::from_str(body).map_err(|err| err.to_string())?;
                entry.id.clear();
                entry.scope = crate::memory_graph::MemoryScope::Project { id: project.into() };
                Ok((201, json!(store.upsert(&entry).map_err(|e| e.to_string())?)))
            }
        })();
        match result {
            Ok((200, value)) => ok(value),
            Ok((status, value)) => (status, value.to_string()),
            Err(err) => bad(&err),
        }
    }
}
