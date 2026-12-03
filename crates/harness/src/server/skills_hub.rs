use super::{bad, Api};
use crate::user_model::error;
use serde_json::{json, Value};

impl Api {
    pub(super) fn handle_skills_hub(
        &self,
        method: &str,
        project: &str,
        rest: &[&str],
        body: &str,
    ) -> (u16, String) {
        let c = &self.controller;
        let result = (|| {
            c.board.project(project).map_err(error)?;
            let data = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(body).map_err(error)?
            };
            Ok::<_, String>(match (method, rest) {
                ("GET", []) => (200, c.skill_hub(project)?),
                ("POST", ["sources"]) => (201, c.add_skill_source(project, &data)?),
                ("POST", ["sources", id, "refresh"]) => (200, c.refresh_skill_source(project, id)?),
                ("DELETE", ["sources", id]) => (200, c.remove_skill_source(project, id)?),
                ("POST", ["catalogue", entry, "preview"]) => {
                    (200, c.review_skill(project, entry, &data, false)?)
                }
                ("POST", ["catalogue", entry, "install"]) => {
                    (201, c.review_skill(project, entry, &data, true)?)
                }
                ("POST", ["installed", id, "update-preview"]) => {
                    (200, c.update_skill(project, id, &data, false)?)
                }
                ("POST", ["installed", id, "update"]) => {
                    (200, c.update_skill(project, id, &data, true)?)
                }
                ("POST", ["installed", id, "grant"]) => (200, c.grant_skill(project, id, &data)?),
                ("DELETE", ["installed", id]) => (200, c.uninstall_skill(project, id)?),
                ("POST", ["proposals", id]) => (200, c.decide_skill_proposal(project, id, &data)?),
                _ => (404, json!({"error":"not found"})),
            })
        })();
        match result {
            Ok((status, data)) => (status, data.to_string()),
            Err(err) => bad(&err),
        }
    }
}
