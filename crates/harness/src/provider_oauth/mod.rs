//! Controller-owned provider authorization. Attempts expire in memory and are
//! never replayed after a restart. Only public progress leaves the controller.
mod grant;
pub(crate) mod inference;
mod spec;

use crate::auth::{AuthStore, Role};
use crate::pricing::Pricing;
use crate::provider_config::{
    AuthSource, ModelSource, ProviderConfig, ProviderKind, ProviderStore,
};
use crate::provider_presets::{self, AuthFlow};
use crate::secret_store::EncryptedSecret;
use grant::{browser_url, challenge, random, Poll};
pub(crate) use grant::{jwt, Tokens, Transport};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spec::Flow;
pub(crate) use spec::Spec;
pub(crate) use spec::Vendor;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

pub const CALLBACK: &str = "/api/providers/oauth/callback";
const BROWSER_TTL: Duration = Duration::from_secs(300);
const FORGET_AFTER: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: usize = 32;

pub(crate) fn use_mock(store: &ProviderStore, origin: &str) {
    let origin = browser_url(origin).expect("valid loopback OAuth mock URL");
    assert!(
        origin.scheme() == "http"
            && matches!(origin.host_str(), Some("127.0.0.1" | "[::1]"))
            && origin.path() == "/"
            && origin.query().is_none()
            && origin.fragment().is_none()
    );
    assert!(store.oauth_transport.mock_origin.set(origin).is_ok());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SignInKind {
    pub unofficial: bool,
    pub registered_app: bool,
    pub paste_code: bool,
    /// False when a completed sign-in can never add a provider: no supported
    /// models endpoint and no exact models.dev fallback. The panel must not
    /// offer such a sign-in as working (t_1ccc9771).
    pub models_available: bool,
}

pub(crate) fn sign_in_kind(preset: &str) -> Option<SignInKind> {
    let spec = Spec::get(preset)?;
    Some(SignInKind {
        unofficial: spec.unofficial(),
        registered_app: spec.registration(),
        paste_code: matches!(spec.flow, Flow::Browser { paste: Some(_), .. }),
        models_available: spec.catalogue_available(),
    })
}

pub(crate) fn metadata(preset: &str) -> Option<AuthFlow> {
    Spec::get(preset).map(Spec::metadata)
}

pub(crate) fn endpoint_allowed(store: &ProviderStore, provider: &ProviderConfig) -> bool {
    let (Some(preset), Some(endpoint)) =
        (provider.auth.oauth_preset(), provider.endpoint.as_deref())
    else {
        return false;
    };
    if provider.kind != ProviderKind::Hosted
        || !Spec::get(preset).is_some_and(|spec| spec.protocol == provider.protocol)
    {
        return false;
    }
    // This test-only case is enabled on this controller instance, not by an HTTP request.
    if store
        .oauth_transport
        .mock_origin
        .get()
        .is_some_and(|mock| endpoint == mock.as_str().trim_end_matches('/'))
    {
        return true;
    }
    if preset == "antigravity" {
        return matches!(
            endpoint.trim_end_matches('/'),
            "https://cloudcode-pa.googleapis.com"
                | "https://daily-cloudcode-pa.sandbox.googleapis.com"
                | "https://autopush-cloudcode-pa.sandbox.googleapis.com"
        );
    }
    let Some(p) = provider_presets::get(preset) else {
        return false;
    };
    if preset == "entra" {
        let Some(resource) = endpoint
            .strip_prefix("https://")
            .and_then(|e| e.strip_suffix(".openai.azure.com/openai/v1"))
        else {
            return false;
        };
        return label(Some(resource), 63, "").is_ok();
    }
    endpoint == p.base_url
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Error {
    Input(&'static str),
    Storage,
    Network,
    Protocol,
    Rejected,
    NoModels,
    Expired,
    Denied,
    Cancelled,
    Missing,
    State,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Input(message) => message,
            Self::Storage => "The controller could not save the provider sign-in.",
            Self::Network => "The controller could not reach the sign-in service.",
            Self::Protocol => "The sign-in service returned an invalid response.",
            Self::Rejected => "The sign-in service rejected the request.",
            Self::NoModels => {
                "Sign-in succeeded, but no chat model catalogue is available. No provider was added."
            }
            Self::Expired => "Sign-in expired. Sign in again.",
            Self::Denied => "The provider did not approve sign-in.",
            Self::Cancelled => "Sign-in was cancelled.",
            Self::Missing => "No active sign-in was found.",
            Self::State => "The redirect does not match this sign-in.",
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct AppInput {
    client_id: String,
    client_secret: Option<String>,
    tenant: Option<String>,
    redirect_uri: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RegisteredApp {
    client_id: String,
    client_secret: Option<EncryptedSecret>,
    tenant: Option<String>,
    redirect_uri: Option<String>,
}

pub(crate) struct ClientRegistration {
    client_id: String,
    client_secret: Option<String>,
    tenant: Option<String>,
    redirect_uri: Option<String>,
}

impl ClientRegistration {
    pub(crate) fn load(store: &ProviderStore, id: &str, spec: Spec) -> Result<Self, Error> {
        if spec.registration() {
            let app = store
                .oauth_app(id)?
                .ok_or(Error::Input("Register an OAuth app first."))?;
            Ok(Self {
                client_id: app.client_id,
                client_secret: app
                    .client_secret
                    .as_ref()
                    .map(|secret| store.open_oauth_secret(secret))
                    .transpose()?,
                tenant: app.tenant,
                redirect_uri: app.redirect_uri,
            })
        } else {
            Ok(Self {
                client_id: spec.client.into(),
                client_secret: spec.installed_app_secret.map(str::to_string),
                tenant: None,
                redirect_uri: None,
            })
        }
    }
}

pub(crate) fn configure(
    store: &ProviderStore,
    preset: &str,
    input: AppInput,
) -> Result<Value, Error> {
    let spec = Spec::get(preset)
        .filter(|spec| spec.registration())
        .ok_or(Error::Input(
            "This preset does not use an operator-registered OAuth app.",
        ))?;
    let id = input.client_id.trim();
    if id.is_empty()
        || id.len() > 256
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(Error::Input(
            "Enter the client ID from your OAuth app registration.",
        ));
    }
    let tenant = match spec.vendor {
        Vendor::Entra => Some(
            uuid::Uuid::parse_str(input.tenant.as_deref().unwrap_or_default().trim())
                .map_err(|_| Error::Input("Enter the Microsoft Entra tenant ID (UUID)."))?
                .to_string(),
        ),
        _ => None,
    };
    let redirect_uri = match spec.vendor {
        Vendor::Vertex => Some(
            controller_callback(input.redirect_uri.as_deref().unwrap_or_default())?.to_string(),
        ),
        _ => None,
    };
    let client_secret = match input
        .client_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(secret) if secret.len() <= 4096 && !secret.bytes().any(|b| b.is_ascii_control()) => {
            Some(store.seal_oauth_secret(secret)?)
        }
        Some(_) => return Err(Error::Input("The client secret is not valid.")),
        None => store
            .oauth_app(preset)?
            .filter(|old| old.client_id == id)
            .and_then(|old| old.client_secret),
    };
    store.save_oauth_app(
        preset,
        &RegisteredApp {
            client_id: id.into(),
            client_secret,
            tenant,
            redirect_uri,
        },
    )?;
    Ok(json!({"configured": true}))
}

pub(crate) fn settings(store: &ProviderStore) -> Result<Value, Error> {
    let mut apps = serde_json::Map::new();
    for id in ["hugging_face", "entra", "google_vertex"] {
        apps.insert(id.into(), json!(store.oauth_app(id)?.is_some()));
    }
    Ok(json!({"apps": apps, "allow_claude": store.claude_oauth_allowed()?}))
}

#[derive(Deserialize)]
pub(crate) struct Start {
    preset: String,
    name: Option<String>,
    resource: Option<String>,
    project: Option<String>,
    provider_id: Option<String>,
    callback_uri: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Caller {
    pub(crate) principal: String,
    pub(crate) session: String,
    pub(crate) auth: Arc<AuthStore>,
}

impl Caller {
    fn allowed(&self) -> bool {
        self.auth
            .session(&self.session)
            .ok()
            .flatten()
            .is_some_and(|p| p.id == self.principal && p.role >= Role::Operator)
    }
}

#[derive(Clone)]
struct Target {
    preset: String,
    name: String,
    endpoint: String,
    project: Option<String>,
    existing: Option<String>,
}

impl Target {
    fn from_input(store: &ProviderStore, input: &Start, spec: Spec) -> Result<Self, Error> {
        let preset = provider_presets::get(&input.preset)
            .ok_or(Error::Input("Select a provider sign-in preset."))?;
        if let Some(id) = &input.provider_id {
            let existing = store
                .get(id)
                .map_err(|_| Error::Storage)?
                .ok_or(Error::Missing)?;
            let (configured, project) = match existing.auth {
                AuthSource::OAuth { preset, context } => (preset, context),
                AuthSource::Antigravity { .. } if spec.vendor == Vendor::Gemini => {
                    (input.preset.clone(), None)
                }
                _ => {
                    return Err(Error::Input(
                        "This provider is not set up for this sign-in.",
                    ))
                }
            };
            if configured != input.preset {
                return Err(Error::Input(
                    "This provider uses a different sign-in preset.",
                ));
            }
            return Ok(Self {
                preset: configured,
                name: existing.name,
                endpoint: if spec.vendor == Vendor::Gemini {
                    preset.base_url.into()
                } else {
                    existing.endpoint.ok_or(Error::Protocol)?
                },
                project,
                existing: Some(existing.id),
            });
        }
        let name = input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(preset.name);
        if name.len() > 250 || name.contains(char::is_control) {
            return Err(Error::Input("Enter a valid provider name."));
        }
        let endpoint = if spec.vendor == Vendor::Entra {
            let resource = label(
                input.resource.as_deref(),
                63,
                "Enter the Azure OpenAI resource name.",
            )?;
            preset.base_url.replace("<resource>", resource)
        } else {
            preset.base_url.into()
        };
        let project = match spec.vendor {
            Vendor::Vertex => Some(
                label(
                    input.project.as_deref(),
                    63,
                    "Enter the Google Cloud project ID.",
                )?
                .into(),
            ),
            Vendor::Gemini
                if input
                    .project
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty()) =>
            {
                Some(
                    label(
                        input.project.as_deref(),
                        63,
                        "Enter the Google Cloud project ID.",
                    )?
                    .into(),
                )
            }
            _ => None,
        };
        Ok(Self {
            preset: input.preset.clone(),
            name: name.into(),
            endpoint,
            project,
            existing: None,
        })
    }

    fn discover(
        &self,
        store: &ProviderStore,
        pricing: &Pricing,
        spec: Spec,
        tokens: &Tokens,
    ) -> Result<ProviderConfig, Error> {
        let mut provider = ProviderConfig {
            id: format!("prv-{}", uuid::Uuid::new_v4()),
            name: self.name.clone(),
            kind: ProviderKind::Hosted,
            model: String::new(),
            endpoint: Some(self.endpoint.clone()),
            auth: self.auth(),
            protocol: spec.protocol,
            models: Vec::new(),
            model_source: None,
            context_windows: Default::default(),
            modalities: Default::default(),
            models_dev_provider: None,
            enabled: true,
            headers: Default::default(),
            request_timeout_secs: None,
            // Sign-in services answer 429 and 529 often.
            max_retries: Some(2),
            retry_base_delay_ms: None,
            reasoning_effort: Default::default(),
            tls_skip_verify: false,
        };
        let probe = crate::chat_model::probe_oauth(store, &provider, tokens);
        if !probe.models.is_empty() {
            provider.models = probe.models;
            provider.context_windows = probe.context_windows;
            provider.modalities = probe.modalities;
            provider.model_source = Some(ModelSource::Provider);
        } else if let Some(key) = spec.models_dev_key() {
            provider.models = pricing.cached_chat_models(key);
            provider.models.retain(|id| tokens.absent_from(id));
            // Vertex serves Gemini here, not other publishers' Model Garden
            // APIs. Do not advertise IDs this adapter cannot address.
            if spec.vendor == Vendor::Vertex {
                provider.models.retain(|id| id.starts_with("gemini-"));
            }
            provider.model_source = Some(ModelSource::ModelsDev);
        }
        if provider.models.is_empty() {
            return Err(Error::NoModels);
        }
        Ok(provider)
    }

    fn auth(&self) -> AuthSource {
        AuthSource::OAuth {
            preset: self.preset.clone(),
            context: self.project.clone(),
        }
    }
}

fn label<'a>(input: Option<&'a str>, max: usize, message: &'static str) -> Result<&'a str, Error> {
    let label = input.unwrap_or_default().trim();
    if label.is_empty()
        || label.len() > max
        || label.starts_with('-')
        || label.ends_with('-')
        || !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(Error::Input(message));
    }
    Ok(label)
}

struct Browser {
    state: String,
    verifier: String,
    redirect: Url,
    paste_code: bool,
    start_url: Url,
}

impl Browser {
    fn new(
        spec: Spec,
        registration: &ClientRegistration,
        callback: Option<&str>,
    ) -> Result<Self, Error> {
        let Flow::Browser { authorize, paste } = spec.flow else {
            return Err(Error::Protocol);
        };
        let state = random();
        let verifier = random();
        let redirect = match paste {
            Some(destination) => browser_url(destination)?,
            None => controller_callback(
                registration
                    .redirect_uri
                    .as_deref()
                    .or(callback)
                    .unwrap_or_default(),
            )?,
        };
        let mut start_url = browser_url(authorize)?;
        if spec.vendor == Vendor::Router {
            // This vendor sends only `code`; embed our state in its callback.
            let mut tagged = redirect.clone();
            tagged.query_pairs_mut().append_pair("state", &state);
            start_url
                .query_pairs_mut()
                .append_pair("callback_url", tagged.as_str());
        } else {
            let mut params = start_url.query_pairs_mut();
            params
                .append_pair("client_id", &registration.client_id)
                .append_pair("redirect_uri", redirect.as_str())
                .append_pair("response_type", "code")
                .append_pair("scope", spec.scope)
                .append_pair("state", &state);
            match spec.vendor {
                Vendor::Claude => {
                    params.append_pair("code", "true");
                }
                Vendor::Gemini | Vendor::Vertex => {
                    params
                        .append_pair("access_type", "offline")
                        .append_pair("prompt", "consent");
                }
                _ => {}
            }
        }
        start_url
            .query_pairs_mut()
            .append_pair("code_challenge", &challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
        Ok(Self {
            state,
            verifier,
            redirect,
            paste_code: paste.is_some(),
            start_url,
        })
    }
}

fn controller_callback(text: &str) -> Result<Url, Error> {
    let message = Error::Input(
        "Use the controller callback URL over HTTPS (HTTP is allowed only on localhost).",
    );
    let url = browser_url(text).map_err(|_| message)?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.path() != CALLBACK
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.scheme() != "https" && !loopback)
    {
        return Err(message);
    }
    Ok(url)
}

enum Progress {
    Starting,
    Device {
        user_code: String,
        url: Url,
        interval: Duration,
        /// The vendor answered slow_down at least once; the panel says so
        /// instead of letting a growing interval look like normal pacing.
        slowed: bool,
    },
    Browser(Box<Browser>),
    Exchanging,
    Complete {
        provider_id: String,
        catalogue: Option<(ModelSource, Vec<String>)>,
    },
    Failed(Error),
}

struct Attempt {
    principal: String,
    caller: Option<Caller>,
    target: Target,
    spec: Spec,
    registration: Option<ClientRegistration>,
    deadline: Instant,
    progress: Progress,
}

impl Attempt {
    fn expire(&mut self) {
        if Instant::now() >= self.deadline
            && !matches!(
                self.progress,
                Progress::Complete { .. } | Progress::Failed(_)
            )
        {
            self.finish(Err(Error::Expired));
        }
    }

    fn finish(&mut self, result: Result<ProviderConfig, Error>) {
        self.registration = None;
        self.caller = None;
        self.progress = match result {
            Ok(provider) => Progress::Complete {
                provider_id: provider.id,
                catalogue: provider
                    .model_source
                    .map(|source| (source, provider.models)),
            },
            Err(error) => Progress::Failed(error),
        };
    }

    fn view(&self, id: &str) -> Value {
        let mut value = match &self.progress {
            Progress::Starting | Progress::Exchanging => json!({"status":"pending"}),
            Progress::Device {
                user_code,
                url,
                interval,
                slowed,
            } => {
                let mut device = json!({
                    "status":"pending", "method":"device", "user_code":user_code, "verification_url":url.as_str(),
                    "interval":interval.as_secs(),
                });
                if *slowed {
                    device["slow_down"] = json!(true);
                }
                device
            }
            Progress::Browser(browser) => json!({
                "status":"pending", "method":"pkce", "authorize_url":browser.start_url.as_str(),
                "paste_code":browser.paste_code,
            }),
            Progress::Complete {
                provider_id,
                catalogue,
            } => {
                let mut complete = json!({"status":"complete", "provider_id":provider_id});
                if let Some((source, models)) = catalogue {
                    complete["model_source"] = json!(source);
                    complete["models"] = json!(models);
                }
                complete
            }
            Progress::Failed(err) => json!({
                "status": match err {
                    Error::Expired => "expired",
                    Error::Denied => "denied",
                    Error::Cancelled => "cancelled",
                    _ => "failed",
                },
                "message": err.to_string(),
            }),
        };
        value["id"] = json!(id);
        value
    }
}

#[derive(Default)]
pub(crate) struct Attempts(Mutex<HashMap<String, Attempt>>);

impl Attempts {
    pub(crate) fn has_pending(&self) -> bool {
        self.0.lock().is_ok_and(|rows| {
            let now = Instant::now();
            rows.values().any(|row| {
                row.deadline > now
                    && !matches!(
                        row.progress,
                        Progress::Complete { .. } | Progress::Failed(_)
                    )
            })
        })
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        store: Arc<ProviderStore>,
        pricing: Arc<Pricing>,
        caller: Caller,
        input: Start,
    ) -> Result<Value, Error> {
        let spec = Spec::get(&input.preset)
            .filter(|spec| spec.vendor != Vendor::Antigravity)
            .ok_or(Error::Input("Select a provider sign-in preset."))?;
        if spec.vendor == Vendor::Claude && !store.claude_oauth_allowed()? {
            return Err(Error::Input("Unofficial Claude sign-in is off. Read Anthropic's terms in Provider sign-in settings."));
        }
        let target = Target::from_input(&store, &input, spec)?;
        let registration = ClientRegistration::load(&store, &input.preset, spec)?;
        let id = random();
        {
            let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
            let now = Instant::now();
            rows.retain(|_, row| row.deadline + FORGET_AFTER > now);
            for attempt in rows.values_mut() {
                attempt.expire();
            }
            if rows
                .values()
                .filter(|row| {
                    !matches!(
                        row.progress,
                        Progress::Complete { .. } | Progress::Failed(_)
                    )
                })
                .count()
                >= MAX_ATTEMPTS
                || rows.len() >= MAX_ATTEMPTS * 4
            {
                return Err(Error::Input(
                    "Too many sign-ins are in progress. Try again shortly.",
                ));
            }
            if target.existing.is_some()
                && rows.values().any(|row| {
                    row.target.existing == target.existing
                        && !matches!(
                            row.progress,
                            Progress::Complete { .. } | Progress::Failed(_)
                        )
                })
            {
                return Err(Error::Input(
                    "Sign-in is already in progress for this provider.",
                ));
            }
            rows.insert(
                id.clone(),
                Attempt {
                    principal: caller.principal.clone(),
                    caller: Some(caller.clone()),
                    target: target.clone(),
                    spec,
                    registration: None,
                    deadline: now + BROWSER_TTL,
                    progress: Progress::Starting,
                },
            );
        }
        match spec.flow {
            Flow::Browser { .. } => {
                match Browser::new(spec, &registration, input.callback_uri.as_deref()) {
                    Ok(browser) => {
                        let attempts = Arc::downgrade(self);
                        let expiring = id.clone();
                        std::thread::Builder::new()
                            .name("provider-sign-in-expiry".into())
                            .spawn(move || {
                                std::thread::sleep(BROWSER_TTL);
                                if let Some(locked) = attempts.upgrade() {
                                    if let Ok(mut rows) = locked.0.lock() {
                                        if let Some(attempt) = rows.get_mut(&expiring) {
                                            attempt.expire();
                                        }
                                    }
                                }
                            })
                            .map_err(|_| Error::Storage)?;
                        let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
                        let row = rows.get_mut(&id).ok_or(Error::Missing)?;
                        row.registration = Some(registration);
                        row.progress = Progress::Browser(Box::new(browser));
                        Ok(row.view(&id))
                    }
                    Err(err) => {
                        self.finish(&id, Err(err))?;
                        Err(err)
                    }
                }
            }
            Flow::Device { .. } => {
                let device = match store.oauth_transport.device(spec, &registration) {
                    Ok(device) => device,
                    Err(err) => {
                        self.finish(&id, Err(err))?;
                        return Err(err);
                    }
                };
                {
                    let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
                    let row = rows.get_mut(&id).ok_or(Error::Missing)?;
                    row.deadline = device.deadline;
                    row.progress = Progress::Device {
                        user_code: device.user_code.clone(),
                        url: device.verification.clone(),
                        interval: device.interval,
                        slowed: false,
                    };
                }
                let attempts = self.clone();
                let attempt_id = id.clone();
                let principal = caller.principal.clone();
                if std::thread::Builder::new()
                    .name("provider-device-sign-in".into())
                    .spawn(move || {
                        let mut interval = device.interval;
                        let mut slowed = false;
                        let result = loop {
                            let sleep = device
                                .deadline
                                .saturating_duration_since(Instant::now())
                                .min(interval);
                            std::thread::sleep(sleep);
                            if Instant::now() >= device.deadline {
                                break Err(Error::Expired);
                            }
                            if !caller.allowed() {
                                break Err(Error::Denied);
                            }
                            if attempts.0.lock().ok().and_then(|rows| {
                                rows.get(&attempt_id)
                                    .map(|row| matches!(row.progress, Progress::Device { .. }))
                            }) != Some(true)
                            {
                                return;
                            }
                            match store.oauth_transport.poll(spec, &registration, &device) {
                                Ok(Poll::Pending) => {}
                                Ok(Poll::SlowDown) => {
                                    interval += Duration::from_secs(5);
                                    slowed = true;
                                }
                                Err(Error::Network) => interval *= 2,
                                Ok(Poll::Tokens(tokens)) => {
                                    let result = attempts.commit(
                                        &attempt_id,
                                        &store,
                                        &pricing,
                                        &caller,
                                        target,
                                        spec,
                                        tokens,
                                    );
                                    let _ = result;
                                    return;
                                }
                                Err(err) => break Err(err),
                            }
                            attempts.set_poll_interval(&attempt_id, interval, slowed);
                        };
                        let _ = attempts.finish(&attempt_id, result);
                    })
                    .is_err()
                {
                    self.finish(&id, Err(Error::Storage))?;
                    return Err(Error::Storage);
                }
                self.status(&id, &principal)
            }
        }
    }

    fn set_poll_interval(&self, id: &str, new: Duration, vendor_slowed: bool) {
        if let Ok(mut rows) = self.0.lock() {
            if let Some(Attempt {
                progress:
                    Progress::Device {
                        interval, slowed, ..
                    },
                ..
            }) = rows.get_mut(id)
            {
                *interval = new;
                *slowed = vendor_slowed;
            }
        }
    }

    pub(crate) fn status(&self, id: &str, principal: &str) -> Result<Value, Error> {
        let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
        let row = rows
            .get_mut(id)
            .filter(|row| row.principal == principal)
            .ok_or(Error::Missing)?;
        row.expire();
        Ok(row.view(id))
    }

    /// Stop a pending sign-in. A finished attempt keeps its outcome, so a late
    /// cancel never rewrites a completion. The vendor thread checks the progress
    /// before each poll and `commit` re-checks it before onboarding, discovery
    /// and saving, so a cancelled attempt stops polling and cannot add a
    /// provider afterwards. An attempt past its deadline is expired, not
    /// cancelled: the deadline is the controller's own fact.
    pub(crate) fn cancel(&self, id: &str, principal: &str) -> Result<Value, Error> {
        let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
        let row = rows
            .get_mut(id)
            .filter(|row| row.principal == principal)
            .ok_or(Error::Missing)?;
        row.expire();
        if !matches!(
            row.progress,
            Progress::Failed(_) | Progress::Complete { .. }
        ) {
            row.finish(Err(Error::Cancelled));
        }
        Ok(row.view(id))
    }

    /// True while the attempt is not finished. Vendor follow-up work (onboarding,
    /// discovery, their polls) checks this before it sends another request.
    fn active(&self, id: &str) -> bool {
        matches!(self.terminal_view(id), Ok(None))
    }

    /// The view of an already finished attempt, when there is one.
    fn terminal_view(&self, id: &str) -> Result<Option<Value>, Error> {
        let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
        let row = rows.get_mut(id).ok_or(Error::Missing)?;
        row.expire();
        Ok(match &row.progress {
            Progress::Failed(_) | Progress::Complete { .. } => Some(row.view(id)),
            _ => None,
        })
    }

    fn finish(&self, id: &str, result: Result<ProviderConfig, Error>) -> Result<Value, Error> {
        let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
        let row = rows.get_mut(id).ok_or(Error::Missing)?;
        if !matches!(
            row.progress,
            Progress::Failed(_) | Progress::Complete { .. }
        ) {
            row.finish(result);
        }
        Ok(row.view(id))
    }

    fn commit(
        &self,
        id: &str,
        store: &ProviderStore,
        pricing: &Pricing,
        caller: &Caller,
        mut target: Target,
        spec: Spec,
        tokens: Tokens,
    ) -> Result<Value, Error> {
        if !caller.allowed() {
            return self.finish(id, Err(Error::Denied));
        }
        // Cancellation (or any earlier finish) stops all follow-on vendor work.
        if let Some(view) = self.terminal_view(id)? {
            return Ok(view);
        }
        if spec.vendor == Vendor::Gemini {
            match store.oauth_transport.code_assist_project(
                &tokens.access,
                target.project.as_deref(),
                &|| self.active(id),
            ) {
                Ok(project) => target.project = Some(project),
                Err(err) => return self.finish(id, Err(err)),
            }
        }
        if let Some(view) = self.terminal_view(id)? {
            return Ok(view);
        }
        // Fetch models only for a new connection, outside the global attempt
        // lock. A reconnect never changes the configured model or catalogue.
        let discovered = target
            .existing
            .is_none()
            .then(|| target.discover(store, pricing, spec, &tokens));
        let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
        let row = rows.get_mut(id).ok_or(Error::Missing)?;
        row.expire();
        if matches!(
            row.progress,
            Progress::Failed(_) | Progress::Complete { .. }
        ) {
            return Ok(row.view(id));
        }
        let result = if !caller.allowed() {
            Err(Error::Denied)
        } else {
            (|| {
                if spec.vendor == Vendor::Claude && !store.claude_oauth_allowed()? {
                    return Err(Error::Denied);
                }
                if let Some(discovered) = discovered {
                    let provider = discovered?;
                    store.add_oauth_provider(&provider, &tokens)?;
                    return Ok(provider);
                }
                let provider = store
                    .get(target.existing.as_deref().ok_or(Error::Missing)?)
                    .map_err(|_| Error::Storage)?
                    .ok_or(Error::Missing)?;
                store.install_oauth_tokens(&provider, &target.endpoint, target.auth(), &tokens)?;
                Ok(provider)
            })()
        };
        row.finish(result);
        Ok(row.view(id))
    }

    pub(crate) fn sign_out(&self, store: &ProviderStore, id: &str) -> Result<Value, Error> {
        // Cancel a concurrent reconnect before clearing stored credentials.
        // `commit` holds the same lock through its local transaction.
        let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
        for row in rows
            .values_mut()
            .filter(|row| row.target.existing.as_deref() == Some(id))
        {
            if !matches!(
                row.progress,
                Progress::Failed(_) | Progress::Complete { .. }
            ) {
                row.finish(Err(Error::Denied));
            }
        }
        let local = disconnect(store, id)?;
        drop(rows);
        revoke(store, local)
    }

    pub(crate) fn callback(
        &self,
        store: &ProviderStore,
        pricing: &Pricing,
        query: &str,
    ) -> Result<Value, Error> {
        let submitted = Submitted::query(query)?;
        let state = submitted.state.as_deref().ok_or(Error::State)?;
        let id = self
            .0
            .lock()
            .map_err(|_| Error::Storage)?
            .iter()
            .find_map(|(id, row)| match &row.progress {
                Progress::Browser(browser) if !browser.paste_code && browser.state == state => {
                    Some(id.clone())
                }
                _ => None,
            })
            .ok_or(Error::State)?;
        self.exchange(store, pricing, &id, None, submitted)
    }

    pub(crate) fn paste(
        &self,
        store: &ProviderStore,
        pricing: &Pricing,
        id: &str,
        principal: &str,
        text: &str,
    ) -> Result<Value, Error> {
        self.exchange(store, pricing, id, Some(principal), Submitted::paste(text)?)
    }

    fn exchange(
        &self,
        store: &ProviderStore,
        pricing: &Pricing,
        id: &str,
        principal: Option<&str>,
        mut submitted: Submitted,
    ) -> Result<Value, Error> {
        let (browser, caller, target, spec, registration) = {
            let mut rows = self.0.lock().map_err(|_| Error::Storage)?;
            let row = rows
                .get_mut(id)
                .filter(|row| principal.is_none_or(|p| row.principal == p))
                .ok_or(Error::Missing)?;
            row.expire();
            let Progress::Browser(browser) = &row.progress else {
                return Err(Error::Missing);
            };
            if let Some(redirect) = submitted.redirect.as_mut() {
                redirect.set_query(None);
                redirect.set_fragment(None);
                if *redirect != browser.redirect {
                    return Err(Error::State);
                }
            }
            let state_matches = submitted.state.as_ref() == Some(&browser.state);
            let vendor_copy_code =
                browser.paste_code && submitted.redirect.is_none() && principal.is_some();
            // Gemini shows a bare code. For this vendor paste path only, the
            // initiating operator and the server-held PKCE verifier bind it.
            if !state_matches
                && !(vendor_copy_code
                    && submitted.state.is_none()
                    && row.spec.vendor == Vendor::Gemini)
            {
                return Err(Error::State);
            }
            let Progress::Browser(browser) =
                std::mem::replace(&mut row.progress, Progress::Exchanging)
            else {
                unreachable!();
            };
            (
                browser,
                row.caller.take().ok_or(Error::Missing)?,
                row.target.clone(),
                row.spec,
                row.registration.take().ok_or(Error::Missing)?,
            )
        };
        if !caller.allowed() || submitted.denied {
            return self.finish(id, Err(Error::Denied));
        }
        let result = store.oauth_transport.exchange(
            spec,
            &registration,
            browser.redirect.as_str(),
            &submitted.code,
            &browser.verifier,
            &browser.state,
        );
        match result {
            Ok(tokens) => self.commit(id, store, pricing, &caller, target, spec, tokens),
            Err(err) => self.finish(id, Err(err)),
        }
    }
}

#[derive(Default)]
struct Submitted {
    code: String,
    state: Option<String>,
    redirect: Option<Url>,
    denied: bool,
}

impl Submitted {
    fn query(query: &str) -> Result<Self, Error> {
        if query.len() > 8192 {
            return Err(Error::State);
        }
        let mut submitted = Self::default();
        for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match name.as_ref() {
                "code" if submitted.code.is_empty() => submitted.code = value.into_owned(),
                "state" if submitted.state.is_none() => submitted.state = Some(value.into_owned()),
                "error" if !submitted.denied => submitted.denied = true,
                "code" | "state" | "error" => return Err(Error::State),
                _ => {}
            }
        }
        submitted.check()
    }

    fn paste(text: &str) -> Result<Self, Error> {
        let text = text.trim();
        if text.len() > 8192 {
            return Err(Error::State);
        }
        if text.contains("://") {
            let redirect = browser_url(text).map_err(|_| Error::State)?;
            let mut submitted = Self::query(redirect.query().unwrap_or_default())?;
            submitted.redirect = Some(redirect);
            return Ok(submitted);
        }
        let (code, state) = text.split_once('#').unzip();
        Self {
            code: code.unwrap_or(text).into(),
            state: state.map(str::to_string),
            ..Self::default()
        }
        .check()
    }

    fn check(self) -> Result<Self, Error> {
        if (!self.denied && self.code.is_empty()) || self.code.contains(char::is_whitespace) {
            return Err(Error::Input(
                "Paste the full redirect address or the code displayed by the provider.",
            ));
        }
        Ok(self)
    }
}

fn disconnect(store: &ProviderStore, id: &str) -> Result<(String, Option<Tokens>), Error> {
    let lock = store.oauth_lock(id)?;
    let _locked = lock.lock().map_err(|_| Error::Storage)?;
    let provider = store
        .get(id)
        .map_err(|_| Error::Storage)?
        .ok_or(Error::Missing)?;
    let (preset, tokens) = match provider.auth {
        AuthSource::OAuth { preset, .. } => (preset, store.oauth_tokens(id)?),
        AuthSource::Antigravity { refresh_pair } => {
            let tokens = match store.oauth_tokens(id)? {
                Some(tokens) => tokens,
                None => {
                    let pair = store.open_oauth_secret(&refresh_pair)?;
                    Tokens {
                        access: String::new(),
                        refresh: Some(pair.split('|').next().unwrap_or_default().into()),
                        expires_at: None,
                    }
                }
            };
            store.remove_legacy_antigravity(&provider.id)?;
            ("antigravity".into(), Some(tokens))
        }
        _ => return Err(Error::Input("This provider does not use OAuth sign-in.")),
    };
    // Local access must stop even if a vendor is unavailable.
    store.clear_oauth_tokens(id)?;
    Ok((preset, tokens))
}

fn revoke(
    store: &ProviderStore,
    (preset, tokens): (String, Option<Tokens>),
) -> Result<Value, Error> {
    let spec = Spec::get(&preset).ok_or(Error::Protocol)?;
    let outcome = match tokens {
        None => "not_signed_in",
        Some(tokens) => match ClientRegistration::load(store, &preset, spec)
            .and_then(|registration| store.oauth_transport.revoke(spec, &registration, &tokens))
        {
            Ok(true) => "revoked",
            Ok(false) => "not_supported",
            Err(_) => "failed",
        },
    };
    Ok(json!({"signed_out":true, "vendor_revocation":outcome}))
}
