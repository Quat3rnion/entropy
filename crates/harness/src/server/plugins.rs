use super::*;

impl Api {
    pub(super) fn handle_plugins(
        &self,
        operation: crate::server::routes::Plugins,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Plugins::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetPlugins => match self.controller.plugins.list_public() {
                Ok(records) => ok(json!(records)),
                Err(err) => bad(&err.to_string()),
            },
            PostPluginsInstall => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match crate::plugin_package::install(
                    &self.controller.plugins,
                    payload["path"].as_str(),
                    payload["git_url"].as_str(),
                ) {
                    Ok(record) => (201, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPlugins => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let manifest: crate::plugin_api::PluginManifest =
                    match serde_json::from_value(payload["manifest"].clone()) {
                        Ok(manifest) => manifest,
                        Err(err) => return bad(&err.to_string()),
                    };
                match self.controller.plugins.upsert(
                    &manifest,
                    payload["source"].as_str().unwrap_or(""),
                    &payload.get("config").cloned().unwrap_or(json!({})),
                ) {
                    Ok(record) => (201, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsIdEnable => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let granted: Vec<String> =
                    match serde_json::from_value(payload["capabilities"].clone()) {
                        Ok(granted) => granted,
                        Err(_) => return bad("capabilities must be an array of grant names"),
                    };
                match self.controller.plugins.enable_reviewed(
                    id,
                    payload["trusted"].as_bool().unwrap_or(false),
                    &granted,
                    payload["revision"].as_str(),
                    payload["allow_process"].as_bool().unwrap_or(false),
                ) {
                    Ok(record) => (200, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsIdDisable => {
                let id = &parts[2];
                match self.controller.plugins.set_enabled(id, false) {
                    Ok(record) => (200, record_json(record)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutPluginsIdConfig => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.plugins.set_config(id, &payload["config"]) {
                    Ok(record) => ok(json!(record)),
                    Err(ref err @ crate::plugin_api::PluginError::Config(ref diagnostics)) => (
                        400,
                        json!({"error": err.to_string(), "diagnostics": diagnostics}).to_string(),
                    ),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeletePluginsId => {
                let id = &parts[2];
                match self.controller.plugins.delete(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsIdUi => {
                let id = &parts[2];
                if body.len() > 128 * 1024 {
                    return bad("panel request exceeds size limit");
                }
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.plugins.panel_call(
                    id,
                    payload["revision"].as_str().unwrap_or_default(),
                    payload["panel"].as_str().unwrap_or_default(),
                    payload["method"].as_str().unwrap_or_default(),
                    &payload["params"],
                ) {
                    Ok(result) => ok(json!({"result":result})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetPluginsIdReceipts => {
                let id = &parts[2];
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(50);
                match self.controller.plugins.receipts(Some(id), limit) {
                    Ok(receipts) => ok(json!(receipts)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetPluginsIdStorage => {
                let id = &parts[2];
                let scope = query_param(path, "scope").unwrap_or_else(|| "global".into());
                match self.controller.plugins.storage_list(id, &scope) {
                    Ok(pairs) => {
                        let rows: Vec<Value> = pairs
                            .into_iter()
                            .map(|(key, value)| json!({"key": key, "value": value}))
                            .collect();
                        ok(json!(rows))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutPluginsIdStorage => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let scope = payload["scope"].as_str().unwrap_or("global");
                match payload["entries"].as_object() {
                    Some(entries) => {
                        let mut stored = 0;
                        for (key, value) in entries {
                            match self.controller.plugins.storage_set(id, scope, key, value) {
                                Ok(()) => stored += 1,
                                Err(err) => return bad(&err.to_string()),
                            }
                        }
                        ok(json!({"id": id, "stored": stored}))
                    }
                    None => bad("entries object is required"),
                }
            }
            PostPluginsIdCall => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let function = payload["function"].as_str().unwrap_or("");
                if function.trim().is_empty() {
                    return bad("function is required");
                }
                let arguments = payload.get("arguments").cloned().unwrap_or(json!({}));
                match self
                    .controller
                    .plugins
                    .call_function(id, function, &arguments)
                {
                    Ok(result) => ok(json!({"result": result})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetPluginsReceipts => {
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(50);
                match self.controller.plugins.receipts(None, limit) {
                    Ok(receipts) => ok(json!(receipts)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPluginsEmit => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let event = payload["event"].as_str().unwrap_or("");
                if !crate::plugin_api::known_event(event) {
                    return bad(&format!("unknown plugin event '{event}'"));
                }
                let control = payload["control"]
                    .as_bool()
                    .unwrap_or_else(|| crate::plugin_api::CONTROL_EVENTS.contains(&event));
                let allowed = if control {
                    crate::plugin_api::CONTROL_EVENTS
                } else {
                    crate::plugin_api::OBSERVER_EVENTS
                };
                if !allowed.contains(&event) {
                    return bad("event is not available for this hook kind");
                }
                let envelope = crate::plugin_api::envelope(
                    event,
                    payload.get("data").cloned().unwrap_or(json!({})),
                );
                let http = envelope["project_id"].as_str().is_none_or(|project| {
                    let run = crate::run_context::RunContext::permission_probe(
                        self.controller.platform_capabilities(),
                        project,
                    );
                    crate::tool_call_policy::plugin_http_allowed(
                        &run,
                        Some(&self.controller.board),
                        &crate::tools::ToolEgress {
                            policy: crate::tools::NetworkPolicy::Online,
                        },
                    )
                });
                let outcome = self
                    .controller
                    .plugins
                    .emit_with_http(event, &envelope, control, http);
                ok(json!(outcome))
            }
        }
    }
}
