use super::*;

impl Controller {
    /// Test the models endpoint and cache discovered models. This does not
    /// change the provider's default model or test inference.
    pub fn test_provider(&self, id: &str) -> Result<chat_model::ProviderProbe, String> {
        self.discover_provider_models(id, false, None)
    }

    /// Refresh the cached model list, replacing a default model that is no
    /// longer listed. This is an explicit discovery action, unlike Test.
    pub fn refresh_provider_models(&self, id: &str) -> Result<chat_model::ProviderProbe, String> {
        self.discover_provider_models(id, true, None)
    }

    pub(crate) fn discover_provider_models(
        &self,
        id: &str,
        refresh: bool,
        background: Option<&ProviderConfig>,
    ) -> Result<chat_model::ProviderProbe, String> {
        let provider = self
            .providers
            .get(id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("no provider {id}"))?;
        let oauth = provider.auth.oauth_preset().is_some();
        let mut account = None;
        let probe = if let Some(expected) = background {
            if &provider != expected
                || !provider.enabled
                || provider.auth.oauth_preset() != Some("codex")
            {
                return Err("Codex provider changed.".into());
            }
            let (tokens, sign_in) = self
                .providers
                .oauth_grant(expected, true, None, true)
                .map_err(|e| e.to_string())?;
            account = Some(sign_in);
            chat_model::probe_oauth(&self.providers, expected, &tokens)
        } else if oauth {
            let tokens = self
                .providers
                .oauth_credential(&provider)
                .map_err(|err| err.to_string())?;
            chat_model::probe_oauth(&self.providers, &provider, &tokens)
        } else {
            let secret = self
                .providers
                .resolve_secret(id)
                .map_err(|err| err.to_string())?;
            chat_model::probe(&provider, secret.as_deref())
        };
        if !probe.ok {
            return Ok(probe);
        }
        // Capability markers are operator settings, not discovered model IDs.
        let mut models: Vec<_> = probe
            .models
            .iter()
            .filter(|model| {
                refresh || (!model.trim().is_empty() && !model.starts_with("capability:"))
            })
            .cloned()
            .collect();
        if !refresh && models.is_empty() {
            return Ok(probe);
        }

        // Merge into the latest settings while excluding provider edits.
        // Do not hold this lock during the request or credential resolution.
        let lock = self
            .providers
            .oauth_lock(id)
            .map_err(|err| err.to_string())?;
        let _locked = lock
            .lock()
            .map_err(|_| "Could not lock provider settings.".to_string())?;
        let mut current = self
            .providers
            .get(id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("no provider {id}"))?;
        if account
            .as_ref()
            .is_some_and(|sign_in| current != provider || !self.providers.same_sign_in(id, sign_in))
            || current.endpoint != provider.endpoint
            || current.protocol != provider.protocol
            || current.auth != provider.auth
        {
            return Err("Provider connection settings changed. Try again.".to_string());
        }

        models.extend(
            current
                .models
                .iter()
                .filter(|model| model.starts_with("capability:"))
                .cloned(),
        );
        current.models = models;
        // Test fills gaps in model metadata. Only explicit refresh replaces
        // existing metadata for models described by the listing.
        for (model, window) in &probe.context_windows {
            if refresh {
                current.context_windows.insert(model.clone(), *window);
            } else {
                current
                    .context_windows
                    .entry(model.clone())
                    .or_insert(*window);
            }
        }
        for (model, modalities) in &probe.modalities {
            if refresh {
                current.modalities.insert(model.clone(), modalities.clone());
            } else {
                current
                    .modalities
                    .entry(model.clone())
                    .or_insert_with(|| modalities.clone());
            }
        }
        if oauth {
            current.model_source = Some(ModelSource::Provider);
        }
        let default = if refresh
            && !(oauth && current.model.trim().is_empty())
            && !probe.models.contains(&current.model)
        {
            probe.models.first().map(String::as_str)
        } else {
            None
        };
        self.providers
            .save_model_discovery(&current, default)
            .map_err(|err| format!("Could not save discovered models: {err}"))?;
        Ok(probe)
    }

    /// Pick the provider that should answer operator chat. An explicit
    /// provider wins; otherwise the orchestrator and project model routes are
    /// tried in order. A route's target model overrides the provider default.
    pub(crate) fn chat_provider(
        &self,
        project_id: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
    ) -> Option<ProviderConfig> {
        self.chat_targets(project_id, provider_id, route_key)
            .map(|(provider, _)| provider)
    }

    pub(crate) fn chat_targets(
        &self,
        project_id: &str,
        provider_id: Option<&str>,
        route_key: Option<&str>,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        if let Some(id) = provider_id {
            return self
                .explicit_model_provider(id)
                .filter(|provider| !provider.model.trim().is_empty())
                .map(|provider| (provider, Vec::new()));
        }
        let mut keys: Vec<&str> = Vec::new();
        if let Some(key) = route_key {
            keys.push(key);
        }
        keys.push("orchestrator");
        keys.push(project_id);
        self.routed_targets(project_id, &keys)
    }

    /// Get a provider for an explicit target that can supply its own model.
    fn explicit_model_provider(&self, id: &str) -> Option<ProviderConfig> {
        self.providers.get(id).ok().flatten().filter(|provider| {
            provider.enabled
                && (provider.auth.oauth_preset().is_some()
                    || matches!(
                        self.providers.auth_status(&provider.id),
                        Ok(AuthStatus::Present | AuthStatus::NotRequired)
                    ))
        })
    }

    pub(super) fn explicit_chat_target(
        &self,
        provider_id: Option<&str>,
        model: &str,
    ) -> Result<ProviderConfig, String> {
        let id = provider_id.ok_or("Select a provider for this model.")?;
        let mut provider = self
            .explicit_model_provider(id)
            .ok_or("The selected chat provider is not available.")?;
        if model.trim().is_empty()
            || model.starts_with("capability:")
            || model.contains(char::is_control)
            || (provider.auth.oauth_preset() == Some("codex") && model == "codex-auto-review")
            || (provider.model != model && !provider.models.iter().any(|id| id == model))
        {
            return Err("The selected provider does not offer this model for chat.".into());
        }
        provider.model = model.to_owned();
        Ok(provider)
    }

    pub(super) fn command_targets(
        &self,
        project_id: &str,
        binding: &str,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let Some(key) = binding.strip_prefix("route:") else {
            return self.chat_targets(project_id, Some(binding), None);
        };
        self.targets_for_route(project_id, key)
    }

    /// Queue the background title naming for a first operator chat turn.
    /// Every unmet condition skips silently: chat never waits on naming.
    pub(super) fn maybe_spawn_session_naming(&self, session_id: &str, excerpt: &str) {
        use crate::session_naming::NamingSkip;
        if self.naming_owner.get().is_none() {
            return;
        }
        let Ok(Some(session)) = self.sessions.get(session_id) else {
            self.naming_budget.record(NamingSkip::SessionNotEligible);
            return;
        };
        if session.title.is_some()
            || session.parent_id.is_some()
            || session.card_id.is_some()
            || session.is_auto_review()
        {
            self.naming_budget.record(NamingSkip::SessionNotEligible);
            return;
        }
        let Ok(settings) = self.board.project_settings(&session.project) else {
            self.naming_budget.record(NamingSkip::StorageError);
            return;
        };
        if !settings.session_naming_enabled {
            self.naming_budget.record(NamingSkip::ProjectOptOut);
            return;
        }
        if self.session_naming.get().model.is_none() {
            self.naming_budget.record(NamingSkip::NoModel);
            return;
        }
        crate::session_naming::spawn(self, session_id, excerpt);
    }

    /// Provider for an agent's card run: routes keyed by the card, then the
    /// agent's name, then the project, then the first usable provider.
    pub(crate) fn agent_provider(
        &self,
        project_id: &str,
        card_id: &str,
        agent: &str,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        self.routed_targets(project_id, &[card_id, agent, project_id])
    }

    pub(crate) fn phase_targets(
        &self,
        project: &str,
        target: &crate::model_routing::PhaseTarget,
        local_only: bool,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        use crate::model_routing::PhaseTarget;
        let (primary, fallbacks) = match target {
            PhaseTarget::Route { route } => {
                let route = self.routes.get(route).ok().flatten()?;
                if route.project_id.as_deref().is_some_and(|id| id != project) {
                    return None;
                }
                (route.primary, route.fallbacks)
            }
            PhaseTarget::Direct { provider_id, model } => (
                ModelTarget {
                    provider_id: provider_id.clone(),
                    model: model.clone(),
                },
                Vec::new(),
            ),
        };
        let mut targets = std::iter::once(primary).chain(fallbacks);
        let provider = targets.find_map(|target| {
            let mut provider = self.explicit_model_provider(&target.provider_id)?;
            if local_only && provider.kind != crate::provider_config::ProviderKind::Local
                || provider.endpoint.as_deref().is_none_or(str::is_empty)
            {
                return None;
            }
            provider.model = target.model;
            Some(provider)
        })?;
        Some((provider, targets.collect()))
    }

    pub(crate) fn validate_phase_targets<'a>(
        &self,
        project: Option<&str>,
        targets: impl IntoIterator<Item = &'a crate::model_routing::PhaseTarget>,
    ) -> Result<(), String> {
        use crate::model_routing::PhaseTarget;
        for target in targets {
            match target {
                PhaseTarget::Route { route } => {
                    let row = self
                        .routes
                        .get(route)
                        .map_err(|e| e.to_string())?
                        .ok_or("The selected model route does not exist.")?;
                    if row
                        .project_id
                        .as_deref()
                        .is_some_and(|scope| Some(scope) != project)
                    {
                        return Err("The selected model route is outside this scope.".into());
                    }
                }
                PhaseTarget::Direct { provider_id, model } => {
                    if model.trim().is_empty() || model.starts_with("capability:") {
                        return Err("Select a model for the phase.".into());
                    }
                    let provider = self
                        .providers
                        .get(provider_id)
                        .map_err(|e| e.to_string())?
                        .ok_or("The selected model provider does not exist.")?;
                    if provider.model != *model && !provider.models.contains(model) {
                        return Err("The selected provider does not list this model.".into());
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_agent_phase_targets(
        &self,
        agent: &crate::agents::AgentDefinition,
    ) -> Result<(), String> {
        let project = match &agent.scope {
            crate::agents::AgentScope::Global => None,
            crate::agents::AgentScope::Project(id) => Some(id.as_str()),
        };
        self.validate_phase_targets(
            project,
            agent.planner_model.iter().chain(&agent.editor_model),
        )
    }

    /// First usable route target among `keys`, in order; otherwise the first
    /// enabled, authenticated provider with a default model.
    fn routed_targets(
        &self,
        project_id: &str,
        keys: &[&str],
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let usable = |provider: &ProviderConfig| -> bool {
            provider.enabled
                && matches!(
                    self.providers.auth_status(&provider.id),
                    Ok(AuthStatus::Present) | Ok(AuthStatus::NotRequired)
                )
        };
        for key in keys.iter().copied().filter(|key| !key.is_empty()) {
            if let Some(targets) = self.targets_for_route(project_id, key) {
                return Some(targets);
            }
        }
        // No route: the controller picks a provider itself, as the UI says.
        // The first enabled, authenticated provider with a default model wins;
        // a route is only needed to choose between several.
        self.providers
            .list()
            .ok()?
            .into_iter()
            .find(|provider| usable(provider) && !provider.model.trim().is_empty())
            .map(|provider| (provider, Vec::new()))
    }

    fn targets_for_route(
        &self,
        project_id: &str,
        key: &str,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let route = self.routes.get(key).ok().flatten()?;
        if route
            .project_id
            .as_deref()
            .is_some_and(|id| id != project_id)
        {
            return None;
        }
        let mut targets = std::iter::once(route.primary).chain(route.fallbacks);
        let provider = targets.find_map(|target| {
            self.explicit_model_provider(&target.provider_id)
                .map(|mut provider| {
                    provider.model = target.model;
                    provider
                })
        })?;
        Some((provider, targets.collect()))
    }

    pub(crate) fn subagent_targets(
        &self,
        project: &str,
        agent: &crate::agents::AgentDefinition,
        policy: crate::agent::ProjectPolicy,
    ) -> Option<(ProviderConfig, Vec<ModelTarget>)> {
        let usable = |provider: &ProviderConfig| {
            (!(policy.offline || policy.local_only)
                || provider.kind == crate::provider_config::ProviderKind::Local)
                && provider.enabled
                && provider
                    .endpoint
                    .as_deref()
                    .is_some_and(|url| !url.trim().is_empty())
                && matches!(
                    self.providers.auth_status(&provider.id),
                    Ok(AuthStatus::Present | AuthStatus::NotRequired)
                )
        };
        let model = agent.model.trim();
        let key = model.strip_prefix("route:").unwrap_or(if model.is_empty() {
            &agent.name
        } else {
            model
        });
        if let Some(route) = self
            .routes
            .get(key)
            .ok()
            .flatten()
            .filter(|route| route.project_id.as_deref().is_none_or(|id| id == project))
        {
            let mut targets = std::iter::once(route.primary).chain(route.fallbacks);
            let provider = targets.find_map(|target| {
                let mut provider = self
                    .providers
                    .get(&target.provider_id)
                    .ok()
                    .flatten()
                    .filter(|provider| {
                        usable(provider)
                            || (provider.enabled
                                && provider.auth.oauth_preset().is_some()
                                && (!(policy.offline || policy.local_only)
                                    || provider.kind
                                        == crate::provider_config::ProviderKind::Local))
                    })?;
                provider.model = target.model;
                Some(provider)
            })?;
            return Some((provider, targets.collect()));
        }
        if model.starts_with("route:") {
            return None;
        }
        let providers = self.providers.list().ok()?;
        let provider = providers
            .into_iter()
            .filter(&usable)
            .find_map(|mut provider| {
                if model.is_empty() || provider.id == model || provider.model == model {
                    return (!provider.model.trim().is_empty()).then_some(provider);
                }
                let model_id = model
                    .strip_prefix(&format!("{}/", provider.id))
                    .or_else(|| {
                        provider
                            .models
                            .iter()
                            .any(|id| id == model)
                            .then_some(model)
                    })?;
                provider.model = model_id.to_string();
                Some(provider)
            })?;
        Some((provider, Vec::new()))
    }
}
