use super::*;

impl Api {
    pub(super) fn handle_providers(
        &self,
        operation: crate::server::routes::Providers,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Providers::*;
        let routes::Call { parts, body, .. } = *call;
        match operation {
            GetProvidersPresets => ok(json!(crate::provider_presets::presets())),
            GetProvidersPresetsOauth => ok(json!(crate::provider_presets::oauth_flows())),
            GetProviders => match self.controller.providers.list() {
                Ok(providers) => ok(json!(providers
                    .iter()
                    .map(provider_view)
                    .collect::<Vec<_>>())),
                Err(err) => bad(&err.to_string()),
            },
            PostProviders => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let auth = match parse_auth_source(&payload["auth"], Some(&self.controller.secrets))
                {
                    Ok(auth) => auth,
                    Err(err) => return bad(&err),
                };
                let kind = if payload["kind"].as_str() == Some("local") {
                    crate::provider_config::ProviderKind::Local
                } else {
                    crate::provider_config::ProviderKind::Hosted
                };
                use crate::provider_config::ProviderProtocol;
                let protocol = match payload["protocol"].as_str() {
                    Some("anthropic") => ProviderProtocol::Anthropic,
                    Some("gemini") => ProviderProtocol::Gemini,
                    _ => ProviderProtocol::OpenAI,
                };
                // The same six request settings a PUT carries. A value of the
                // wrong type is refused here, and an invalid one is refused by
                // the store before the record is written; the create-time
                // discovery probe then runs with the settings applied.
                let settings: crate::provider_config::ProviderRequestSettings =
                    match serde_json::from_value(payload.clone()) {
                        Ok(settings) => settings,
                        Err(err) => return bad(&err.to_string()),
                    };
                match self.controller.providers.create_with_request_settings(
                    payload["name"].as_str().unwrap_or(""),
                    kind,
                    payload["model"].as_str().unwrap_or(""),
                    payload["endpoint"].as_str(),
                    auth,
                    protocol,
                    settings,
                ) {
                    Ok(provider) => {
                        let _ = self.controller.refresh_provider_models(&provider.id);
                        let saved = self
                            .controller
                            .providers
                            .get(&provider.id)
                            .ok()
                            .flatten()
                            .unwrap_or(provider);
                        (201, provider_view(&saved).to_string())
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutProvidersId => {
                let id = &parts[2];
                let mut payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                if !payload.is_object() {
                    return bad("expected a provider object");
                }
                if payload["id"].is_null() {
                    payload["id"] = json!(id);
                }
                if payload["id"].as_str() != Some(id) {
                    return bad("provider ID does not match the request path");
                }
                let lock = match self.controller.providers.oauth_lock(id) {
                    Ok(lock) => lock,
                    Err(err) => return bad(&err.to_string()),
                };
                let Ok(_locked) = lock.lock() else {
                    return bad("Could not lock provider settings.");
                };
                // Older clients keep the discovered model metadata they omit.
                let existing = match self.controller.providers.get(id) {
                    Ok(existing) => existing,
                    Err(err) => return bad(&err.to_string()),
                };
                if let Some(existing) = existing.as_ref() {
                    // Catalogue provenance is recorded only by the controller.
                    payload["model_source"] = json!(existing.model_source);
                    if payload.get("context_windows").is_none() {
                        payload["context_windows"] = json!(existing.context_windows);
                    }
                    if payload.get("modalities").is_none() {
                        payload["modalities"] = json!(existing.modalities);
                    }
                    if payload.get("models_dev_provider").is_none() {
                        payload["models_dev_provider"] = json!(existing.models_dev_provider);
                    }
                    // Operator request settings: an omitted field keeps the stored
                    // value, so a partial PUT cannot silently reset them. Send an
                    // explicit null/empty object to clear one.
                    if payload.get("headers").is_none() {
                        payload["headers"] = json!(existing.headers);
                    }
                    if payload.get("request_timeout_secs").is_none() {
                        payload["request_timeout_secs"] = json!(existing.request_timeout_secs);
                    }
                    if payload.get("max_retries").is_none() {
                        payload["max_retries"] = json!(existing.max_retries);
                    }
                    if payload.get("retry_base_delay_ms").is_none() {
                        payload["retry_base_delay_ms"] = json!(existing.retry_base_delay_ms);
                    }
                    if payload.get("reasoning_effort").is_none() {
                        payload["reasoning_effort"] = json!(existing.reasoning_effort);
                    }
                    if payload.get("tls_skip_verify").is_none() {
                        payload["tls_skip_verify"] = json!(existing.tls_skip_verify);
                    }
                }
                let requested_auth = payload["auth"]["type"].as_str().unwrap_or("");
                if let Some(existing) = existing.filter(|p| p.auth.oauth_preset().is_some()) {
                    if payload["endpoint"].as_str() != existing.endpoint.as_deref()
                        || payload["protocol"] != json!(existing.protocol)
                        || payload["kind"] != json!(existing.kind)
                        || !matches!(requested_auth, "oauth" | "antigravity")
                    {
                        return bad(
                            "OAuth provider kind, endpoint, protocol and sign-in type cannot change",
                        );
                    }
                    // Preserve the controller-owned sign-in. Never accept a
                    // credential or routing context resubmitted by a client.
                    payload["auth"] = json!(existing.auth);
                } else if matches!(requested_auth, "oauth" | "antigravity") {
                    return bad("use provider sign-in to connect an OAuth provider");
                } else {
                    payload["model_source"] = Value::Null;
                }
                let config: crate::provider_config::ProviderConfig =
                    match serde_json::from_value(payload) {
                        Ok(config) => config,
                        Err(err) => return bad(&err.to_string()),
                    };
                match self.controller.providers.upsert(&config) {
                    Ok(provider) => ok(provider_view(&provider)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteProvidersId => {
                let id = &parts[2];
                let revocation = self
                    .controller
                    .providers
                    .get(id)
                    .ok()
                    .flatten()
                    .filter(|provider| provider.auth.oauth_preset().is_some())
                    .and_then(|_| {
                        self.provider_sign_ins
                            .sign_out(&self.controller.providers, id)
                            .ok()
                    });
                match self.controller.providers.delete(id) {
                    Ok(()) => {
                        let mut body = json!({"id": id, "deleted": true});
                        if let Some(revocation) = revocation {
                            body["sign_out"] = revocation;
                        }
                        ok(body)
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProvidersIdAuth => {
                let id = &parts[2];
                match self.controller.providers.auth_status(id) {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProvidersIdModels => {
                let id = &parts[2];
                match self.controller.providers.get(id) {
                    Ok(Some(provider)) => ok(json!(provider.models)),
                    Ok(None) => not_found(id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProvidersIdModelsRefresh => {
                let id = &parts[2];
                match self.controller.refresh_provider_models(id) {
                    Ok(probe) => {
                        let models = self
                            .controller
                            .providers
                            .get(id)
                            .ok()
                            .flatten()
                            .map(|provider| provider.models)
                            .unwrap_or_default();
                        ok(json!({
                            "id": id, "ok": probe.ok, "status": probe.status,
                            "models": models, "error": probe.error
                        }))
                    }
                    Err(err) => bad(&err),
                }
            }
            PostProvidersIdTest => {
                let id = &parts[2];
                match self.controller.test_provider(id) {
                    Ok(probe) => {
                        let status = self.controller.providers.auth_status(id).unwrap_or(
                            crate::provider_config::AuthStatus::Missing {
                                source: "unknown".to_string(),
                            },
                        );
                        ok(json!({
                            "id": id, "ok": probe.ok, "status": probe.status,
                            "auth": status, "models": probe.models, "error": probe.error
                        }))
                    }
                    Err(err) => bad(&err),
                }
            }
            GetProvidersIdSecret => {
                let id = &parts[2];
                match self.controller.providers.legacy_secret_status(id) {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutProvidersIdSecret => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .providers
                    .set_legacy_secret(id, payload["value"].as_str().unwrap_or(""))
                {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProvidersIdSecretRotate => {
                let id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .providers
                    .rotate_legacy_secret(id, payload["value"].as_str().unwrap_or(""))
                {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            DeleteProvidersIdSecret => {
                let id = &parts[2];
                match self.controller.providers.remove_legacy_secret(id) {
                    Ok(status) => ok(json!(status)),
                    Err(err) => bad(&err.to_string()),
                }
            }
        }
    }
}
