use super::*;

impl Api {
    pub(super) fn handle_registry(
        &self,
        operation: crate::server::routes::Registry,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Registry::*;
        let routes::Call { path, body, .. } = *call;
        match operation {
            GetRegistryStats => match self.controller.registry.stats() {
                Ok(stats) => ok(json!(stats)),
                Err(err) => bad(&err),
            },
            GetRegistrySearch => {
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(30);
                let offset = query_param(path, "offset")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                match self.controller.registry.search(
                    query_param(path, "q").as_deref().unwrap_or(""),
                    query_param(path, "source").as_deref(),
                    query_param(path, "kind").as_deref(),
                    limit,
                    offset,
                ) {
                    Ok(entries) => ok(json!(entries)),
                    Err(err) => bad(&err),
                }
            }
            PostRegistrySync => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let offset = payload["offset"].as_u64().unwrap_or(0) as usize;
                let files = payload["files"].as_u64().unwrap_or(1) as usize;
                let report = match payload["source"].as_str().unwrap_or("") {
                    "skills.sh" => self.controller.registry.sync_skills(offset, files),
                    "mcp-registry" => self.controller.registry.sync_mcp_registry(
                        payload["search"].as_str(),
                        payload["cursor"].as_str(),
                        payload["limit"].as_u64().unwrap_or(50) as usize,
                    ),
                    "mcpmarket" => self.controller.registry.sync_mcp_market(offset, files),
                    _ => return bad("source must be skills.sh, mcp-registry or mcpmarket"),
                };
                ok(json!(report))
            }
            GetRegistrySkillsPreview => {
                match self
                    .controller
                    .registry
                    .preview_skill(query_param(path, "key").as_deref().unwrap_or(""))
                {
                    Ok(preview) => ok(json!(preview)),
                    Err(err) => bad(&err),
                }
            }
            PostRegistrySkillsImport => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let scope = parse_extension_scope(payload["scope"].as_str().unwrap_or("user"));
                match self
                    .controller
                    .import_skill(payload["key"].as_str().unwrap_or(""), scope)
                {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetRegistryMcpDetail => {
                match self
                    .controller
                    .registry
                    .mcp_market_detail(query_param(path, "key").as_deref().unwrap_or(""))
                {
                    Ok(entry) => ok(json!(entry)),
                    Err(err) => bad(&err),
                }
            }
            PostRegistryMcpImport => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let scope = parse_extension_scope(payload["scope"].as_str().unwrap_or("user"));
                match self.controller.import_mcp(
                    payload["source"].as_str().unwrap_or(""),
                    payload["key"].as_str().unwrap_or(""),
                    scope,
                ) {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
