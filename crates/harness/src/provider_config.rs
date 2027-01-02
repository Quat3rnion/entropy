//! Provider configuration and authentication references.
//!
//! This store keeps credential references and encrypted records. OAuth
//! credentials are never serialized as part of a provider configuration.

use crate::provider_oauth::{
    self as oauth, ClientRegistration, Error as OAuthError, RegisteredApp, Spec, Tokens, Transport,
};
use crate::secret_store::SecretStore;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::{Mutex, Weak};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Hosted,
    Local,
}

/// Wire protocol used for inference. OpenAI covers every OpenAI-compatible
/// endpoint; Anthropic covers the Messages API and its compatible services.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderProtocol {
    #[default]
    OpenAI,
    Anthropic,
    /// Google Gemini API (generativelanguage or Antigravity cloudcode).
    Gemini,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelSource {
    #[serde(rename = "provider")]
    Provider,
    #[serde(rename = "models.dev")]
    ModelsDev,
}

impl ModelSource {
    fn key(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::ModelsDev => "models.dev",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthSource {
    None,
    Env {
        var: String,
    },
    File {
        path: String,
    },
    /// Encrypted inline credential entered in the operator UI. The value is
    /// never returned by any API response.
    Inline {
        secret: crate::secret_store::EncryptedSecret,
    },
    /// Antigravity (Gemini Code Assist) OAuth: a stored
    /// `refresh_token|project_id` pair. The access token is refreshed
    /// on demand and never persisted.
    Antigravity {
        refresh_pair: crate::secret_store::EncryptedSecret,
    },
    #[serde(rename = "oauth")]
    OAuth {
        preset: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
    },
}

impl AuthSource {
    pub(crate) fn oauth_preset(&self) -> Option<&str> {
        match self {
            Self::OAuth { preset, .. } => Some(preset),
            Self::Antigravity { .. } => Some("antigravity"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub model: String,
    pub endpoint: Option<String>,
    pub auth: AuthSource,
    /// Defaults to OpenAI-compatible when omitted by older clients.
    #[serde(default)]
    pub protocol: ProviderProtocol,
    /// Model IDs discovered from the provider or a cached model catalogue.
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_source: Option<ModelSource>,
    /// Context window per model id. Discovery fills it from the models
    /// listing; the operator may set or correct entries. Absent means unknown.
    #[serde(default)]
    pub context_windows: std::collections::BTreeMap<String, u64>,
    /// Input modalities reported by discovery or set by the operator per model.
    #[serde(default)]
    pub modalities: std::collections::BTreeMap<String, Vec<String>>,
    /// Optional explicit provider key in the models.dev price catalog.
    #[serde(default)]
    pub models_dev_provider: Option<String>,
    pub enabled: bool,
    /// Extra request headers sent to this provider with every inference and
    /// discovery request. The controller refuses names it owns (authorization,
    /// content-type, content-length, host) and never logs a value.
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Whole-request timeout in seconds for this provider's HTTP client.
    /// Unset keeps the previous per-path default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    /// Extra attempts after the first for transport failures and HTTP 429/5xx
    /// responses. Unset or 0 means one attempt, the previous behaviour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// First backoff step in milliseconds for retries; each further attempt
    /// doubles it, capped at 30 s. Unset means 500 ms when retries are on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_base_delay_ms: Option<u64>,
    /// Reasoning effort level per model id, in the shape of `context_windows`.
    /// Accepted levels: none, minimal, low, medium, high. Sending a level to
    /// a provider that does not support it is t_83963401's request-adapter work.
    #[serde(default)]
    pub reasoning_effort: std::collections::BTreeMap<String, String>,
    /// Opt-in skip of TLS certificate verification, honoured for local
    /// providers only (self-signed LAN servers). Hosted providers always
    /// verify.
    #[serde(default)]
    pub tls_skip_verify: bool,
}

/// The operator's per-provider request settings, as carried by a create or
/// update request. The field types match `ProviderConfig`, so POST and PUT
/// accept or refuse the same values; the store validates them on write.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ProviderRequestSettings {
    pub headers: std::collections::BTreeMap<String, String>,
    pub request_timeout_secs: Option<u64>,
    pub max_retries: Option<u32>,
    pub retry_base_delay_ms: Option<u64>,
    pub reasoning_effort: std::collections::BTreeMap<String, String>,
    pub tls_skip_verify: bool,
}

/// Header names the controller sets itself; a custom header may not replace one.
const RESERVED_HEADER_NAMES: [&str; 4] =
    ["authorization", "content-type", "content-length", "host"];

/// Reasoning effort levels this store accepts. The set is deliberately the
/// union the current vendors name; t_83963401 maps a level per provider and
/// reports an honest unsupported state instead of guessing.
pub const REASONING_EFFORT_LEVELS: [&str; 7] =
    ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Whether the endpoint is on `domain` or below it.
pub(crate) fn host_is(endpoint: &str, domain: &str) -> bool {
    url::Url::parse(endpoint).is_ok_and(|url| {
        url.host_str()
            .is_some_and(|host| host == domain || host.ends_with(&format!(".{domain}")))
    })
}

/// Largest whole-request timeout, in seconds (one day).
pub const MAX_REQUEST_TIMEOUT_SECS: u64 = 86_400;
/// Largest retry count an operator may configure.
pub const MAX_PROVIDER_RETRIES: u32 = 10;
/// Largest retry base delay, in milliseconds (one minute).
pub const MAX_RETRY_BASE_DELAY_MS: u64 = 60_000;

/// RFC 9110 token character set. A header name built only from these can never
/// make the HTTP client panic when the header is applied.
fn is_http_token_char(character: char) -> bool {
    character.is_ascii_alphanumeric()
        || matches!(
            character,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

impl ProviderConfig {
    /// Validate the per-provider request settings. Called by the store on every
    /// write so a bad value is refused with an invalid-provider error (HTTP 400
    /// through the API) instead of failing at request time.
    pub fn validate_request_settings(&self) -> Result<(), ProviderError> {
        let invalid = |message: String| ProviderError::Invalid(message);
        let mut seen_names = std::collections::BTreeSet::new();
        for (name, value) in &self.headers {
            if name.is_empty() || name.len() > 128 {
                return Err(invalid(
                    "request header names must be 1 to 128 characters".into(),
                ));
            }
            if !name.chars().all(is_http_token_char) {
                return Err(invalid(format!(
                    "request header name '{name}' has characters outside the HTTP token set"
                )));
            }
            if RESERVED_HEADER_NAMES.contains(&name.to_ascii_lowercase().as_str()) {
                return Err(invalid(format!(
                    "the controller sets the {name} header; it cannot be overridden"
                )));
            }
            if !seen_names.insert(name.to_ascii_lowercase()) {
                return Err(invalid(format!(
                    "request header '{name}' differs only in case from another header"
                )));
            }
            if value.chars().any(char::is_control) || value.len() > 8192 {
                return Err(invalid(format!("request header '{name}' has a value with control characters or over 8192 bytes")));
            }
        }
        if let Some(secs) = self.request_timeout_secs {
            if secs == 0 || secs > MAX_REQUEST_TIMEOUT_SECS {
                return Err(invalid(format!(
                    "request_timeout_secs must be between 1 and {MAX_REQUEST_TIMEOUT_SECS}"
                )));
            }
        }
        if let Some(retries) = self.max_retries {
            if retries > MAX_PROVIDER_RETRIES {
                return Err(invalid(format!(
                    "max_retries must be between 0 and {MAX_PROVIDER_RETRIES}"
                )));
            }
        }
        if let Some(delay) = self.retry_base_delay_ms {
            if delay > MAX_RETRY_BASE_DELAY_MS {
                return Err(invalid(format!(
                    "retry_base_delay_ms must be between 0 and {MAX_RETRY_BASE_DELAY_MS}"
                )));
            }
        }
        for (model, level) in &self.reasoning_effort {
            if model.trim().is_empty() {
                return Err(invalid("reasoning effort model ids cannot be empty".into()));
            }
            if !REASONING_EFFORT_LEVELS.contains(&level.as_str()) {
                return Err(invalid(format!(
                    "unknown reasoning effort '{level}' for model '{model}'; accepted levels: {}",
                    REASONING_EFFORT_LEVELS.join(", ")
                )));
            }
        }
        Ok(())
    }

    /// DeepSeek requires the reasoning of every earlier tool call to come
    /// back. It is not stored, so earlier calls go to it as plain text.
    pub(crate) fn plain_call_history(&self) -> bool {
        self.endpoint
            .as_deref()
            .is_some_and(|endpoint| host_is(endpoint, "deepseek.com"))
    }

    /// The reasoning effort level configured for `model`, when the operator
    /// set one.
    pub fn reasoning_effort_for(&self, model: &str) -> Option<&str> {
        self.reasoning_effort.get(model).map(String::as_str)
    }
}

impl ProviderConfig {
    /// Context window of `model`, when known.
    pub fn context_window(&self, model: &str) -> Option<u64> {
        self.context_windows.get(model).copied().filter(|n| *n > 0)
    }

    pub fn accepts_images(&self, model: &str) -> bool {
        self.modalities
            .get(model)
            .is_some_and(|kinds| kinds.iter().any(|kind| kind == "image"))
            || self
                .models
                .iter()
                .any(|entry| entry.strip_prefix("capability:vision:") == Some(model))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AuthStatus {
    NotRequired,
    Present,
    Missing { source: String },
    Invalid { source: String, reason: String },
    SignedOut,
    SignInExpired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    Invalid(String),
    NotFound(String),
    Io(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "invalid provider: {msg}"),
            Self::NotFound(id) => write!(f, "no provider {id}"),
            Self::Io(msg) => write!(f, "provider error: {msg}"),
        }
    }
}
impl std::error::Error for ProviderError {}

const PROVIDER_COLUMNS: &str = "id, name, kind, model, endpoint, auth, protocol, models, enabled, context_windows, modalities, models_dev_provider, model_source, headers, request_timeout_secs, max_retries, retry_base_delay_ms, reasoning_effort, tls_skip_verify";

/// Maps one providers row to a record. Shared by `list` and the indexed
/// `get` so both return the same shape; keep in sync with PROVIDER_COLUMNS.
fn provider_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderConfig> {
    let kind: String = row.get(2)?;
    let auth: String = row.get(5)?;
    let protocol: String = row.get(6)?;
    let models: String = row.get(7)?;
    let enabled: i64 = row.get(8)?;
    let windows: String = row.get(9)?;
    let modalities: String = row.get(10)?;
    let headers: String = row.get(13)?;
    let reasoning_effort: String = row.get(17)?;
    let tls_skip_verify: i64 = row.get(18)?;
    Ok(ProviderConfig {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: if kind == "hosted" {
            ProviderKind::Hosted
        } else {
            ProviderKind::Local
        },
        model: row.get(3)?,
        endpoint: row.get(4)?,
        auth: serde_json::from_str(&auth).map_err(|_| rusqlite::Error::InvalidQuery)?,
        protocol: match protocol.as_str() {
            "anthropic" => ProviderProtocol::Anthropic,
            "gemini" => ProviderProtocol::Gemini,
            _ => ProviderProtocol::OpenAI,
        },
        models: serde_json::from_str(&models).unwrap_or_default(),
        model_source: match row.get::<_, Option<String>>(12)?.as_deref() {
            Some("provider") => Some(ModelSource::Provider),
            Some("models.dev") => Some(ModelSource::ModelsDev),
            _ => None,
        },
        context_windows: serde_json::from_str(&windows).unwrap_or_default(),
        modalities: serde_json::from_str(&modalities).unwrap_or_default(),
        models_dev_provider: row.get(11)?,
        enabled: enabled != 0,
        headers: serde_json::from_str(&headers).unwrap_or_default(),
        request_timeout_secs: row
            .get::<_, Option<i64>>(14)?
            .filter(|value| *value > 0)
            .map(|value| value as u64),
        max_retries: row
            .get::<_, Option<i64>>(15)?
            .filter(|value| *value >= 0)
            .map(|value| value as u32),
        retry_base_delay_ms: row
            .get::<_, Option<i64>>(16)?
            .filter(|value| *value >= 0)
            .map(|value| value as u64),
        reasoning_effort: serde_json::from_str(&reasoning_effort).unwrap_or_default(),
        tls_skip_verify: tls_skip_verify != 0,
    })
}

/// Wire-level compatibility flags remembered per provider target after a refusal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WireFlags {
    pub(crate) plain: bool,
    pub(crate) no_stream_options: bool,
    pub(crate) merge_roles: bool,
}

pub struct ProviderStore {
    pub(crate) codex_version: std::sync::RwLock<String>,
    conn: Mutex<Connection>,
    secrets: Option<Arc<SecretStore>>,
    pub(crate) oauth_transport: Transport,
    oauth_locks: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    /// Targets that refused newer request fields or strict role forms, for later turns.
    wire_flags: Mutex<HashMap<String, WireFlags>>,
    fallback_report: std::sync::OnceLock<Box<dyn Fn(&str) + Send + Sync>>,
    /// The model catalog, when the controller has one.
    catalog: std::sync::OnceLock<Arc<crate::pricing::Pricing>>,
}

pub(crate) struct AdmittedCredential {
    pub(crate) access: Option<String>,
    oauth_sign_in: Option<String>,
}

impl AdmittedCredential {
    pub(crate) fn static_access(access: Option<String>) -> Self {
        Self {
            access,
            oauth_sign_in: None,
        }
    }
}

impl ProviderStore {
    pub(crate) fn set_catalog(&self, catalog: Arc<crate::pricing::Pricing>) {
        let _ = self.catalog.set(catalog);
    }

    pub(crate) fn set_fallback_report(&self, report: impl Fn(&str) + Send + Sync + 'static) {
        let _ = self.fallback_report.set(Box::new(report));
    }

    fn target(provider: &ProviderConfig) -> String {
        format!(
            "{}\n{}\n{}",
            provider.id,
            provider.model,
            provider.endpoint.as_deref().unwrap_or_default()
        )
    }

    pub(crate) fn wire_flags(&self, provider: &ProviderConfig) -> WireFlags {
        self.wire_flags
            .lock()
            .ok()
            .and_then(|flags| flags.get(&Self::target(provider)).copied())
            .unwrap_or_default()
    }

    /// Remember compatibility flags learned from a refused request. Reports
    /// once when a new flag is learned for the target and returns the notice.
    pub(crate) fn learn_wire_flags(
        &self,
        provider: &ProviderConfig,
        field: &str,
        plain: bool,
        no_stream_options: bool,
        merge_roles: bool,
    ) -> Option<String> {
        let mut flags = self.wire_flags.lock().ok()?;
        let entry = flags.entry(Self::target(provider)).or_default();
        let before = *entry;
        entry.plain |= plain;
        entry.no_stream_options |= no_stream_options;
        entry.merge_roles |= merge_roles;
        if *entry == before {
            return None;
        }
        let notice = if plain {
            format!(
                "Provider {} model {} refused {}. Entropy now sends it the earlier request form, without the newer fields.",
                provider.name,
                provider.model,
                field,
            )
        } else {
            format!(
                "Provider {} model {} refused {}. Entropy adjusted future requests for this target.",
                provider.name,
                provider.model,
                field,
            )
        };
        drop(flags);
        if let Some(report) = self.fallback_report.get() {
            report(&notice);
        }
        Some(notice)
    }

    /// The known output limit of the provider's model.
    pub(crate) fn output_limit(&self, provider: &ProviderConfig) -> Option<u64> {
        self.catalog.get()?.output_limit(provider)
    }

    pub fn open_in_memory() -> Result<Self, ProviderError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, ProviderError> {
        let conn = Connection::open(path).map_err(|e| ProviderError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS providers (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL,
                 model TEXT NOT NULL, endpoint TEXT, auth TEXT NOT NULL,
                 enabled INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS oauth_apps (
                 preset TEXT PRIMARY KEY, config TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS oauth_credentials (
                 provider_id TEXT PRIMARY KEY REFERENCES providers(id) ON DELETE CASCADE,
                 encrypted TEXT NOT NULL, expired INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS oauth_settings (
                 name TEXT PRIMARY KEY, enabled INTEGER NOT NULL
             );",
        )
        .map_err(|e| ProviderError::Io(e.to_string()))?;
        // Older databases predate the protocol column. Keep them readable.
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN protocol TEXT NOT NULL DEFAULT 'openai'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN models TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        // The max_concurrency column remains in existing databases but is no
        // longer read or written: the /concurrency gate (concurrency.db) is
        // the single source of truth for provider concurrency limits.
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN context_windows TEXT NOT NULL DEFAULT '{}'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN modalities TEXT NOT NULL DEFAULT '{}'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN models_dev_provider TEXT",
            [],
        );
        let _ = conn.execute("ALTER TABLE providers ADD COLUMN model_source TEXT", []);
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN headers TEXT NOT NULL DEFAULT '{}'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN request_timeout_secs INTEGER",
            [],
        );
        let _ = conn.execute("ALTER TABLE providers ADD COLUMN max_retries INTEGER", []);
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN retry_base_delay_ms INTEGER",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN reasoning_effort TEXT NOT NULL DEFAULT '{}'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN tls_skip_verify INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE oauth_credentials ADD COLUMN sign_in TEXT NOT NULL DEFAULT ''",
            [],
        );
        Ok(Self {
            conn: Mutex::new(conn),
            codex_version: std::sync::RwLock::new(crate::codex_version::cached(
                path.parent().unwrap_or(Path::new(".")),
            )),
            secrets: None,
            oauth_transport: Transport::default(),
            wire_flags: Default::default(),
            fallback_report: Default::default(),
            catalog: Default::default(),
            oauth_locks: Mutex::default(),
        })
    }

    /// Attach the encrypted secret store used for inline credentials.
    pub fn with_secrets(mut self, secrets: Arc<SecretStore>) -> Self {
        self.secrets = Some(secrets);
        self
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, ProviderError> {
        self.conn
            .lock()
            .map_err(|e| ProviderError::Io(format!("lock: {e}")))
    }

    fn validate(config: &ProviderConfig) -> Result<(), ProviderError> {
        let discovered = matches!(config.auth, AuthSource::OAuth { .. })
            && config.model_source.is_some()
            && config.models.iter().any(|id| {
                !id.trim().is_empty()
                    && !id.starts_with("capability:")
                    && !id.contains(char::is_control)
            });
        if config.name.trim().is_empty() || (config.model.trim().is_empty() && !discovered) {
            return Err(ProviderError::Invalid(
                "name and model are required".to_string(),
            ));
        }
        if config.kind == ProviderKind::Hosted
            && config.endpoint.as_deref().unwrap_or("").is_empty()
        {
            return Err(ProviderError::Invalid(
                "hosted providers require an endpoint".to_string(),
            ));
        }
        match &config.auth {
            AuthSource::None => {}
            AuthSource::Env { var } if !var.trim().is_empty() && !var.contains('=') => {}
            AuthSource::File { path } if !path.trim().is_empty() => {}
            AuthSource::Inline { secret } if secret.algorithm == "AES-256-GCM" => {}
            AuthSource::Antigravity { refresh_pair } if refresh_pair.algorithm == "AES-256-GCM" => {
            }
            AuthSource::OAuth { preset, .. } if Spec::get(preset).is_some() => {}
            _ => {
                return Err(ProviderError::Invalid(
                    "invalid authentication reference".to_string(),
                ))
            }
        }
        config.validate_request_settings()?;
        Ok(())
    }

    pub fn upsert(&self, config: &ProviderConfig) -> Result<ProviderConfig, ProviderError> {
        Self::validate(config)?;
        let conn = self.lock()?;
        Self::save_config(&conn, config)?;
        Ok(config.clone())
    }

    /// Replace only the stored credential of an existing provider, atomically.
    /// The auth-only UPDATE keeps the id, route references, protocol, model
    /// settings, enabled state and metadata untouched, and a provider deleted
    /// in the meantime is reported missing instead of being recreated.
    pub fn replace_auth(
        &self,
        id: &str,
        auth: AuthSource,
    ) -> Result<ProviderConfig, ProviderError> {
        let candidate = ProviderConfig {
            auth: auth.clone(),
            ..self
                .get(id)?
                .ok_or_else(|| ProviderError::NotFound(id.to_string()))?
        };
        Self::validate(&candidate)?;
        let encoded = serde_json::to_string(&auth).map_err(|e| ProviderError::Io(e.to_string()))?;
        let conn = self.lock()?;
        let updated = conn
            .execute(
                "UPDATE providers SET auth=?2 WHERE id=?1",
                params![id, encoded],
            )
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        if updated == 0 {
            return Err(ProviderError::NotFound(id.to_string()));
        }
        Ok(candidate)
    }

    fn save_config(conn: &Connection, config: &ProviderConfig) -> Result<(), ProviderError> {
        let auth =
            serde_json::to_string(&config.auth).map_err(|e| ProviderError::Io(e.to_string()))?;
        let encode = |value: serde_json::Value| value.to_string();
        conn.execute(
            "INSERT INTO providers (id, name, kind, model, endpoint, auth, protocol, models, enabled, context_windows, modalities, models_dev_provider, model_source, headers, request_timeout_secs, max_retries, retry_base_delay_ms, reasoning_effort, tls_skip_verify)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, kind=excluded.kind,
               model=excluded.model, endpoint=excluded.endpoint, auth=excluded.auth,
               protocol=excluded.protocol, models=excluded.models, enabled=excluded.enabled,
               context_windows=excluded.context_windows, modalities=excluded.modalities,
               models_dev_provider=excluded.models_dev_provider, model_source=excluded.model_source,
               headers=excluded.headers, request_timeout_secs=excluded.request_timeout_secs,
               max_retries=excluded.max_retries, retry_base_delay_ms=excluded.retry_base_delay_ms,
               reasoning_effort=excluded.reasoning_effort, tls_skip_verify=excluded.tls_skip_verify",
            params![
                config.id,
                config.name,
                match config.kind {
                    ProviderKind::Hosted => "hosted",
                    ProviderKind::Local => "local",
                },
                config.model,
                config.endpoint,
                auth,
                match config.protocol {
                    ProviderProtocol::OpenAI => "openai",
                    ProviderProtocol::Anthropic => "anthropic",
                    ProviderProtocol::Gemini => "gemini",
                },
                serde_json::to_string(&config.models)
                    .map_err(|e| ProviderError::Io(e.to_string()))?,
                config.enabled as i64,
                serde_json::to_string(&config.context_windows)
                    .map_err(|e| ProviderError::Io(e.to_string()))?,
                serde_json::to_string(&config.modalities)
                    .map_err(|e| ProviderError::Io(e.to_string()))?,
                config.models_dev_provider,
                config.model_source.map(ModelSource::key),
                encode(serde_json::json!(config.headers)),
                config.request_timeout_secs.map(|value| value as i64),
                config.max_retries.map(|value| value as i64),
                config.retry_base_delay_ms.map(|value| value as i64),
                encode(serde_json::json!(config.reasoning_effort)),
                config.tls_skip_verify as i64,
            ],
        )
        .map_err(|e| ProviderError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn create(
        &self,
        name: &str,
        kind: ProviderKind,
        model: &str,
        endpoint: Option<&str>,
        auth: AuthSource,
    ) -> Result<ProviderConfig, ProviderError> {
        self.create_with_protocol(name, kind, model, endpoint, auth, ProviderProtocol::OpenAI)
    }

    pub fn create_with_protocol(
        &self,
        name: &str,
        kind: ProviderKind,
        model: &str,
        endpoint: Option<&str>,
        auth: AuthSource,
        protocol: ProviderProtocol,
    ) -> Result<ProviderConfig, ProviderError> {
        self.create_with_request_settings(
            name,
            kind,
            model,
            endpoint,
            auth,
            protocol,
            ProviderRequestSettings::default(),
        )
    }

    /// Create a provider carrying the operator's request settings. The settings
    /// go through the same validation as a PUT before the record is written, so
    /// a bad value is refused (HTTP 400 through the API) and the create-time
    /// discovery probe runs only after they are known valid — and it uses them.
    pub fn create_with_request_settings(
        &self,
        name: &str,
        kind: ProviderKind,
        model: &str,
        endpoint: Option<&str>,
        auth: AuthSource,
        protocol: ProviderProtocol,
        settings: ProviderRequestSettings,
    ) -> Result<ProviderConfig, ProviderError> {
        self.upsert(&ProviderConfig {
            id: format!("prv-{}", Uuid::new_v4()),
            name: name.to_string(),
            kind,
            model: model.to_string(),
            endpoint: endpoint.map(str::to_string),
            auth,
            protocol,
            models: Vec::new(),
            model_source: None,
            context_windows: Default::default(),
            modalities: Default::default(),
            models_dev_provider: None,
            enabled: true,
            headers: settings.headers,
            request_timeout_secs: settings.request_timeout_secs,
            max_retries: settings.max_retries,
            retry_base_delay_ms: settings.retry_base_delay_ms,
            reasoning_effort: settings.reasoning_effort,
            tls_skip_verify: settings.tls_skip_verify,
        })
    }

    pub fn list(&self) -> Result<Vec<ProviderConfig>, ProviderError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {PROVIDER_COLUMNS} FROM providers ORDER BY name"
            ))
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], provider_row)
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| ProviderError::Io(e.to_string()))
    }

    /// Indexed lookup: the primary key resolves one row without reading the
    /// rest of the table. Returns the same record shape as `list`.
    pub fn get(&self, id: &str) -> Result<Option<ProviderConfig>, ProviderError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {PROVIDER_COLUMNS} FROM providers WHERE id = ?1"
            ))
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        let mut rows = stmt
            .query_map(params![id], provider_row)
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        rows.next()
            .transpose()
            .map_err(|e| ProviderError::Io(e.to_string()))
    }

    /// Minimal (id, auth) pairs for redaction snapshots; the catalog columns
    /// stay unparsed.
    pub(crate) fn auth_sources(&self) -> Result<Vec<(String, AuthSource)>, ProviderError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT id, auth FROM providers")
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let auth: String = row.get(1)?;
                Ok((
                    row.get(0)?,
                    serde_json::from_str(&auth).map_err(|_| rusqlite::Error::InvalidQuery)?,
                ))
            })
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| ProviderError::Io(e.to_string()))
    }

    pub fn delete(&self, id: &str) -> Result<(), ProviderError> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM providers WHERE id = ?1", params![id])
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        Ok(())
    }

    /// Do not write authentication or other provider settings. Only explicit
    /// discovery can supply a replacement for the configured default model.
    pub(crate) fn save_model_discovery(
        &self,
        config: &ProviderConfig,
        default: Option<&str>,
    ) -> Result<(), ProviderError> {
        let conn = self.lock()?;
        let encode = |value: serde_json::Value| value.to_string();
        let updated = conn.execute(
            "UPDATE providers SET model=COALESCE(?2, model), models=?3, context_windows=?4, modalities=?5, model_source=?6 WHERE id=?1",
            params![config.id, default, encode(serde_json::json!(config.models)),
                encode(serde_json::json!(config.context_windows)), encode(serde_json::json!(config.modalities)),
                config.model_source.map(ModelSource::key)],
        ).map_err(|err| ProviderError::Io(err.to_string()))?;
        if updated == 0 {
            return Err(ProviderError::NotFound(config.id.clone()));
        }
        Ok(())
    }

    /// Report only whether the referenced credential exists on this host.
    pub fn auth_status(&self, id: &str) -> Result<AuthStatus, ProviderError> {
        let provider = self
            .get(id)?
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        Ok(match provider.auth {
            AuthSource::None => AuthStatus::NotRequired,
            AuthSource::Env { ref var } => match self.stored_replacement_status(&provider)? {
                Some(status) => status,
                None => match std::env::var(var) {
                    Ok(value) if !value.trim().is_empty() => AuthStatus::Present,
                    Ok(_) => AuthStatus::Missing {
                        source: format!("env:{var}"),
                    },
                    Err(_) => AuthStatus::Missing {
                        source: format!("env:{var}"),
                    },
                },
            },
            AuthSource::File { ref path } => match self.stored_replacement_status(&provider)? {
                Some(status) => status,
                None => match std::fs::metadata(path) {
                    Ok(meta) if meta.len() > 0 => AuthStatus::Present,
                    Ok(_) => AuthStatus::Invalid {
                        source: format!("file:{path}"),
                        reason: "file is empty".to_string(),
                    },
                    Err(_) => AuthStatus::Missing {
                        source: format!("file:{path}"),
                    },
                },
            },
            AuthSource::Inline { .. } => AuthStatus::Present,
            AuthSource::Antigravity { .. } | AuthSource::OAuth { .. } => {
                let credential = self.oauth_row(id).map_err(oauth_error)?;
                match credential {
                    Some((_, true, _)) => AuthStatus::SignInExpired,
                    None if matches!(provider.auth, AuthSource::OAuth { .. }) => {
                        AuthStatus::SignedOut
                    }
                    _ if provider.auth.oauth_preset() == Some("claude")
                        && !self.claude_oauth_allowed().map_err(oauth_error)? =>
                    {
                        AuthStatus::SignInExpired
                    }
                    _ => AuthStatus::Present,
                }
            }
        })
    }

    /// The credential status governed by a stored replacement binding for an
    /// environment or file reference, when one exists. `None` means the host
    /// reference keeps reporting its own presence. A stored value reports
    /// presence only; a tombstone stops the consumer; a reference changed
    /// under an active binding reports invalid.
    fn stored_replacement_status(
        &self,
        provider: &ProviderConfig,
    ) -> Result<Option<AuthStatus>, ProviderError> {
        let Some(store) = &self.secrets else {
            return Ok(None);
        };
        let consumer = crate::legacy_secrets::provider_consumer(&provider.id);
        let identity = match &provider.auth {
            AuthSource::Env { var } => crate::legacy_secrets::env_reference(var),
            AuthSource::File { path } => crate::legacy_secrets::file_reference(path),
            _ => return Ok(None),
        };
        let Some(row) = store.legacy_binding(&consumer).map_err(ProviderError::Io)? else {
            return Ok(None);
        };
        Ok(Some(match row.state.as_str() {
            "active" if row.identity == identity => AuthStatus::Present,
            "active" => AuthStatus::Invalid {
                source: identity,
                reason: "the stored secret no longer matches this provider's credential \
                         reference"
                    .to_string(),
            },
            "removed" => AuthStatus::Missing {
                source: "stored-secret-removed".to_string(),
            },
            state => AuthStatus::Invalid {
                source: identity,
                reason: format!("stored secret binding has an unknown state '{state}'"),
            },
        }))
    }

    /// Resolve a credential for internal model use only. Never expose this
    /// value through the API, traces or logs.
    pub fn resolve_secret(&self, id: &str) -> Result<Option<String>, ProviderError> {
        let provider = self
            .get(id)?
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        self.resolve_provider_secret(&provider, true)
    }

    /// Resolve the credential for this exact target, without an OAuth refresh.
    /// Do not re-resolve a mutable provider ID and pair a different credential
    /// with the endpoint captured during routing.
    pub(crate) fn resolve_cached_secret(
        &self,
        provider: &ProviderConfig,
    ) -> Result<Option<String>, ProviderError> {
        self.resolve_provider_secret(provider, false)
    }

    /// Check the admitted transport binding without reading a new credential.
    /// The default model may differ from the resolved route model.
    pub(crate) fn check_admitted_provider(
        &self,
        expected: &ProviderConfig,
    ) -> Result<(), ProviderError> {
        match self.get(&expected.id)? {
            Some(current)
                if current.enabled
                    && current.endpoint == expected.endpoint
                    && current.kind == expected.kind
                    && current.protocol == expected.protocol
                    && current.auth == expected.auth =>
            {
                Ok(())
            }
            _ => Err(ProviderError::Io(
                "The admitted provider changed or was disabled.".into(),
            )),
        }
    }

    /// An admitted target can use only the same still-valid credential.
    /// This check cannot refresh a token or adopt a replacement credential.
    pub(crate) fn check_admitted_credential(
        &self,
        expected: &ProviderConfig,
        admitted: Option<&str>,
    ) -> Result<(), ProviderError> {
        let changed =
            || ProviderError::Io("The admitted provider credential changed or expired.".into());
        self.check_admitted_provider(expected)?;
        let current = self
            .resolve_cached_secret(expected)
            .map_err(|_| changed())?;
        if current
            .as_deref()
            .filter(|secret| !secret.trim().is_empty())
            != admitted.filter(|secret| !secret.trim().is_empty())
        {
            return Err(changed());
        }
        self.check_admitted_provider(expected)
    }

    pub(crate) fn admit_model_credential(
        &self,
        expected: &ProviderConfig,
        refresh: bool,
    ) -> Result<AdmittedCredential, ProviderError> {
        self.check_admitted_provider(expected)?;
        let credential = if expected.auth.oauth_preset().is_some() {
            let (tokens, sign_in) = self
                .oauth_grant(expected, refresh, None, true)
                .map_err(oauth_error)?;
            AdmittedCredential {
                access: Some(tokens.access),
                oauth_sign_in: Some(sign_in),
            }
        } else {
            AdmittedCredential::static_access(self.resolve_cached_secret(expected)?)
        };
        self.check_admitted_provider(expected)?;
        Ok(credential)
    }

    pub(crate) fn revalidate_model_credential(
        &self,
        expected: &ProviderConfig,
        credential: &mut AdmittedCredential,
    ) -> Result<(), ProviderError> {
        if expected.auth.oauth_preset().is_none() {
            return self.check_admitted_credential(expected, credential.access.as_deref());
        }
        let changed =
            || ProviderError::Io("The admitted provider credential changed or expired.".into());
        let sign_in = credential.oauth_sign_in.as_deref().ok_or_else(changed)?;
        let (tokens, _) = self
            .oauth_grant(expected, true, Some(sign_in), true)
            .map_err(|_| changed())?;
        self.check_admitted_provider(expected)?;
        credential.access = Some(tokens.access);
        Ok(())
    }

    /// Return only the configured provider's cached credential set for
    /// exact-data review inspection. This cannot refresh or sign in.
    pub(crate) fn resolve_cached_oauth(
        &self,
        provider: &ProviderConfig,
    ) -> Result<Tokens, ProviderError> {
        self.oauth_credential_with_refresh(provider, false)
            .map_err(oauth_error)
    }

    fn resolve_provider_secret(
        &self,
        provider: &ProviderConfig,
        allow_refresh: bool,
    ) -> Result<Option<String>, ProviderError> {
        match &provider.auth {
            AuthSource::None => Ok(None),
            AuthSource::Env { var } => {
                // A stored replacement binding supersedes the host reference
                // for this exact provider; a tombstone stops resolution and
                // the environment never resumes silently.
                if let Some(value) = self.resolve_stored_replacement(provider)? {
                    return Ok(Some(value));
                }
                Ok(std::env::var(var).ok())
            }
            AuthSource::File { path } => {
                if let Some(value) = self.resolve_stored_replacement(provider)? {
                    return Ok(Some(value));
                }
                std::fs::read_to_string(path)
                    .ok()
                    .map(|value| Some(value.trim().to_string()))
                    .ok_or_else(|| {
                        ProviderError::Io(format!("cannot read auth file for {}", provider.id))
                    })
            }
            AuthSource::Inline { secret } => {
                let store = self.secrets.as_ref().ok_or_else(|| {
                    ProviderError::Io("inline credential store is not configured".to_string())
                })?;
                store
                    .decrypt(secret)
                    .map(Some)
                    .map_err(|err| ProviderError::Io(err))
            }
            AuthSource::Antigravity { .. } | AuthSource::OAuth { .. } => self
                .oauth_credential_with_refresh(provider, allow_refresh)
                .map(|tokens| Some(tokens.access))
                .map_err(oauth_error),
        }
    }

    /// Resolve the stored replacement binding for this provider's credential
    /// reference. `Ok(None)` keeps the host reference; `Err` stops resolution
    /// (tombstone, retargeted reference, unknown state or undecryptable value).
    fn resolve_stored_replacement(
        &self,
        provider: &ProviderConfig,
    ) -> Result<Option<String>, ProviderError> {
        let Some(store) = &self.secrets else {
            return Ok(None);
        };
        let identity = match &provider.auth {
            AuthSource::Env { var } => crate::legacy_secrets::env_reference(var),
            AuthSource::File { path } => crate::legacy_secrets::file_reference(path),
            _ => return Ok(None),
        };
        crate::legacy_secrets::resolve(
            store,
            &crate::legacy_secrets::provider_consumer(&provider.id),
            &identity,
        )
        .map_err(ProviderError::Io)
    }

    /// A single refresh or sign-out can act on this provider at a time. Do not
    /// hold the SQLite connection or block another provider's refresh.
    pub(crate) fn oauth_lock(&self, id: &str) -> Result<Arc<Mutex<()>>, OAuthError> {
        let mut locks = self.oauth_locks.lock().map_err(|_| OAuthError::Storage)?;
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return Ok(lock);
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.into(), Arc::downgrade(&lock));
        Ok(lock)
    }

    pub(crate) fn oauth_credential(&self, expected: &ProviderConfig) -> Result<Tokens, OAuthError> {
        self.oauth_credential_with_refresh(expected, true)
    }

    fn oauth_credential_with_refresh(
        &self,
        expected: &ProviderConfig,
        allow_refresh: bool,
    ) -> Result<Tokens, OAuthError> {
        self.oauth_grant(expected, allow_refresh, None, !allow_refresh)
            .map(|(tokens, _)| tokens)
    }

    pub(crate) fn oauth_grant(
        &self,
        expected: &ProviderConfig,
        allow_refresh: bool,
        admitted_sign_in: Option<&str>,
        exact_binding: bool,
    ) -> Result<(Tokens, String), OAuthError> {
        let id = &expected.id;
        let lock = self.oauth_lock(id)?;
        let _locked = if allow_refresh {
            lock.lock().map_err(|_| OAuthError::Storage)?
        } else {
            // A manual sign-in or refresh may hold this lock across HTTP.
            lock.try_lock().map_err(|_| OAuthError::State)?
        };
        let config = self
            .get(id)
            .map_err(|_| OAuthError::Storage)?
            .ok_or(OAuthError::Missing)?;
        if config.endpoint != expected.endpoint
            || config.auth.oauth_preset() != expected.auth.oauth_preset()
            || (exact_binding
                && (!config.enabled
                    || config.auth != expected.auth
                    || config.kind != expected.kind
                    || config.protocol != expected.protocol))
            || !oauth::endpoint_allowed(self, &config)
        {
            return Err(OAuthError::Input("Provider sign-in changed. Try again."));
        }
        let preset = config.auth.oauth_preset().ok_or(OAuthError::Missing)?;
        if preset == "claude" && !self.claude_oauth_allowed()? {
            return Err(OAuthError::Denied);
        }
        let (prior, sign_in) = match self.oauth_row(id)? {
            Some((_, _, sign_in))
                if admitted_sign_in.is_some_and(|admitted| admitted != sign_in) =>
            {
                return Err(OAuthError::State)
            }
            Some((_, true, _)) => return Err(OAuthError::Expired),
            Some((encrypted, false, sign_in)) => {
                (self.decode_oauth_tokens(&encrypted)?, Some(sign_in))
            }
            None if !allow_refresh || admitted_sign_in.is_some() => {
                return Err(OAuthError::Missing)
            }
            None => match &config.auth {
                AuthSource::Antigravity { refresh_pair } => {
                    let pair = self.open_oauth_secret(refresh_pair)?;
                    (
                        Tokens {
                            access: String::new(),
                            refresh: Some(pair.split('|').next().unwrap_or_default().into()),
                            expires_at: Some(0),
                        },
                        None,
                    )
                }
                _ => return Err(OAuthError::Input("Provider is signed out. Sign in again.")),
            },
        };
        if !prior.should_refresh() {
            return Ok((prior, sign_in.ok_or(OAuthError::State)?));
        }
        if !allow_refresh {
            return Err(OAuthError::Expired);
        }
        let spec = Spec::get(preset).ok_or(OAuthError::Protocol)?;
        let refreshed = ClientRegistration::load(self, preset, spec)
            .and_then(|registration| self.oauth_transport.refresh(spec, &registration, &prior));
        match refreshed {
            Ok(tokens) => {
                let sign_in =
                    self.write_refreshed_oauth_row(id, &tokens, false, sign_in.as_deref())?;
                Ok((tokens, sign_in))
            }
            Err(OAuthError::Expired | OAuthError::Denied) => {
                self.write_refreshed_oauth_row(id, &prior, true, sign_in.as_deref())?;
                Err(OAuthError::Expired)
            }
            // The vendor did not refuse the grant. Keep the tokens so that
            // the next call can try again.
            Err(error) => Err(error),
        }
    }

    pub(crate) fn seal_oauth_secret(
        &self,
        value: &str,
    ) -> Result<crate::secret_store::EncryptedSecret, OAuthError> {
        self.secrets
            .as_ref()
            .ok_or(OAuthError::Storage)?
            .encrypt(value)
            .map_err(|_| OAuthError::Storage)
    }

    pub(crate) fn open_oauth_secret(
        &self,
        value: &crate::secret_store::EncryptedSecret,
    ) -> Result<String, OAuthError> {
        self.secrets
            .as_ref()
            .ok_or(OAuthError::Storage)?
            .decrypt(value)
            .map_err(|_| OAuthError::Storage)
    }

    pub(crate) fn oauth_app(&self, preset: &str) -> Result<Option<RegisteredApp>, OAuthError> {
        let raw: Option<String> = self
            .lock()
            .map_err(|_| OAuthError::Storage)?
            .query_row(
                "SELECT config FROM oauth_apps WHERE preset=?1",
                [preset],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| OAuthError::Storage)?;
        raw.map(|raw| serde_json::from_str(&raw).map_err(|_| OAuthError::Storage))
            .transpose()
    }

    pub(crate) fn save_oauth_app(
        &self,
        preset: &str,
        config: &RegisteredApp,
    ) -> Result<(), OAuthError> {
        let config = serde_json::to_string(config).map_err(|_| OAuthError::Storage)?;
        self.lock().map_err(|_| OAuthError::Storage)?.execute(
            "INSERT INTO oauth_apps (preset, config) VALUES (?1, ?2) ON CONFLICT(preset) DO UPDATE SET config=excluded.config",
            params![preset, config],
        ).map_err(|_| OAuthError::Storage)?;
        Ok(())
    }

    pub(crate) fn claude_oauth_allowed(&self) -> Result<bool, OAuthError> {
        Ok(self
            .lock()
            .map_err(|_| OAuthError::Storage)?
            .query_row(
                "SELECT enabled FROM oauth_settings WHERE name='allow_claude'",
                [],
                |r| r.get::<_, bool>(0),
            )
            .optional()
            .map_err(|_| OAuthError::Storage)?
            .unwrap_or(false))
    }

    pub(crate) fn set_claude_oauth_allowed(&self, allowed: bool) -> Result<(), OAuthError> {
        self.lock()
            .map_err(|_| OAuthError::Storage)?
            .execute(
                "INSERT INTO oauth_settings (name, enabled) VALUES ('allow_claude', ?1)
             ON CONFLICT(name) DO UPDATE SET enabled=excluded.enabled",
                [allowed],
            )
            .map_err(|_| OAuthError::Storage)?;
        Ok(())
    }

    pub(crate) fn same_sign_in(&self, id: &str, expected: &str) -> bool {
        matches!(self.oauth_row(id), Ok(Some((_, false, sign_in))) if sign_in == expected)
    }

    fn oauth_row(&self, id: &str) -> Result<Option<(String, bool, String)>, OAuthError> {
        self.lock()
            .map_err(|_| OAuthError::Storage)?
            .query_row(
                "SELECT encrypted, expired, sign_in FROM oauth_credentials WHERE provider_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|_| OAuthError::Storage)
    }

    fn decode_oauth_tokens(&self, encrypted: &str) -> Result<Tokens, OAuthError> {
        let encrypted = serde_json::from_str(encrypted).map_err(|_| OAuthError::Storage)?;
        serde_json::from_str(&self.open_oauth_secret(&encrypted)?).map_err(|_| OAuthError::Storage)
    }

    pub(crate) fn oauth_tokens(&self, id: &str) -> Result<Option<Tokens>, OAuthError> {
        self.oauth_row(id)?
            .map(|(row, _, _)| self.decode_oauth_tokens(&row))
            .transpose()
    }

    fn encrypt_tokens(&self, tokens: &Tokens) -> Result<String, OAuthError> {
        let raw = serde_json::to_string(tokens).map_err(|_| OAuthError::Storage)?;
        let encrypted = self.seal_oauth_secret(&raw)?;
        serde_json::to_string(&encrypted).map_err(|_| OAuthError::Storage)
    }

    /// Refresh replaces the tokens, not the sign-in. A stale refresh must not
    /// restore a sign-in that was removed or replaced during OAuth I/O.
    fn write_refreshed_oauth_row(
        &self,
        id: &str,
        tokens: &Tokens,
        expired: bool,
        sign_in: Option<&str>,
    ) -> Result<String, OAuthError> {
        let encrypted = self.encrypt_tokens(tokens)?;
        let conn = self.lock().map_err(|_| OAuthError::Storage)?;
        let fresh = Uuid::new_v4().to_string();
        let (changed, sign_in) = match sign_in {
            Some(sign_in) => (conn.execute(
                "UPDATE oauth_credentials SET encrypted=?2, expired=?3 WHERE provider_id=?1 AND sign_in=?4",
                params![id, encrypted, expired, sign_in],
            ), sign_in),
            None => (conn.execute(
                "INSERT INTO oauth_credentials (provider_id, encrypted, expired, sign_in)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(provider_id) DO NOTHING",
                params![id, encrypted, expired, fresh],
            ), fresh.as_str()),
        };
        if changed.map_err(|_| OAuthError::Storage)? != 1 {
            return Err(OAuthError::State);
        }
        Ok(sign_in.to_owned())
    }

    #[cfg(test)]
    pub(crate) fn expire_oauth_fixture_token(&self, id: &str) {
        let mut tokens = self.oauth_tokens(id).unwrap().unwrap();
        tokens.expires_at = Some(0);
        let sign_in = self.oauth_row(id).unwrap().unwrap().2;
        self.write_refreshed_oauth_row(id, &tokens, false, Some(&sign_in))
            .unwrap();
    }

    pub(crate) fn install_oauth_tokens(
        &self,
        expected: &ProviderConfig,
        endpoint: &str,
        auth: AuthSource,
        tokens: &Tokens,
    ) -> Result<(), OAuthError> {
        let id = &expected.id;
        let lock = self.oauth_lock(id)?;
        let _locked = lock.lock().map_err(|_| OAuthError::Storage)?;
        let config = self
            .get(id)
            .map_err(|_| OAuthError::Storage)?
            .ok_or(OAuthError::Missing)?;
        if config.auth != expected.auth || config.endpoint != expected.endpoint {
            return Err(OAuthError::Input(
                "Provider settings changed. Start sign-in again.",
            ));
        }
        let encrypted = self.encrypt_tokens(tokens)?;
        let auth = serde_json::to_string(&auth).map_err(|_| OAuthError::Storage)?;
        let mut conn = self.lock().map_err(|_| OAuthError::Storage)?;
        let tx = conn.transaction().map_err(|_| OAuthError::Storage)?;
        tx.execute(
            "UPDATE providers SET auth=?2, endpoint=?3 WHERE id=?1",
            params![id, auth, endpoint],
        )
        .map_err(|_| OAuthError::Storage)?;
        save_oauth_row(&tx, id, &encrypted, false)?;
        tx.commit().map_err(|_| OAuthError::Storage)
    }

    pub(crate) fn add_oauth_provider(
        &self,
        config: &ProviderConfig,
        tokens: &Tokens,
    ) -> Result<(), OAuthError> {
        Self::validate(config).map_err(|_| OAuthError::Storage)?;
        let encrypted = self.encrypt_tokens(tokens)?;
        let mut conn = self.lock().map_err(|_| OAuthError::Storage)?;
        let tx = conn.transaction().map_err(|_| OAuthError::Storage)?;
        Self::save_config(&tx, config).map_err(|_| OAuthError::Storage)?;
        save_oauth_row(&tx, &config.id, &encrypted, false)?;
        tx.commit().map_err(|_| OAuthError::Storage)
    }

    pub(crate) fn remove_legacy_antigravity(&self, id: &str) -> Result<(), OAuthError> {
        self.lock().map_err(|_| OAuthError::Storage)?.execute(
            "UPDATE providers SET auth='{\"type\":\"oauth\",\"preset\":\"gemini-cli\"}' WHERE id=?1", [id],
        ).map_err(|_| OAuthError::Storage)?;
        Ok(())
    }

    pub(crate) fn clear_oauth_tokens(&self, id: &str) -> Result<(), OAuthError> {
        self.lock()
            .map_err(|_| OAuthError::Storage)?
            .execute("DELETE FROM oauth_credentials WHERE provider_id=?1", [id])
            .map_err(|_| OAuthError::Storage)?;
        Ok(())
    }

    /// The consumer key and current reference identity of a provider whose
    /// credential is an environment variable or a file reference. Other auth
    /// types keep their own stored credential and refuse this surface.
    fn legacy_secret_consumer(&self, id: &str) -> Result<(String, String), ProviderError> {
        let provider = self
            .get(id)?
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        let identity = match &provider.auth {
            AuthSource::Env { var } => crate::legacy_secrets::env_reference(var),
            AuthSource::File { path } => crate::legacy_secrets::file_reference(path),
            AuthSource::Inline { .. } => {
                return Err(ProviderError::Invalid(
                    "this provider stores its credential inline; use Replace key".to_string(),
                ))
            }
            AuthSource::OAuth { .. } | AuthSource::Antigravity { .. } => {
                return Err(ProviderError::Invalid(
                    "this provider signs in; use provider sign-in".to_string(),
                ))
            }
            AuthSource::None => {
                return Err(ProviderError::Invalid(
                    "this provider declares no credential reference".to_string(),
                ))
            }
        };
        Ok((
            crate::legacy_secrets::provider_consumer(&provider.id),
            identity,
        ))
    }

    fn legacy_secret_store(&self) -> Result<Arc<SecretStore>, ProviderError> {
        self.secrets.clone().ok_or_else(|| {
            ProviderError::Io("the stored secret store is not configured".to_string())
        })
    }

    /// Presence and identity of the stored replacement binding for a provider
    /// credential reference. Never carries the secret.
    pub fn legacy_secret_status(
        &self,
        id: &str,
    ) -> Result<crate::legacy_secrets::LegacyBindingStatus, ProviderError> {
        let provider = self
            .get(id)?
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        let store = self.legacy_secret_store()?;
        let consumer = crate::legacy_secrets::provider_consumer(&provider.id);
        let current = match &provider.auth {
            AuthSource::Env { var } => crate::legacy_secrets::env_reference(var),
            AuthSource::File { path } => crate::legacy_secrets::file_reference(path),
            _ => String::new(),
        };
        if current.is_empty() {
            // The credential is no longer an environment or file reference.
            // Report any stored row honestly: it cannot be delivered.
            return match store.legacy_binding(&consumer).map_err(ProviderError::Io)? {
                None => Ok(crate::legacy_secrets::LegacyBindingStatus {
                    present: false,
                    state: None,
                    stale: false,
                    identity: None,
                    created_at: None,
                    updated_at: None,
                }),
                Some(row) => {
                    let state = match row.state.as_str() {
                        "active" => Some(crate::legacy_secrets::LegacyBindingState::Active),
                        "removed" => Some(crate::legacy_secrets::LegacyBindingState::Removed),
                        _ => {
                            return Err(ProviderError::Io(format!(
                                "stored secret binding has an unknown state '{}'",
                                row.state
                            )))
                        }
                    };
                    Ok(crate::legacy_secrets::LegacyBindingStatus {
                        present: false,
                        state,
                        stale: true,
                        identity: Some(row.identity),
                        created_at: Some(row.created_at),
                        updated_at: Some(row.updated_at),
                    })
                }
            };
        }
        crate::legacy_secrets::binding_status(&store, &consumer, &current)
            .map_err(ProviderError::Io)
    }

    /// Store a replacement secret for a provider environment or file
    /// reference. An active binding is refused; rotate it instead.
    pub fn set_legacy_secret(
        &self,
        id: &str,
        value: &str,
    ) -> Result<crate::legacy_secrets::LegacyBindingStatus, ProviderError> {
        let (consumer, identity) = self.legacy_secret_consumer(id)?;
        let store = self.legacy_secret_store()?;
        crate::legacy_secrets::set_binding(&store, &consumer, &identity, value)
            .map_err(ProviderError::Io)
    }

    /// Replace the stored value of an active binding. The reference identity
    /// is immutable: a changed reference keeps the old binding out of service.
    pub fn rotate_legacy_secret(
        &self,
        id: &str,
        value: &str,
    ) -> Result<crate::legacy_secrets::LegacyBindingStatus, ProviderError> {
        let (consumer, identity) = self.legacy_secret_consumer(id)?;
        let store = self.legacy_secret_store()?;
        crate::legacy_secrets::rotate_binding(&store, &consumer, &identity, value)
            .map_err(ProviderError::Io)
    }

    /// Remove the stored replacement as a tombstone. Resolution stops and the
    /// host reference does not resume. Removal is not gated on the current
    /// reference: a tombstone is the strongest stop.
    pub fn remove_legacy_secret(
        &self,
        id: &str,
    ) -> Result<crate::legacy_secrets::LegacyBindingStatus, ProviderError> {
        self.get(id)?
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        let store = self.legacy_secret_store()?;
        crate::legacy_secrets::remove_binding(&store, &crate::legacy_secrets::provider_consumer(id))
            .map_err(ProviderError::Io)
    }
}

fn save_oauth_row(
    conn: &Connection,
    id: &str,
    encrypted: &str,
    expired: bool,
) -> Result<(), OAuthError> {
    conn.execute(
        "INSERT INTO oauth_credentials (provider_id, encrypted, expired, sign_in) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(provider_id) DO UPDATE SET encrypted=excluded.encrypted, expired=excluded.expired, sign_in=excluded.sign_in",
        params![id, encrypted, expired, Uuid::new_v4().to_string()],
    ).map_err(|_| OAuthError::Storage)?;
    Ok(())
}

fn oauth_error(error: oauth::Error) -> ProviderError {
    ProviderError::Io(error.to_string())
}

#[cfg(test)]
mod refresh_failure_tests {
    use super::*;
    use crate::controller::Controller;
    use std::io::{Read, Write};

    fn signed_in(ctl: &Controller, preset: &str, endpoint: &str) -> ProviderConfig {
        crate::provider_oauth::use_mock(&ctl.providers, endpoint);
        let provider: ProviderConfig = serde_json::from_value(serde_json::json!({
            "id":"oauth-fixture","name":"Fixture","kind":"hosted","enabled":true,
            "auth":{"type":"oauth","preset":preset},"protocol":"openai",
            "endpoint":endpoint,"model":"fixture","models":[]
        }))
        .unwrap();
        ctl.providers
            .add_oauth_provider(
                &provider,
                &Tokens {
                    access: "fixture-old-access".into(),
                    refresh: Some("fixture-refresh".into()),
                    expires_at: Some(1),
                },
            )
            .unwrap();
        provider
    }

    /// Answer one token request with each reply, then return the provider's
    /// status after each call.
    fn refresh_with(preset: &str, replies: Vec<(u16, serde_json::Value)>) -> Vec<(bool, bool)> {
        let dir = Controller::scratch("oauth-refresh-replies");
        let ctl = Controller::open_fixture(&dir, 1).unwrap();
        let server = std::sync::Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let provider = signed_in(&ctl, preset, &format!("http://{}", server.server_addr()));
        let mock = server.clone();
        let calls = replies.len();
        let worker = std::thread::spawn(move || {
            for (status, body) in replies {
                let Some(request) = mock
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .unwrap()
                else {
                    return;
                };
                request
                    .respond(
                        tiny_http::Response::from_string(body.to_string()).with_status_code(status),
                    )
                    .unwrap();
            }
        });
        let seen = (0..calls)
            .map(|_| {
                let refreshed = ctl.providers.oauth_credential(&provider).is_ok();
                let present = matches!(
                    ctl.providers.auth_status(&provider.id).unwrap(),
                    AuthStatus::Present
                );
                (refreshed, present)
            })
            .collect();
        server.unblock();
        worker.join().unwrap();
        drop(ctl);
        std::fs::remove_dir_all(dir).unwrap();
        seen
    }

    fn good() -> (u16, serde_json::Value) {
        (
            200,
            serde_json::json!({"access_token":"fixture-new-access","expires_in":3600}),
        )
    }

    const KEPT: (bool, bool) = (false, true);

    #[test]
    fn a_server_error_or_an_unclear_refusal_keeps_the_sign_in() {
        for first in [
            (503, serde_json::json!({})),
            (429, serde_json::json!({"error":"slow_down"})),
            (403, serde_json::json!({})),
            (400, serde_json::json!({"error":"temporarily_unavailable"})),
        ] {
            let status = first.0;
            assert_eq!(
                refresh_with("codex", vec![first, good()]),
                [KEPT, (true, true)],
                "HTTP {status}"
            );
        }
    }

    #[test]
    fn a_past_copilot_expiry_keeps_the_sign_in() {
        let token = |expires_at: i64| {
            (
                200,
                serde_json::json!({"token":"fixture-new-access","expires_at":expires_at}),
            )
        };
        assert_eq!(
            refresh_with(
                "github_copilot",
                vec![
                    (503, serde_json::json!({})),
                    token(1),
                    token(chrono::Utc::now().timestamp() + 3600),
                ],
            ),
            [KEPT, KEPT, (true, true)]
        );
    }

    #[test]
    fn a_refused_grant_expires_the_sign_in() {
        for reply in [
            (400, serde_json::json!({"error":"invalid_grant"})),
            (
                401,
                serde_json::json!({"error":{"code":"refresh_token_reused"}}),
            ),
            (
                400,
                serde_json::json!({"error":{"code":"refresh_token_expired"}}),
            ),
        ] {
            let body = reply.1.to_string();
            assert_eq!(
                refresh_with("codex", vec![reply]),
                [(false, false)],
                "{body}"
            );
        }
    }

    #[test]
    fn unreachable_sign_in_service_keeps_the_stored_tokens() {
        let dir = Controller::scratch("oauth-refresh-offline");
        let ctl = Controller::open_fixture(&dir, 1).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let provider = signed_in(&ctl, "codex", &endpoint);
        let worker = std::thread::spawn(move || {
            // The first connection closes without a reply.
            drop(listener.accept().unwrap());
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            while !request.ends_with(b"}") {
                let read = stream.read(&mut chunk).unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
            }
            let body = r#"{"access_token":"fixture-new-access","expires_in":3600}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        assert!(ctl.providers.oauth_credential(&provider).is_err());
        assert!(matches!(
            ctl.providers.auth_status(&provider.id).unwrap(),
            AuthStatus::Present
        ));
        let tokens = ctl
            .providers
            .oauth_credential(&provider)
            .unwrap_or_else(|error| panic!("the next call must try again: {error}"));
        assert_eq!(tokens.access, "fixture-new-access");
        worker.join().unwrap();
        drop(ctl);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
