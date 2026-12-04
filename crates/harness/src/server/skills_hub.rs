use super::{bad, Api};
use crate::user_model::error;
use serde_json::{json, Value};

impl Api {
    pub(super) fn handle_skills_hub(
        &self,
        operation: crate::server::routes::SkillsHub,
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
                GetProjectsProjectSkillsHub => (200, c.skill_hub(project)?),
                PostProjectsProjectSkillsHubSources => (201, c.add_skill_source(project, &data)?),
                PostProjectsProjectSkillsHubSourcesIdRefresh => {
                    let id = &rest[1];
                    (200, c.refresh_skill_source(project, id)?)
                }
                DeleteProjectsProjectSkillsHubSourcesId => {
                    let id = &rest[1];
                    (200, c.remove_skill_source(project, id)?)
                }
                PostProjectsProjectSkillsHubCatalogueEntryPreview => {
                    let entry = &rest[1];
                    (200, c.review_skill(project, entry, &data, false)?)
                }
                PostProjectsProjectSkillsHubCatalogueEntryInstall => {
                    let entry = &rest[1];
                    (201, c.review_skill(project, entry, &data, true)?)
                }
                PostProjectsProjectSkillsHubInstalledIdUpdatePreview => {
                    let id = &rest[1];
                    (200, c.update_skill(project, id, &data, false)?)
                }
                PostProjectsProjectSkillsHubInstalledIdUpdate => {
                    let id = &rest[1];
                    (200, c.update_skill(project, id, &data, true)?)
                }
                PostProjectsProjectSkillsHubInstalledIdGrant => {
                    let id = &rest[1];
                    (200, c.grant_skill(project, id, &data)?)
                }
                DeleteProjectsProjectSkillsHubInstalledId => {
                    let id = &rest[1];
                    (200, c.uninstall_skill(project, id)?)
                }
                PostProjectsProjectSkillsHubProposalsId => {
                    let id = &rest[1];
                    (200, c.decide_skill_proposal(project, id, &data)?)
                }
            })
        })();
        match result {
            Ok((status, data)) => (status, data.to_string()),
            Err(err) => bad(&err),
        }
    }
}
