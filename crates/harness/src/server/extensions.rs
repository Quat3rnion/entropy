use super::*;

impl Api {
    pub(super) fn handle_extensions(
        &self,
        operation: crate::server::routes::Extensions,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Extensions::*;
        let routes::Call {
            parts, path, body, ..
        } = *call;
        match operation {
            GetExtensions => {
                let scope = query_param(path, "scope");
                let kind = query_param(path, "kind").map(|value| {
                    if value == "mcp" {
                        crate::extension_catalog::ExtensionKind::Mcp
                    } else {
                        crate::extension_catalog::ExtensionKind::Skill
                    }
                });
                match self.controller.extensions.list(scope.as_deref(), kind) {
                    Ok(mut records) => {
                        for record in records
                            .iter_mut()
                            .filter(|record| crate::skills_hub::is_managed(record))
                        {
                            record
                                .config
                                .as_object_mut()
                                .expect("hub config")
                                .remove("instructions");
                        }
                        ok(json!(records))
                    }
                    Err(err) => bad(&err),
                }
            }
            PostExtensions => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let kind = if payload["kind"].as_str() == Some("mcp") {
                    crate::extension_catalog::ExtensionKind::Mcp
                } else {
                    crate::extension_catalog::ExtensionKind::Skill
                };
                let scope = parse_extension_scope(payload["scope"].as_str().unwrap_or("user"));
                match self.controller.extensions.add_catalog(
                    kind,
                    payload["name"].as_str().unwrap_or(""),
                    payload["source"].as_str().unwrap_or(""),
                    scope,
                    payload["config"].clone(),
                ) {
                    Ok(record) => (201, serde_json::to_string(&record).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PutExtensionsIdConfig => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .extensions
                    .set_config(id, payload["config"].clone())
                {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            PostExtensionsIdInstall => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self.controller.extensions.install(
                    id,
                    payload["trusted"].as_bool().unwrap_or(false),
                    payload["note"].as_str().unwrap_or(""),
                ) {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            PostExtensionsIdEnable => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                match self
                    .controller
                    .extensions
                    .set_enabled(id, payload["enabled"].as_bool().unwrap_or(true))
                {
                    Ok(record) => ok(json!(record)),
                    Err(err) => bad(&err),
                }
            }
            PostExtensionsIdTest => {
                let id = &parts[2];
                match self.controller.extensions.test(id) {
                    Ok(result) => ok(json!(result)),
                    Err(err) => bad(&err),
                }
            }
            DeleteExtensionsId => {
                let id = &parts[2];
                match self.controller.extensions.remove(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
