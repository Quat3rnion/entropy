//! Provider configuration and authentication references.
//!
//! The store never holds a credential value. It records where the controller
//! host should read one (environment variable or file) and reports only
//! presence, so secrets cannot leak through the API, logs or traces.

use crate::secret_store::SecretStore;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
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
    /// Model IDs discovered from the provider's models endpoint.
    #[serde(default)]
    pub models: Vec<String>,
    /// Operator-set limit on concurrent inference requests to this provider.
    /// None means unlimited. Enforced by the controller's concurrency gates.
    #[serde(default)]
    pub max_concurrency: Option<u64>,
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

pub struct ProviderStore {
    conn: Mutex<Connection>,
    secrets: Option<Arc<SecretStore>>,
}

impl ProviderStore {
    pub fn open_in_memory() -> Result<Self, ProviderError> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, ProviderError> {
        let conn = Connection::open(path).map_err(|e| ProviderError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS providers (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL,
                 model TEXT NOT NULL, endpoint TEXT, auth TEXT NOT NULL,
                 enabled INTEGER NOT NULL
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
        let _ = conn.execute(
            "ALTER TABLE providers ADD COLUMN max_concurrency INTEGER",
            [],
        );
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
        Ok(Self {
            conn: Mutex::new(conn),
            secrets: None,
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
        if config.name.trim().is_empty() || config.model.trim().is_empty() {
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
            _ => {
                return Err(ProviderError::Invalid(
                    "invalid authentication reference".to_string(),
                ))
            }
        }
        Ok(())
    }

    pub fn upsert(&self, config: &ProviderConfig) -> Result<ProviderConfig, ProviderError> {
        Self::validate(config)?;
        let conn = self.lock()?;
        let auth =
            serde_json::to_string(&config.auth).map_err(|e| ProviderError::Io(e.to_string()))?;
        conn.execute(
            "INSERT INTO providers (id, name, kind, model, endpoint, auth, protocol, models, enabled, context_windows, modalities, models_dev_provider)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, kind=excluded.kind,
               model=excluded.model, endpoint=excluded.endpoint, auth=excluded.auth,
               protocol=excluded.protocol, models=excluded.models, enabled=excluded.enabled,
               context_windows=excluded.context_windows, modalities=excluded.modalities,
               models_dev_provider=excluded.models_dev_provider",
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
            ],
        )
        .map_err(|e| ProviderError::Io(e.to_string()))?;
        Ok(config.clone())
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
        self.upsert(&ProviderConfig {
            id: format!("prv-{}", Uuid::new_v4()),
            name: name.to_string(),
            kind,
            model: model.to_string(),
            endpoint: endpoint.map(str::to_string),
            auth,
            protocol,
            models: Vec::new(),
            max_concurrency: None,
            context_windows: Default::default(),
            modalities: Default::default(),
            models_dev_provider: None,
            enabled: true,
        })
    }

    pub fn list(&self) -> Result<Vec<ProviderConfig>, ProviderError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT id, name, kind, model, endpoint, auth, protocol, models, max_concurrency, enabled, context_windows, modalities, models_dev_provider FROM providers ORDER BY name")
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let kind: String = row.get(2)?;
                let auth: String = row.get(5)?;
                let protocol: String = row.get(6)?;
                let models: String = row.get(7)?;
                let max_concurrency: Option<i64> = row.get(8)?;
                let enabled: i64 = row.get(9)?;
                let windows: String = row.get(10)?;
                let modalities: String = row.get(11)?;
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
                    max_concurrency: max_concurrency
                        .filter(|value| *value > 0)
                        .map(|value| value as u64),
                    context_windows: serde_json::from_str(&windows).unwrap_or_default(),
                    modalities: serde_json::from_str(&modalities).unwrap_or_default(),
                    models_dev_provider: row.get(12)?,
                    enabled: enabled != 0,
                })
            })
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| ProviderError::Io(e.to_string()))
    }

    pub fn get(&self, id: &str) -> Result<Option<ProviderConfig>, ProviderError> {
        Ok(self.list()?.into_iter().find(|provider| provider.id == id))
    }

    pub fn delete(&self, id: &str) -> Result<(), ProviderError> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM providers WHERE id = ?1", params![id])
            .map_err(|e| ProviderError::Io(e.to_string()))?;
        Ok(())
    }

    /// Report only whether the referenced credential exists on this host.
    pub fn auth_status(&self, id: &str) -> Result<AuthStatus, ProviderError> {
        let provider = self
            .get(id)?
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        Ok(match provider.auth {
            AuthSource::None => AuthStatus::NotRequired,
            AuthSource::Env { var } => match std::env::var(&var) {
                Ok(value) if !value.trim().is_empty() => AuthStatus::Present,
                Ok(_) => AuthStatus::Missing {
                    source: format!("env:{var}"),
                },
                Err(_) => AuthStatus::Missing {
                    source: format!("env:{var}"),
                },
            },
            AuthSource::File { path } => match std::fs::metadata(&path) {
                Ok(meta) if meta.len() > 0 => AuthStatus::Present,
                Ok(_) => AuthStatus::Invalid {
                    source: format!("file:{path}"),
                    reason: "file is empty".to_string(),
                },
                Err(_) => AuthStatus::Missing {
                    source: format!("file:{path}"),
                },
            },
            AuthSource::Inline { .. } => AuthStatus::Present,
            AuthSource::Antigravity { .. } => AuthStatus::Present,
        })
    }

    /// Resolve a credential for internal model use only. Never expose this
    /// value through the API, traces or logs.
    pub fn resolve_secret(&self, id: &str) -> Result<Option<String>, ProviderError> {
        let provider = self
            .get(id)?
            .ok_or_else(|| ProviderError::NotFound(id.to_string()))?;
        match provider.auth {
            AuthSource::None => Ok(None),
            AuthSource::Env { var } => Ok(std::env::var(var).ok()),
            AuthSource::File { path } => std::fs::read_to_string(path)
                .ok()
                .map(|value| Some(value.trim().to_string()))
                .ok_or_else(|| ProviderError::Io(format!("cannot read auth file for {id}"))),
            AuthSource::Inline { secret } => {
                let store = self.secrets.as_ref().ok_or_else(|| {
                    ProviderError::Io("inline credential store is not configured".to_string())
                })?;
                store
                    .decrypt(&secret)
                    .map(Some)
                    .map_err(|err| ProviderError::Io(err))
            }
            AuthSource::Antigravity { refresh_pair } => {
                let store = self.secrets.as_ref().ok_or_else(|| {
                    ProviderError::Io("inline credential store is not configured".to_string())
                })?;
                let pair = store
                    .decrypt(&refresh_pair)
                    .map_err(|err| ProviderError::Io(err))?;
                // The refresh pair is the credential: exchange it for a fresh
                // access token on every use.
                crate::antigravity::refresh(&pair)
                    .map(|session| Some(session.access_token))
                    .map_err(|err| ProviderError::Io(err.to_string()))
            }
        }
    }
}
