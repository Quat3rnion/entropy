use super::{bad, ok, Api};
use serde_json::{json, Value};

impl Api {
    pub(super) fn handle_profiles(
        &self,
        method: &str,
        project: &str,
        rest: &[&str],
        body: &str,
    ) -> (u16, String) {
        let c = &self.controller;
        if let Err(err) = c.board.project(project) {
            return bad(&err.to_string());
        }
        let result: Result<(u16, Value), String> = (|| match (method, rest) {
            ("GET", []) => {
                let profiles = c.profiles.list(project)?;
                let schedules = c.schedules.list(Some(project))?;
                Ok((200, json!({"profiles": profiles, "schedules": schedules})))
            }
            ("GET", ["choices"]) => Ok((
                200,
                json!({
                    "agents": c.agents.list_for_project(project)?,
                    "orchestrator": c.agents.global()?.name,
                    "skills": c.active_skills(project).iter()
                        .map(|s| json!({"id":s.id,"name":s.name})).collect::<Vec<_>>(),
                    "secret_refs": c.secrets.named_refs(project)?,
                }),
            )),
            ("POST", []) | ("PUT", [_]) => {
                let config = serde_json::from_str(body).map_err(|err| err.to_string())?;
                let profile = c.save_profile(project, rest.first().copied(), config)?;
                Ok((if rest.is_empty() { 201 } else { 200 }, json!(profile)))
            }
            ("POST", [id, "clone"]) => {
                let value: Value = serde_json::from_str(body).map_err(|err| err.to_string())?;
                let profile = c.profiles.get(project, id)?;
                if !profile.specialist() {
                    return Err("Create a specialist instead of cloning General.".into());
                }
                let mut config = profile.config;
                config.name = value["name"].as_str().unwrap_or("").into();
                Ok((201, json!(c.save_profile(project, None, config)?)))
            }
            ("POST", [id, "archive"]) => Ok((200, json!(c.profiles.archive(project, id)?))),
            ("GET", [id, "memory"]) => {
                let profile = c.profiles.get(project, id)?;
                let store = c.profile_memory(&profile)?;
                let entries = store.list(&Default::default()).map_err(|e| e.to_string())?;
                Ok((200, json!(entries)))
            }
            ("POST", [id, "memory"]) => {
                let profile = c.active_profile(project, id)?;
                let store = c.profile_memory(&profile)?;
                let mut entry: crate::memory_graph::MemoryEntry =
                    serde_json::from_str(body).map_err(|err| err.to_string())?;
                entry.id.clear();
                entry.scope = crate::memory_graph::MemoryScope::Project { id: project.into() };
                Ok((201, json!(store.upsert(&entry).map_err(|e| e.to_string())?)))
            }
            _ => Ok((404, json!({"error":"not found"}))),
        })();
        match result {
            Ok((200, value)) => ok(value),
            Ok((status, value)) => (status, value.to_string()),
            Err(err) => bad(&err),
        }
    }
}
