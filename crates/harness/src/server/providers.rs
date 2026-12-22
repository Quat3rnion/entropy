use super::*;

impl Api {
    pub(super) fn handle_providers(
        &self,
        operation: crate::server::routes::Providers,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Providers::*;
        let routes::Call {
            parts, body, token, ..
        } = *call;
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
                        // 5.17: the create-time discovery probe reports what it found instead of
                        // being discarded. A failed probe, a valid empty catalogue and a successful
                        // discovery are distinct outcomes for the client; the provider is saved
                        // either way and stays editable. probe.error never carries the credential.
                        let discovery = match self.controller.refresh_provider_models(&provider.id)
                        {
                            Ok(probe) => {
                                // An upstream error body can contain private data even
                                // after credential masking. Report only the outcome.
                                let error = (!probe.ok).then(|| match probe.status {
                                    0 => "Could not reach the models endpoint".to_owned(),
                                    200..=299 => "The model catalog could not be read".to_owned(),
                                    status => format!("The models endpoint returned HTTP {status}"),
                                });
                                json!({
                                    "ok": probe.ok, "status": probe.status,
                                    "models": probe.models, "error": error
                                })
                            }
                            Err(_) => json!({
                                "ok": false, "status": 0, "models": [],
                                "error": "Check the provider settings and credentials"
                            }),
                        };
                        let saved = self
                            .controller
                            .providers
                            .get(&provider.id)
                            .ok()
                            .flatten()
                            .unwrap_or(provider);
                        let mut view = provider_view(&saved);
                        view["discovery"] = discovery;
                        (201, view.to_string())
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
                let requested_auth = payload["auth"]["type"].as_str().unwrap_or("").to_string();
                // A read record names a stored key without its ciphertext.
                if requested_auth == "inline"
                    && payload["auth"]["value"].is_null()
                    && (payload["auth"]["secret"].is_null()
                        || payload["auth"]["secret"] == json!({"stored":true}))
                {
                    if let Some(stored @ crate::provider_config::AuthSource::Inline { .. }) =
                        existing.as_ref().map(|p| &p.auth)
                    {
                        payload["auth"] = json!(stored);
                    }
                }
                // In-place inline key replacement (t_7b4ebcbb, review
                // t_d6939ebe): a plaintext `value` is encrypted here and written
                // as an auth-only UPDATE, so the record keeps its id, its
                // model-route references, its protocol, its model settings, its
                // enabled state and its metadata. A replace that also changes a
                // setting is refused and a stale blob cannot restore a rotated
                // key. An OAuth provider keeps its controller-owned sign-in.
                let replacing_key = requested_auth == "inline"
                    && payload["auth"]["value"].is_string()
                    && !existing
                        .as_ref()
                        .is_some_and(|p| p.auth.oauth_preset().is_some());
                if replacing_key {
                    let stored = match &existing {
                        Some(stored) => stored,
                        None => return not_found(id),
                    };
                    // The replacement is conditioned on the stored record: every
                    // managed field the body carries must match, so a key can
                    // never be paired with a changed setting.
                    let mut changed = Vec::new();
                    for (field, current) in [
                        ("name", json!(stored.name)),
                        ("kind", json!(stored.kind)),
                        ("model", json!(stored.model)),
                        ("endpoint", json!(stored.endpoint)),
                        ("protocol", json!(stored.protocol)),
                        ("models", json!(stored.models)),
                        ("enabled", json!(stored.enabled)),
                        ("headers", json!(stored.headers)),
                        ("request_timeout_secs", json!(stored.request_timeout_secs)),
                        ("max_retries", json!(stored.max_retries)),
                        ("retry_base_delay_ms", json!(stored.retry_base_delay_ms)),
                        ("reasoning_effort", json!(stored.reasoning_effort)),
                        ("tls_skip_verify", json!(stored.tls_skip_verify)),
                        ("context_windows", json!(stored.context_windows)),
                        ("modalities", json!(stored.modalities)),
                        ("models_dev_provider", json!(stored.models_dev_provider)),
                    ] {
                        if let Some(value) = payload.get(field) {
                            if *value != current {
                                changed.push(field);
                            }
                        }
                    }
                    if !changed.is_empty() {
                        return conflict(&format!(
                            "Replacing the key changes only the credential; {} must stay unchanged. Save those settings separately.",
                            changed.join(", ")
                        ));
                    }
                    let auth =
                        match parse_auth_source(&payload["auth"], Some(&self.controller.secrets)) {
                            Ok(auth) => auth,
                            Err(err) => return bad(&err),
                        };
                    match self.controller.providers.replace_auth(id, auth) {
                        Ok(provider) => return ok(provider_view(&provider)),
                        Err(crate::provider_config::ProviderError::NotFound(_)) => {
                            return not_found(id);
                        }
                        Err(err) => return bad(&err.to_string()),
                    }
                } else if requested_auth == "inline" && payload["auth"]["secret"].is_object() {
                    // A record read before a rotation must not silently restore
                    // the old key; the unchanged blob still passes for the
                    // settings and toggle flows.
                    if let Some(crate::provider_config::AuthSource::Inline { secret }) =
                        existing.as_ref().map(|p| &p.auth)
                    {
                        if payload["auth"]["secret"] != json!(secret) {
                            return conflict("The stored key changed since this record was read. Read the provider again and try again.");
                        }
                    }
                }
                if let Some(existing) = existing.filter(|p| p.auth.oauth_preset().is_some()) {
                    if payload["endpoint"].as_str() != existing.endpoint.as_deref()
                        || payload["protocol"] != json!(existing.protocol)
                        || payload["kind"] != json!(existing.kind)
                        || !matches!(requested_auth.as_str(), "oauth" | "antigravity")
                    {
                        return bad(
                            "OAuth provider kind, endpoint, protocol and sign-in type cannot change",
                        );
                    }
                    // Preserve the controller-owned sign-in. Never accept a
                    // credential or routing context resubmitted by a client.
                    payload["auth"] = json!(existing.auth);
                } else if matches!(requested_auth.as_str(), "oauth" | "antigravity") {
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
