use super::{bad, Api};
use crate::user_model::error;
use serde_json::{json, Value};

impl Api {
    pub(super) fn handle_skills_hub(
        &self,
        operation: Option<crate::server::routes::SkillsHub>,
        project: &str,
        rest: &[&str],
        body: &str,
    ) -> (u16, String) {
        use crate::server::routes::SkillsHub::*;
        let c = &self.controller;
        let result = (|| {
            c.board.project(project).map_err(error)?;
            let data = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(body).map_err(error)?
            };
            Ok::<_, String>(match operation {
                Some(GetProjectsProjectSkillsHub) => (200, c.skill_hub(project)?),
                Some(PostProjectsProjectSkillsHubSources) => {
                    (201, c.add_skill_source(project, &data)?)
                }
                Some(PostProjectsProjectSkillsHubSourcesIdRefresh) => {
                    let id = &rest[1];
                    (200, c.refresh_skill_source(project, id)?)
                }
                Some(DeleteProjectsProjectSkillsHubSourcesId) => {
                    let id = &rest[1];
                    (200, c.remove_skill_source(project, id)?)
                }
                Some(PostProjectsProjectSkillsHubCatalogueEntryPreview) => {
                    let entry = &rest[1];
                    (200, c.review_skill(project, entry, &data, false)?)
                }
                Some(PostProjectsProjectSkillsHubCatalogueEntryInstall) => {
                    let entry = &rest[1];
                    (201, c.review_skill(project, entry, &data, true)?)
                }
                Some(PostProjectsProjectSkillsHubInstalledIdUpdatePreview) => {
                    let id = &rest[1];
                    (200, c.update_skill(project, id, &data, false)?)
                }
                Some(PostProjectsProjectSkillsHubInstalledIdUpdate) => {
                    let id = &rest[1];
                    (200, c.update_skill(project, id, &data, true)?)
                }
                Some(PostProjectsProjectSkillsHubInstalledIdGrant) => {
                    let id = &rest[1];
                    (200, c.grant_skill(project, id, &data)?)
                }
                Some(DeleteProjectsProjectSkillsHubInstalledId) => {
                    let id = &rest[1];
                    (200, c.uninstall_skill(project, id)?)
                }
                Some(PostProjectsProjectSkillsHubProposalsId) => {
                    let id = &rest[1];
                    (200, c.decide_skill_proposal(project, id, &data)?)
                }
                None => (404, json!({"error":"not found"})),
            })
        })();
        match result {
            Ok((status, data)) => (status, data.to_string()),
            Err(err) => bad(&err),
        }
    }
}
