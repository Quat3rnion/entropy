//! Plugin runtime and SDK.
//!
//! Plugins are Lua modules with a versioned manifest. The controller grants
//! SDK domains at enable time; Lua never receives filesystem, process or
//! network access. Events are typed, additive JSON objects. Observer hooks
//! fail open; control hooks can block or modify an event only when granted.

use chrono::{DateTime, Utc};
use mlua::{Function, Lua, LuaSerdeExt, RegistryKey, Value as LuaValue};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub use crate::plugin_package::{PackageInfo, PanelKind, PluginPanel, PluginRuntime};
use crate::plugin_runtime::{self, Invocation};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PluginScope {
    #[default]
    Global,
    Project {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub scope: PluginScope,
    /// Declarative settings schema: the web UI renders these fields as a
    /// config form, so no plugin configuration is hand-edited. Values are
    /// stored as config JSON through the normal plugin config endpoints.
    #[serde(default)]
    pub settings: Vec<PluginSetting>,
}

/// One renderable setting: a typed field with bounds and an optional enum of
/// choices. Secrets are write-only: the UI shows the field but the controller
/// never returns the stored value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSetting {
    pub key: String,
    pub label: String,
    /// text | number | boolean | secret | select
    pub kind: String,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub description: String,
    /// Required for kind=select.
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub required: bool,
}

impl PluginSetting {
    pub fn validate_value(&self, value: &Value) -> Result<(), String> {
        match self.issue(value) {
            None => Ok(()),
            Some(issue) => Err(self.issue_message(issue)),
        }
    }

    fn issue_message(&self, issue: ConfigIssue) -> String {
        use ConfigIssue::*;
        let label = &self.label;
        match issue {
            Required => format!("'{label}' is required"),
            WrongType => match self.kind.as_str() {
                "number" => format!("'{label}' must be a number"),
                "boolean" => format!("'{label}' must be true or false"),
                _ => format!("'{label}' must be text"),
            },
            InvalidChoice => format!("'{label}' must be one of: {}", self.choices.join(", ")),
            UnknownKind => format!("setting '{}' has unknown kind", self.key),
        }
    }

    fn issue(&self, value: &Value) -> Option<ConfigIssue> {
        use ConfigIssue::*;
        let required = || self.required.then_some(Required);
        match self.kind.as_str() {
            "text" | "secret" | "select" => match value {
                Value::Null => required(),
                Value::String(text) if text.trim().is_empty() => required(),
                Value::String(text)
                    if self.kind == "select"
                        && !self.choices.is_empty()
                        && !self.choices.contains(text) =>
                {
                    Some(InvalidChoice)
                }
                Value::String(_) => None,
                _ => Some(WrongType),
            },
            "number" if value.is_number() => None,
            "boolean" if value.is_boolean() => None,
            "number" | "boolean" if value.is_null() => required(),
            "number" | "boolean" => Some(WrongType),
            _ => Some(UnknownKind),
        }
    }
}

#[derive(Clone, Copy)]
enum ConfigIssue {
    Required,
    WrongType,
    InvalidChoice,
    UnknownKind,
}

impl ConfigIssue {
    fn code(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::WrongType => "wrong_type",
            Self::InvalidChoice => "invalid_choice",
            Self::UnknownKind => "unknown_kind",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginConfigDiagnostic {
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    code: &'static str,
    #[serde(skip)]
    message: String,
}

fn equivalent_config_value(old: &Value, new: &Value) -> bool {
    match (old, new) {
        (Value::Number(a), Value::Number(b)) if a != b => {
            let (integer, float) = match (a.as_i128(), b.as_i128()) {
                (Some(integer), None) => (integer, b.as_f64()),
                (None, Some(integer)) => (integer, a.as_f64()),
                _ => return false,
            };
            // Compare the float's exact integer conversion to the stored
            // integer. A rounded large integer therefore remains different.
            float.is_some_and(|float| {
                float.is_finite() && float.fract() == 0.0 && float as i128 == integer
            })
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(old, new)| equivalent_config_value(old, new))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, old)| {
                    b.get(key)
                        .is_some_and(|new| equivalent_config_value(old, new))
                })
        }
        _ => old == new,
    }
}

fn config_diagnostics(
    settings: &[PluginSetting],
    config: &Value,
    previous: Option<&Value>,
) -> Vec<PluginConfigDiagnostic> {
    if settings.is_empty() {
        return Vec::new();
    }
    let Some(config) = config.as_object() else {
        return vec![PluginConfigDiagnostic {
            key: None,
            code: "invalid_config",
            message: "config must be an object".into(),
        }];
    };
    let unknown = config
        .iter()
        .filter(|(key, value)| {
            previous.is_none_or(|config| config.get(key.as_str()) != Some(*value))
                && !settings.iter().any(|field| field.key == **key)
        })
        .map(|(key, _)| PluginConfigDiagnostic {
            key: Some(key.clone()),
            code: "unknown_setting",
            message: format!("unknown setting '{key}'; see the plugin manifest for allowed keys"),
        });
    let fields = settings.iter().filter_map(|field| {
        let issue = field.issue(config.get(&field.key).unwrap_or(&Value::Null))?;
        Some(PluginConfigDiagnostic {
            key: Some(field.key.clone()),
            code: issue.code(),
            message: field.issue_message(issue),
        })
    });
    unknown.chain(fields).collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRecord {
    pub manifest: PluginManifest,
    pub source: String,
    pub config: Value,
    pub enabled: bool,
    pub trusted: bool,
    pub status: String,
    pub error: Option<String>,
    pub installed_at: DateTime<Utc>,
    #[serde(flatten)]
    pub package: Option<PackageInfo>,
}

impl PluginRecord {
    pub(crate) fn public(mut self) -> Self {
        if let Some(package) = self.package.as_mut() {
            self.source.clear();
            if !self.enabled
                || !self.trusted
                || !self.manifest.capabilities.iter().any(|c| c == "ui:panels")
            {
                for panel in &mut package.panels {
                    panel.html.clear();
                }
            }
        }
        if let Some(config) = self.config.as_object_mut() {
            for setting in &self.manifest.settings {
                if setting.kind == "secret" && config.contains_key(&setting.key) {
                    config.insert(setting.key.clone(), json!("[configured]"));
                }
            }
        }
        for setting in &mut self.manifest.settings {
            if setting.kind == "secret" {
                setting.default = Value::Null;
            }
        }
        self
    }

    pub(crate) fn public_metadata(&self) -> Self {
        Self {
            manifest: self.manifest.clone(),
            source: String::new(),
            config: self.config.clone(),
            enabled: self.enabled,
            trusted: self.trusted,
            status: self.status.clone(),
            error: None,
            installed_at: self.installed_at,
            package: None,
        }
    }

    pub(crate) fn scope(&self) -> String {
        match &self.manifest.scope {
            PluginScope::Global => "global".into(),
            PluginScope::Project { id } => format!("project:{id}"),
        }
    }

    pub(crate) fn applies_to(&self, project: Option<&str>) -> bool {
        match &self.manifest.scope {
            PluginScope::Global => true,
            PluginScope::Project { id } => project == Some(id.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRegistration {
    pub plugin_id: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    pub schema: Value,
}

impl PluginRegistration {
    pub(crate) fn dispatch_name(&self) -> String {
        let candidate = format!(
            "plugin_{}_{}_{}",
            self.plugin_id.len(),
            self.plugin_id,
            self.name
        );
        if candidate.len() <= 64 {
            candidate
        } else {
            let hash = crate::types::revision_of(candidate.as_bytes());
            format!(
                "plugin_{}_{}",
                &self.plugin_id[..self.plugin_id.len().min(16)],
                &hash[..32]
            )
        }
    }

    pub(crate) fn tool_schema(&self) -> Value {
        json!({"name": self.dispatch_name(), "description": self.description, "input_schema": self.schema})
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginReceipt {
    pub id: String,
    pub plugin_id: String,
    pub event: String,
    pub ok: bool,
    pub detail: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HookOutcome {
    pub blocked: Option<String>,
    pub errors: Vec<String>,
    pub logs: Vec<String>,
    pub handled: usize,
    pub registrations: Vec<PluginRegistration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    Invalid(String),
    Config(Vec<PluginConfigDiagnostic>),
    NotFound(String),
    Runtime(String),
    Io(String),
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "invalid plugin: {msg}"),
            Self::Config(diagnostics) => write!(
                f,
                "invalid plugin: {}",
                diagnostics
                    .first()
                    .map_or("invalid config", |issue| &issue.message)
            ),
            Self::NotFound(id) => write!(f, "no plugin {id}"),
            Self::Runtime(msg) => write!(f, "plugin runtime: {msg}"),
            Self::Io(msg) => write!(f, "plugin error: {msg}"),
        }
    }
}
impl std::error::Error for PluginError {}

pub const OBSERVER_EVENTS: &[&str] = &[
    "session_start",
    "session_end",
    "agent_start",
    "agent_end",
    "turn_start",
    "turn_end",
    "message",
    "tool_call",
    "tool_result",
    "model_request",
    "model_response",
];

pub const CONTROL_EVENTS: &[&str] = &["tool_call", "model_request", "permission_evaluate"];

#[derive(Debug, Clone)]
pub struct PluginStore {
    conn: Arc<Mutex<Connection>>,
    changes: Arc<Mutex<()>>,
    phone: bool,
}

impl PluginStore {
    pub fn open(path: &Path) -> Result<Self, PluginError> {
        let conn = Connection::open(path).map_err(|e| PluginError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS plugins (
                 id TEXT PRIMARY KEY, manifest TEXT NOT NULL, source TEXT NOT NULL,
                 config TEXT NOT NULL, enabled INTEGER NOT NULL, trusted INTEGER NOT NULL,
                 status TEXT NOT NULL, error TEXT, installed_at TEXT NOT NULL,
                 package TEXT NOT NULL DEFAULT 'null'
             );
             CREATE TABLE IF NOT EXISTS plugin_storage (
                 plugin_id TEXT NOT NULL, scope TEXT NOT NULL, key TEXT NOT NULL,
                 value TEXT NOT NULL, updated_at TEXT NOT NULL,
                 PRIMARY KEY (plugin_id, scope, key)
             );
             CREATE TABLE IF NOT EXISTS plugin_receipts (
                 id TEXT PRIMARY KEY, plugin_id TEXT NOT NULL, event TEXT NOT NULL,
                 ok INTEGER NOT NULL, detail TEXT NOT NULL, at TEXT NOT NULL
             );",
        )
        .map_err(|e| PluginError::Io(e.to_string()))?;
        if conn.prepare("SELECT package FROM plugins LIMIT 0").is_err() {
            conn.execute(
                "ALTER TABLE plugins ADD COLUMN package TEXT NOT NULL DEFAULT 'null'",
                [],
            )
            .map_err(|e| PluginError::Io(e.to_string()))?;
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            changes: Arc::new(Mutex::new(())),
            phone: false,
        })
    }

    pub fn open_in_memory() -> Result<Self, PluginError> {
        Self::open(Path::new(":memory:"))
    }

    pub(crate) fn for_phone(mut self, phone: bool) -> Self {
        self.phone = phone;
        self
    }

    pub(crate) fn permits_runtime(&self, record: &PluginRecord) -> bool {
        !self.phone
            || record
                .package
                .as_ref()
                .is_none_or(|pkg| !pkg.runtime.is_process())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, PluginError> {
        self.conn
            .lock()
            .map_err(|e| PluginError::Io(format!("lock: {e}")))
    }

    /// Install or replace a plugin. New plugins start untrusted and disabled:
    /// an operator must grant capabilities before any code runs.
    pub fn upsert(
        &self,
        manifest: &PluginManifest,
        source: &str,
        config: &Value,
    ) -> Result<PluginRecord, PluginError> {
        self.propose(manifest, source, config, None)
    }

    pub(crate) fn propose(
        &self,
        manifest: &PluginManifest,
        source: &str,
        config: &Value,
        package: Option<PackageInfo>,
    ) -> Result<PluginRecord, PluginError> {
        let _change = self.change()?;
        if manifest.id.trim().is_empty() || manifest.name.trim().is_empty() {
            return Err(PluginError::Invalid(
                "plugin id and name are required".to_string(),
            ));
        }
        if manifest.version.trim().is_empty() {
            return Err(PluginError::Invalid(
                "plugin version is required".to_string(),
            ));
        }
        let previous = self.get_with_source(&manifest.id, false)?;
        if package.is_none() && previous.as_ref().is_some_and(|r| r.package.is_some()) {
            return Err(PluginError::Invalid(
                "replace packages using the install route".into(),
            ));
        }
        let mut config = config.clone();
        if package.is_some() {
            let mut merged = serde_json::Map::new();
            if let Some(old) = previous.filter(|old| old.manifest.scope == manifest.scope) {
                for field in &manifest.settings {
                    let was_secret = old
                        .manifest
                        .settings
                        .iter()
                        .any(|old| old.key == field.key && old.kind == "secret");
                    if was_secret && field.kind != "secret" {
                        continue;
                    }
                    if let Some(value) = old.config.get(&field.key) {
                        merged.insert(field.key.clone(), value.clone());
                    }
                }
            }
            for (key, value) in config.as_object().into_iter().flatten() {
                merged.insert(key.clone(), value.clone());
            }
            for setting in &manifest.settings {
                if !setting.default.is_null() {
                    merged
                        .entry(&setting.key)
                        .or_insert_with(|| setting.default.clone());
                }
            }
            config = Value::Object(merged);
        }
        let record = PluginRecord {
            manifest: manifest.clone(),
            source: source.to_string(),
            config,
            enabled: false,
            trusted: false,
            status: "proposed".to_string(),
            error: None,
            installed_at: Utc::now(),
            package,
        };
        self.save(&record)?;
        Ok(record)
    }

    fn change(&self) -> Result<std::sync::MutexGuard<'_, ()>, PluginError> {
        self.changes
            .lock()
            .map_err(|e| PluginError::Io(e.to_string()))
    }

    /// Insert an exact prebuilt record only while its id is free. The
    /// agent-proposed lifecycle stages inert records (proposed, untrusted,
    /// disabled) this way; it fails closed when the id is already taken.
    pub(crate) fn insert_staged(&self, record: &PluginRecord) -> Result<(), PluginError> {
        let _change = self.change()?;
        let conn = self.lock()?;
        let changed = conn.execute(
            "INSERT INTO plugins (id, manifest, source, config, enabled, trusted, status, error, installed_at, package)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO NOTHING",
            params![
                record.manifest.id,
                serde_json::to_string(&record.manifest).map_err(|e| PluginError::Io(e.to_string()))?,
                record.source,
                serde_json::to_string(&record.config).map_err(|e| PluginError::Io(e.to_string()))?,
                record.enabled as i64,
                record.trusted as i64,
                record.status,
                record.error,
                record.installed_at.to_rfc3339(),
                serde_json::to_string(&record.package).map_err(|e| PluginError::Io(e.to_string()))?,
            ],
        );
        match changed {
            Ok(0) => Err(PluginError::Invalid(
                "A plugin with this id already exists.".to_string(),
            )),
            Ok(_) => Ok(()),
            Err(e) => Err(PluginError::Io(e.to_string())),
        }
    }

    /// Remove one exact record inside one immediate transaction. The check
    /// runs against the freshly loaded record, so a record that changed or
    /// came into use after approval fails the removal closed.
    pub(crate) fn remove_reviewed(
        &self,
        id: &str,
        check: impl FnOnce(&PluginRecord) -> Result<(), PluginError>,
    ) -> Result<(), PluginError> {
        let _change = self.change()?;
        let conn = self.lock()?;
        let tx =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| PluginError::Io(e.to_string()))?;
        let record = Self::load_in(&tx, id)?;
        check(&record)?;
        tx.execute(
            "DELETE FROM plugin_storage WHERE plugin_id = ?1",
            params![id],
        )
        .map_err(|e| PluginError::Io(e.to_string()))?;
        tx.execute(
            "DELETE FROM plugin_receipts WHERE plugin_id = ?1",
            params![id],
        )
        .map_err(|e| PluginError::Io(e.to_string()))?;
        tx.execute("DELETE FROM plugins WHERE id = ?1", params![id])
            .map_err(|e| PluginError::Io(e.to_string()))?;
        tx.commit().map_err(|e| PluginError::Io(e.to_string()))
    }

    fn load_in(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<PluginRecord, PluginError> {
        tx.query_row(
            "SELECT manifest, source, config, enabled, trusted, status, error, installed_at, package FROM plugins WHERE id = ?1",
            params![id],
            Self::parse,
        )
        .optional()
        .map_err(|e| PluginError::Io(e.to_string()))?
        .ok_or_else(|| PluginError::NotFound(id.to_string()))
    }

    fn save(&self, record: &PluginRecord) -> Result<(), PluginError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO plugins (id, manifest, source, config, enabled, trusted, status, error, installed_at, package)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET manifest=excluded.manifest, source=excluded.source,
                config=excluded.config, enabled=excluded.enabled, trusted=excluded.trusted,
                status=excluded.status, error=excluded.error, installed_at=excluded.installed_at,
                package=excluded.package",
            params![
                record.manifest.id,
                serde_json::to_string(&record.manifest).map_err(|e| PluginError::Io(e.to_string()))?,
                record.source,
                serde_json::to_string(&record.config).map_err(|e| PluginError::Io(e.to_string()))?,
                record.enabled as i64,
                record.trusted as i64,
                record.status,
                record.error,
                record.installed_at.to_rfc3339(),
                serde_json::to_string(&record.package).map_err(|e| PluginError::Io(e.to_string()))?,
            ],
        )
        .map_err(|e| PluginError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Option<PluginRecord>, PluginError> {
        self.get_with_source(id, true)
    }

    fn get_with_source(&self, id: &str, source: bool) -> Result<Option<PluginRecord>, PluginError> {
        let conn = self.lock()?;
        conn.query_row(
            if source {
                "SELECT manifest, source, config, enabled, trusted, status, error, installed_at, package FROM plugins WHERE id = ?1"
            } else {
                "SELECT manifest, '', config, enabled, trusted, status, error, installed_at, package FROM plugins WHERE id = ?1"
            },
            params![id],
            Self::parse,
        )
        .optional()
        .map_err(|e| PluginError::Io(e.to_string()))
    }

    fn parse(row: &rusqlite::Row<'_>) -> Result<PluginRecord, rusqlite::Error> {
        let manifest: String = row.get(0)?;
        let config: String = row.get(2)?;
        let installed: String = row.get(7)?;
        Ok(PluginRecord {
            manifest: serde_json::from_str(&manifest).map_err(|_| rusqlite::Error::InvalidQuery)?,
            source: row.get(1)?,
            config: serde_json::from_str(&config).map_err(|_| rusqlite::Error::InvalidQuery)?,
            enabled: row.get::<_, i64>(3)? != 0,
            trusted: row.get::<_, i64>(4)? != 0,
            status: row.get(5)?,
            error: row.get(6)?,
            package: serde_json::from_str(&row.get::<_, String>(8)?)
                .map_err(|_| rusqlite::Error::InvalidQuery)?,
            installed_at: installed
                .parse()
                .map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub fn list(&self) -> Result<Vec<PluginRecord>, PluginError> {
        self.list_with_source(true)
    }

    pub(crate) fn list_public(&self) -> Result<Vec<PluginRecord>, PluginError> {
        // The inline Lua editor still displays legacy source.
        self.list_rows("CASE WHEN package = 'null' THEN source ELSE '' END")
            .map(|records| records.into_iter().map(PluginRecord::public).collect())
    }

    /// Report manifest metadata and diagnostics, never settings values or defaults.
    pub(crate) fn settings_report(
        &self,
        project: Option<&str>,
        id: Option<&str>,
    ) -> Result<Vec<Value>, PluginError> {
        let records = match id {
            Some(id) => self.get_with_source(id, false)?.into_iter().collect(),
            None => self.list_with_source(false)?,
        };
        Ok(records
            .iter()
            .filter(|record| record.applies_to(project))
            .map(|record| {
                let fields = &record.manifest.settings;
                let settings: Vec<_> = fields
                    .iter()
                    .map(|field| {
                        json!({
                            "key": field.key,
                            "kind": field.kind,
                            "required": field.required,
                            "choices": if field.kind == "select" { &field.choices[..] } else { &[] }
                        })
                    })
                    .collect();
                json!({
                    "plugin_id": record.manifest.id,
                    "scope": record.manifest.scope,
                    "settings": settings,
                    "diagnostics": config_diagnostics(fields, &record.config, None),
                })
            })
            .collect())
    }

    fn list_with_source(&self, source: bool) -> Result<Vec<PluginRecord>, PluginError> {
        self.list_rows(if source { "source" } else { "''" })
    }

    fn list_rows(&self, source_column: &'static str) -> Result<Vec<PluginRecord>, PluginError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!("SELECT manifest, {source_column}, config, enabled, trusted, status, error, installed_at, package FROM plugins ORDER BY manifest"))
            .map_err(|e| PluginError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], Self::parse)
            .map_err(|e| PluginError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| PluginError::Io(e.to_string()))
    }

    /// Operator grant. Enabling a plugin requires explicit trust and a nonempty
    /// capability set; unknown capabilities are refused rather than ignored.
    pub fn enable(
        &self,
        id: &str,
        trusted: bool,
        granted: &[String],
    ) -> Result<PluginRecord, PluginError> {
        self.enable_reviewed(id, trusted, granted, None, false)
    }

    pub(crate) fn enable_reviewed(
        &self,
        id: &str,
        trusted: bool,
        granted: &[String],
        revision: Option<&str>,
        allow_process: bool,
    ) -> Result<PluginRecord, PluginError> {
        let _change = self.change()?;
        crate::plugin_package::validate_capabilities(granted)?;
        let mut record = self
            .get(id)?
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        if !self.permits_runtime(&record) {
            return Err(PluginError::Runtime(crate::platform::PHONE_REFUSAL.into()));
        }
        if let Some(package) = &record.package {
            if revision != Some(&package.revision) {
                return Err(PluginError::Invalid(
                    "review the current proposal revision".into(),
                ));
            }
            if granted
                .iter()
                .any(|grant| !package.requested_capabilities.contains(grant))
            {
                return Err(PluginError::Invalid(
                    "a grant was not requested by this revision".into(),
                ));
            }
            if trusted && package.runtime.is_process() && !allow_process {
                return Err(PluginError::Invalid(
                    "separately approve the higher-trust process runtime".into(),
                ));
            }
        } else if granted.iter().any(|grant| grant == "ui:panels") {
            return Err(PluginError::Invalid(
                "UI panels require a JS/TS package".into(),
            ));
        }
        if trusted && (!granted.is_empty() || record.package.is_some()) {
            record.manifest.capabilities = granted.to_vec();
            if let Some(package) = &record.package {
                let registrations = if package.runtime == PluginRuntime::Lua {
                    let caps: Vec<_> = granted
                        .iter()
                        .filter(|cap| cap.as_str() != "http:fetch")
                        .cloned()
                        .collect();
                    self.invoke(&record, "", &json!({}), &caps, false)?
                        .registrations
                } else {
                    plugin_runtime::run(self, &record, Invocation::Discover, None, false)?
                        .outcome
                        .registrations
                };
                record.package.as_mut().unwrap().registrations = registrations;
            }
            record.trusted = true;
            record.enabled = true;
            record.status = "enabled".to_string();
            record.error = None;
        } else {
            record.enabled = false;
            record.trusted = false;
            record.status = "proposed".to_string();
        }
        self.save(&record)?;
        self.receipt(
            id,
            "enable",
            true,
            &format!("capabilities: {}", granted.join(", ")),
        )?;
        Ok(record)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginRecord, PluginError> {
        let _change = self.change()?;
        let mut record = self
            .get(id)?
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        record.enabled = enabled && record.trusted;
        record.status = if record.enabled {
            "enabled"
        } else {
            "disabled"
        }
        .to_string();
        self.save(&record)?;
        Ok(record)
    }

    /// Update configuration against the manifest's settings schema. Null
    /// removes a field. The `[configured]` mask preserves a stored secret.
    pub fn set_config(&self, id: &str, config: &Value) -> Result<PluginRecord, PluginError> {
        let _change = self.change()?;
        let mut record = self
            .get(id)?
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        let settings = &record.manifest.settings;
        if !settings.is_empty() && !config.is_object() {
            return Err(PluginError::Config(config_diagnostics(
                settings, config, None,
            )));
        }
        let mut merged = if !settings.is_empty() && !record.config.is_object() {
            json!({})
        } else {
            record.config.clone()
        };
        if let (Some(map), Some(existing)) = (config.as_object(), merged.as_object_mut()) {
            for (key, value) in map {
                match value {
                    Value::Null => {
                        existing.remove(key);
                    }
                    value => {
                        let field = settings.iter().find(|field| field.key == *key);
                        if field.is_some_and(|field| field.kind == "secret")
                            && value == "[configured]"
                        {
                            continue;
                        }
                        if !settings.is_empty()
                            && field.is_none()
                            && existing
                                .get(key)
                                .is_some_and(|old| equivalent_config_value(old, value))
                        {
                            continue;
                        }
                        existing.insert(key.clone(), value.clone());
                    }
                }
            }
        } else {
            merged = config.clone();
        }
        // Old undeclared keys may stay unchanged or be removed, but not added
        // or updated. Validate known fields normally.
        let diagnostics = config_diagnostics(settings, &merged, Some(&record.config));
        if !diagnostics.is_empty() {
            return Err(PluginError::Config(diagnostics));
        }
        record.config = merged;
        self.save(&record)?;
        Ok(record.public())
    }

    /// The config a caller may see: secrets masked, real values for the rest.
    pub fn view_config(&self, id: &str) -> Result<Value, PluginError> {
        let record = self
            .get(id)?
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        let mut view = record.config.clone();
        if let Some(map) = view.as_object_mut() {
            for setting in &record.manifest.settings {
                if setting.kind == "secret" && map.contains_key(&setting.key) {
                    map.insert(
                        setting.key.clone(),
                        Value::String("[configured]".to_string()),
                    );
                }
            }
        }
        Ok(view)
    }

    pub fn delete(&self, id: &str) -> Result<(), PluginError> {
        let _change = self.change()?;
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM plugin_storage WHERE plugin_id = ?1",
            params![id],
        )
        .map_err(|e| PluginError::Io(e.to_string()))?;
        conn.execute(
            "DELETE FROM plugin_receipts WHERE plugin_id = ?1",
            params![id],
        )
        .map_err(|e| PluginError::Io(e.to_string()))?;
        conn.execute("DELETE FROM plugins WHERE id = ?1", params![id])
            .map_err(|e| PluginError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn storage_get(
        &self,
        plugin_id: &str,
        scope: &str,
        key: &str,
    ) -> Result<Option<Value>, PluginError> {
        let conn = self.lock()?;
        let value: Option<String> = conn
            .query_row(
                "SELECT value FROM plugin_storage WHERE plugin_id = ?1 AND scope = ?2 AND key = ?3",
                params![plugin_id, scope, key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| PluginError::Io(e.to_string()))?;
        value
            .map(|raw| serde_json::from_str(&raw).map_err(|e| PluginError::Io(e.to_string())))
            .transpose()
    }

    pub fn storage_set(
        &self,
        plugin_id: &str,
        scope: &str,
        key: &str,
        value: &Value,
    ) -> Result<(), PluginError> {
        let raw = serde_json::to_string(value).map_err(|e| PluginError::Io(e.to_string()))?;
        self.lock()?
            .execute(
                "INSERT INTO plugin_storage (plugin_id, scope, key, value, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(plugin_id, scope, key) DO UPDATE SET
                   value=excluded.value, updated_at=excluded.updated_at",
                params![plugin_id, scope, key, raw, Utc::now().to_rfc3339()],
            )
            .map_err(|e| PluginError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn storage_remove(
        &self,
        plugin_id: &str,
        scope: &str,
        key: &str,
    ) -> Result<(), PluginError> {
        self.lock()?
            .execute(
                "DELETE FROM plugin_storage WHERE plugin_id = ?1 AND scope = ?2 AND key = ?3",
                params![plugin_id, scope, key],
            )
            .map_err(|e| PluginError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn storage_list(
        &self,
        plugin_id: &str,
        scope: &str,
    ) -> Result<Vec<(String, Value)>, PluginError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT key, value FROM plugin_storage WHERE plugin_id = ?1 AND scope = ?2 ORDER BY key",
            )
            .map_err(|e| PluginError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![plugin_id, scope], |row| {
                let raw: String = row.get(1)?;
                Ok((
                    row.get::<_, String>(0)?,
                    serde_json::from_str(&raw).unwrap_or(Value::Null),
                ))
            })
            .map_err(|e| PluginError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| PluginError::Io(e.to_string()))
    }

    fn receipt(
        &self,
        plugin_id: &str,
        event: &str,
        ok: bool,
        detail: &str,
    ) -> Result<(), PluginError> {
        self.lock()?
            .execute(
                "INSERT INTO plugin_receipts (id, plugin_id, event, ok, detail, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    format!("prc-{}", uuid::Uuid::new_v4()),
                    plugin_id,
                    event,
                    ok as i64,
                    detail.chars().take(500).collect::<String>(),
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(|e| PluginError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn receipts(
        &self,
        plugin_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<PluginReceipt>, PluginError> {
        let conn = self.lock()?;
        let sql = match plugin_id {
            Some(_) => "SELECT id, plugin_id, event, ok, detail, at FROM plugin_receipts WHERE plugin_id = ?1 ORDER BY at DESC",
            None => "SELECT id, plugin_id, event, ok, detail, at FROM plugin_receipts ORDER BY at DESC",
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| PluginError::Io(e.to_string()))?;
        let rows = if let Some(id) = plugin_id {
            stmt.query_map(params![id], Self::parse_receipt)
        } else {
            stmt.query_map([], Self::parse_receipt)
        }
        .map_err(|e| PluginError::Io(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| PluginError::Io(e.to_string()))?);
            if limit > 0 && out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    fn parse_receipt(row: &rusqlite::Row<'_>) -> Result<PluginReceipt, rusqlite::Error> {
        let at: String = row.get(5)?;
        Ok(PluginReceipt {
            id: row.get(0)?,
            plugin_id: row.get(1)?,
            event: row.get(2)?,
            ok: row.get::<_, i64>(3)? != 0,
            detail: row.get(4)?,
            at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    /// Call one global Lua function in the plugin's fresh sandbox and return
    /// its JSON result. Used for controller-executed plugin tools: the
    /// function gets the granted SDK (http, json, storage, log) so a tool
    /// body stays inside the sandbox while the controller keeps the trust
    /// boundary. Returns the function's table as JSON.
    pub fn call_function(
        &self,
        plugin_id: &str,
        function: &str,
        arguments: &Value,
    ) -> Result<Value, PluginError> {
        self.call_function_in_run(plugin_id, function, arguments, None)
    }

    pub(crate) fn call_function_in_run(
        &self,
        plugin_id: &str,
        function: &str,
        arguments: &Value,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<Value, PluginError> {
        self.call_with_http(plugin_id, function, arguments, cancellation, true, None)
    }

    pub(crate) fn call_with_http(
        &self,
        plugin_id: &str,
        function: &str,
        arguments: &Value,
        cancellation: Option<&crate::subagents::Cancellation>,
        http: bool,
        dispatch_project: Option<Option<&str>>,
    ) -> Result<Value, PluginError> {
        let record = self
            .get(plugin_id)?
            .ok_or_else(|| PluginError::NotFound(plugin_id.to_string()))?;
        if !record.trusted || !record.enabled {
            return Err(PluginError::Invalid(format!(
                "plugin {plugin_id} is not trusted and enabled"
            )));
        }
        if dispatch_project.is_some_and(|project| {
            !record.applies_to(project)
                || !record.package.as_ref().is_some_and(|p| {
                    p.registrations
                        .iter()
                        .any(|r| r.kind == "tool" && r.name == function)
                })
        }) {
            return Err(PluginError::Invalid(
                "tool is not registered in this project".into(),
            ));
        }
        if record
            .package
            .as_ref()
            .is_some_and(|p| p.runtime != PluginRuntime::Lua)
        {
            let action = Invocation::Call {
                name: function,
                input: arguments,
            };
            return self
                .invoke_package(&record, function, action, cancellation, http)
                .map(|report| report.value);
        }
        if record.package.is_some()
            && !record
                .manifest
                .capabilities
                .iter()
                .any(|cap| cap == "tools" || cap == "commands")
        {
            return Err(PluginError::Invalid(
                "tools or commands capability is required".into(),
            ));
        }
        if record
            .package
            .as_ref()
            .is_some_and(|p| !p.registrations.iter().any(|r| r.name == function))
        {
            return Err(PluginError::Invalid(
                "only a registered plugin function may be called".into(),
            ));
        }
        let lua = limited_lua(cancellation)?;
        // Sandbox: strip host-facing globals exactly like emit().
        {
            let globals = lua.globals();
            for name in [
                "io", "os", "package", "debug", "require", "dofile", "loadfile", "load", "print",
                "warn",
            ] {
                globals
                    .set(name, LuaValue::Nil)
                    .map_err(|e| PluginError::Runtime(e.to_string()))?;
            }
        }
        let mut capabilities = record.manifest.capabilities.clone();
        if !http {
            capabilities.retain(|cap| cap != "http:fetch");
        }
        let sdk = lua
            .create_table()
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let (_, _, logs, staged, id, scope) =
            self.build_sdk(&lua, &sdk, &record, &capabilities, arguments, cancellation)?;
        lua.globals()
            .set("entropy", sdk)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        lua.load(&record.source)
            .set_name(&format!("plugin:{}", record.manifest.id))
            .exec()
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        if let Ok(setup) = lua.globals().get::<Function>("setup") {
            let sdk = lua
                .globals()
                .get::<mlua::Table>("entropy")
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            setup
                .call::<()>(sdk)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
        }
        let callback: Function = lua
            .globals()
            .get(function)
            .map_err(|err| PluginError::Runtime(format!("no function '{function}': {err}")))?;
        let args_value = lua
            .to_value(arguments)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let returned: LuaValue = callback.call(args_value).map_err(|e| {
            let _ = self.receipt(&id, function, false, &e.to_string());
            PluginError::Runtime(e.to_string())
        })?;
        let mut errors = Vec::new();
        if record.package.is_some() {
            let writes = staged.borrow().iter().cloned().collect();
            self.finish_package(&record, &writes)?;
        } else {
            self.flush_storage(&staged, &id, &scope, &mut errors);
        }
        if let Some(err) = errors.first() {
            return Err(PluginError::Io(err.clone()));
        }
        let result = serde_json::to_value(returned).unwrap_or(Value::Null);
        let _ = self.receipt(
            plugin_id,
            function,
            true,
            &format!(
                "call {function} ok, {} bytes {}",
                result.to_string().len(),
                logs.borrow().join("\n")
            ),
        );
        Ok(result)
    }

    pub(crate) fn tool_registrations(
        &self,
        project: Option<&str>,
    ) -> Result<Vec<PluginRegistration>, PluginError> {
        Ok(self
            .list_with_source(false)?
            .into_iter()
            .filter(|record| {
                self.permits_runtime(record)
                    && record.enabled
                    && record.trusted
                    && record.applies_to(project)
                    && record
                        .manifest
                        .capabilities
                        .iter()
                        .any(|cap| cap == "tools")
            })
            .filter_map(|record| record.package)
            .flat_map(|package| package.registrations)
            .filter(|reg| reg.kind == "tool")
            .collect())
    }

    pub(crate) fn has_control_hooks(&self) -> bool {
        self.lock()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM plugins, json_each(manifest, '$.capabilities')
                 WHERE enabled AND trusted AND json_each.value = 'hooks:control')",
                    [],
                    |row| row.get(0),
                )
                .map_err(crate::plugin_package::io_error)
            })
            .unwrap_or(true)
    }

    fn invoke_package(
        &self,
        record: &PluginRecord,
        name: &str,
        action: Invocation<'_>,
        cancellation: Option<&crate::subagents::Cancellation>,
        http: bool,
    ) -> Result<plugin_runtime::Report, PluginError> {
        let id = &record.manifest.id;
        let result =
            plugin_runtime::run(self, record, action, cancellation, http).and_then(|report| {
                self.finish_package(record, &report.writes)?;
                Ok(report)
            });
        match &result {
            Ok(report) => {
                let detail = format!(
                    "event {name}: handled {} {}",
                    report.outcome.handled,
                    report.outcome.logs.join("\n")
                );
                let _ = self.receipt(id, name, true, &detail);
            }
            Err(err) => {
                let _ = self.receipt(id, name, false, &err.to_string());
            }
        }
        result
    }

    fn finish_package(
        &self,
        record: &PluginRecord,
        writes: &std::collections::BTreeMap<String, Option<Value>>,
    ) -> Result<(), PluginError> {
        let _change = self.change()?;
        let id = &record.manifest.id;
        if !self.get_with_source(id, false)?.is_some_and(|current| {
            current.enabled
                && current.trusted
                && current.manifest.capabilities == record.manifest.capabilities
                && current.package.as_ref().map(|p| &p.revision)
                    == record.package.as_ref().map(|p| &p.revision)
        }) {
            return Err(PluginError::Invalid(
                "plugin changed during invocation".into(),
            ));
        }
        if writes.is_empty() {
            return Ok(());
        }
        let scope = record.scope();
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(crate::plugin_package::io_error)?;
        for (key, value) in writes {
            match value {
                Some(value) => tx.execute(
                    "INSERT INTO plugin_storage (plugin_id, scope, key, value, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(plugin_id, scope, key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
                    params![id, scope, key, value.to_string(), Utc::now().to_rfc3339()],
                ),
                None => tx.execute("DELETE FROM plugin_storage WHERE plugin_id=?1 AND scope=?2 AND key=?3", params![id, scope, key]),
            }.map_err(crate::plugin_package::io_error)?;
        }
        tx.commit().map_err(crate::plugin_package::io_error)
    }

    pub(crate) fn panel_call(
        &self,
        id: &str,
        revision: &str,
        panel: &str,
        method: &str,
        params: &Value,
    ) -> Result<Value, PluginError> {
        let _change = self.change()?;
        let refuse = || PluginError::Invalid("panel is not enabled and granted".into());
        let record = self.get_with_source(id, false)?.ok_or_else(refuse)?;
        let grants = &record.manifest.capabilities;
        if !record.enabled
            || !record.trusted
            || !grants.iter().any(|cap| cap == "ui:panels")
            || !record
                .package
                .as_ref()
                .is_some_and(|p| revision == p.revision && p.panels.iter().any(|p| p.id == panel))
        {
            return Err(refuse());
        }
        let key = || {
            let k = params["key"].as_str().unwrap_or_default();
            plugin_runtime::check_key(k).map_err(PluginError::Invalid)?;
            Ok(k)
        };
        let scope = record.scope();
        match method {
            "meta" => Ok(plugin_runtime::meta(&record)),
            "config" => {
                let mut values = serde_json::Map::new();
                for field in &record.manifest.settings {
                    if field.kind != "secret" {
                        if let Some(value) = record.config.get(&field.key) {
                            values.insert(field.key.clone(), value.clone());
                        }
                    }
                }
                Ok(Value::Object(values))
            }
            "log" => {
                let message = params["message"]
                    .as_str()
                    .filter(|s| s.len() <= 500)
                    .ok_or_else(|| PluginError::Invalid("invalid log message".into()))?;
                self.receipt(id, "ui", true, message)?;
                Ok(Value::Null)
            }
            "storage.get" | "storage.set" | "storage.remove"
                if grants.iter().any(|cap| cap == "storage") =>
            {
                let key = key()?;
                match method {
                    "storage.get" => Ok(self.storage_get(id, &scope, key)?.unwrap_or(Value::Null)),
                    "storage.set" if params["value"].to_string().len() <= 64 * 1024 => {
                        self.storage_set(id, &scope, key, &params["value"])?;
                        Ok(Value::Null)
                    }
                    "storage.remove" => {
                        self.storage_remove(id, &scope, key)?;
                        Ok(Value::Null)
                    }
                    _ => Err(PluginError::Invalid(
                        "storage value exceeds size limit".into(),
                    )),
                }
            }
            _ => Err(PluginError::Invalid(
                "panel SDK method is not granted".into(),
            )),
        }
    }

    /// Build the SDK table for a sandbox. Shared by emit() and call_function:
    /// on/before handlers, tool/command registration, storage, json, log,
    /// meta, config, and the http:fetch capability. Returns the handler,
    /// registration and log sinks for the caller to read after the run.
    #[allow(clippy::too_many_lines)]
    fn build_sdk(
        &self,
        lua: &Lua,
        sdk: &mlua::Table,
        record: &PluginRecord,
        capabilities: &[String],
        arguments: &Value,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<
        (
            Rc<RefCell<Vec<(String, RegistryKey, bool)>>>,
            Rc<RefCell<Vec<PluginRegistration>>>,
            Rc<RefCell<Vec<String>>>,
            Rc<RefCell<Vec<(String, Option<Value>)>>>,
            String,
            String,
        ),
        PluginError,
    > {
        let handlers: Rc<RefCell<Vec<(String, RegistryKey, bool)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let registrations: Rc<RefCell<Vec<PluginRegistration>>> = Rc::new(RefCell::new(Vec::new()));
        let logs: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let staged: Rc<RefCell<Vec<(String, Option<Value>)>>> = Rc::new(RefCell::new(Vec::new()));
        self.install_sdk_members(
            lua,
            sdk,
            record,
            capabilities,
            &handlers,
            &registrations,
            &logs,
            &staged,
            cancellation,
        )?;
        let args_value = lua
            .to_value(arguments)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        sdk.set("args", args_value)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let plugin_id = record.manifest.id.clone();
        let scope = match &record.manifest.scope {
            PluginScope::Global => "global".to_string(),
            PluginScope::Project { id } => format!("project:{id}"),
        };
        Ok((handlers, registrations, logs, staged, plugin_id, scope))
    }

    /// Persist storage writes staged by a sandbox run.
    fn flush_storage(
        &self,
        staged: &Rc<RefCell<Vec<(String, Option<Value>)>>>,
        plugin_id: &str,
        scope: &str,
        errors: &mut Vec<String>,
    ) {
        for (key, value) in staged.borrow().iter() {
            let outcome = match value {
                Some(value) => self.storage_set(plugin_id, scope, key, value),
                None => self.storage_remove(plugin_id, scope, key),
            };
            if let Err(err) = outcome {
                errors.push(err.to_string());
            }
        }
    }

    /// Run a plugin's setup in a fresh sandbox and dispatch one event. Lua
    /// state is per invocation, so no plugin keeps hidden in-memory state.
    #[allow(clippy::too_many_lines)]
    pub fn emit(&self, event: &str, payload: &Value, control: bool) -> HookOutcome {
        self.emit_with_http(event, payload, control, true)
    }

    pub(crate) fn emit_with_http(
        &self,
        event: &str,
        payload: &Value,
        control: bool,
        http: bool,
    ) -> HookOutcome {
        self.emit_in_context(event, payload, control, http, None)
    }

    pub(crate) fn emit_in_context(
        &self,
        event: &str,
        payload: &Value,
        control: bool,
        http: bool,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> HookOutcome {
        let mut outcome = HookOutcome::default();
        let records = match self.list() {
            Ok(records) => records,
            Err(err) => {
                outcome.errors.push(err.to_string());
                return outcome;
            }
        };
        for record in records {
            if !record.enabled
                || !record.trusted
                || !record.applies_to(payload["project_id"].as_str())
            {
                continue;
            }
            let mut capabilities: Vec<String> = record.manifest.capabilities.clone();
            if !http {
                capabilities.retain(|cap| cap != "http:fetch");
            }
            if control && !capabilities.iter().any(|cap| cap == "hooks:control") {
                continue;
            }
            if !control && !capabilities.iter().any(|cap| cap == "hooks:observe") {
                continue;
            }
            let package = record
                .package
                .as_ref()
                .is_some_and(|p| p.runtime != PluginRuntime::Lua);
            let result = if package {
                self.invoke_package(
                    &record,
                    event,
                    Invocation::Hook {
                        event,
                        control,
                        input: payload,
                    },
                    cancellation,
                    http,
                )
                .map(|r| r.outcome)
            } else {
                self.invoke(&record, event, payload, &capabilities, control)
            };
            match result {
                Ok(mut result) => {
                    outcome.handled += result.handled;
                    outcome.blocked = outcome.blocked.or(result.blocked);
                    outcome.errors.append(&mut result.errors);
                    outcome.logs.append(&mut result.logs);
                    outcome.registrations.append(&mut result.registrations);
                }
                Err(err) => {
                    let detail = err.to_string();
                    outcome.errors.push(detail.clone());
                    if !package {
                        let _ = self.receipt(&record.manifest.id, event, false, &detail);
                    }
                }
            }
        }
        outcome
    }

    /// Install every SDK member the plugin's capabilities allow. Pure
    /// registration work; the caller reads the returned sinks afterwards.
    #[allow(clippy::too_many_lines)]
    #[allow(clippy::type_complexity)]
    fn install_sdk_members(
        &self,
        lua: &Lua,
        sdk: &mlua::Table,
        record: &PluginRecord,
        capabilities: &[String],
        handlers: &Rc<RefCell<Vec<(String, RegistryKey, bool)>>>,
        registrations: &Rc<RefCell<Vec<PluginRegistration>>>,
        logs: &Rc<RefCell<Vec<String>>>,
        staged: &Rc<RefCell<Vec<(String, Option<Value>)>>>,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<(), PluginError> {
        let make_registrar = |control: bool| {
            let sink = handlers.clone();
            lua.create_function(move |lua, args: LuaValue| {
                let table = match args {
                    LuaValue::Table(table) => table,
                    _ => return Ok(()),
                };
                let name: String = table.get("event").unwrap_or_default();
                let function: Function = table.get("handler")?;
                let value = lua.create_registry_value(function)?;
                sink.borrow_mut().push((name, value, control));
                Ok(())
            })
        };
        for (name, cap, control) in [
            ("on", "hooks:observe", false),
            ("before", "hooks:control", true),
        ] {
            if capabilities.iter().any(|grant| grant == cap) {
                let callback =
                    make_registrar(control).map_err(|e| PluginError::Runtime(e.to_string()))?;
                sdk.set(name, callback)
                    .map_err(|e| PluginError::Runtime(e.to_string()))?;
            }
        }

        let reg = registrations.clone();
        let grants = capabilities.to_vec();
        let is_package = record.package.is_some();
        let register = lua
            .create_function(move |_lua, args: LuaValue| {
                if let LuaValue::Table(table) = args {
                    let kind: String = table.get("kind").unwrap_or_else(|_| "tool".to_string());
                    let cap = if kind == "tool" {
                        "tools"
                    } else if kind == "command" {
                        "commands"
                    } else {
                        return Ok(());
                    };
                    if !grants.iter().any(|grant| grant == cap) {
                        return Ok(());
                    }
                    let name: String = table.get("name").unwrap_or_default();
                    let description: String = table.get("description").unwrap_or_default();
                    let schema: LuaValue = table.get("input_schema").unwrap_or(LuaValue::Nil);
                    let schema = serde_json::to_value(schema).unwrap_or(Value::Null);
                    if is_package
                        && (name.is_empty()
                            || name.len() > 48
                            || !name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                            || description.len() > 1024
                            || schema["type"] != "object"
                            || schema.to_string().len() > 8192
                            || reg.borrow().len() >= 64
                            || reg.borrow().iter().any(|item| item.name == name))
                    {
                        return Err(mlua::Error::runtime(
                            "invalid or duplicate tool registration",
                        ));
                    }
                    reg.borrow_mut().push(PluginRegistration {
                        plugin_id: String::new(),
                        kind,
                        name,
                        description,
                        schema,
                    });
                }
                Ok(())
            })
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        if capabilities
            .iter()
            .any(|cap| cap == "tools" || cap == "commands")
        {
            sdk.set("register", register)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
        }

        let plugin_id = record.manifest.id.clone();
        let scope = match &record.manifest.scope {
            PluginScope::Global => "global".to_string(),
            PluginScope::Project { id } => format!("project:{id}"),
        };
        // Storage reads use the current persisted values; writes are staged
        // into the caller-owned sink and persisted after the sandbox run.
        let initial = self
            .storage_list(&plugin_id, &scope)
            .unwrap_or_default()
            .into_iter()
            .collect::<HashMap<_, _>>();
        let cache = Rc::new(RefCell::new(initial));
        let storage = lua
            .create_table()
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        for (name, action) in [("get", "get"), ("set", "set"), ("remove", "remove")] {
            let function = storage_function(&lua, action, cache.clone(), staged.clone())
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            storage
                .set(name, function)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
        }
        if capabilities.iter().any(|cap| cap == "storage") {
            sdk.set("storage", storage)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
        }

        // http:fetch capability: a bounded host-side HTTP GET the plugin can
        // request. The response body is capped and returned as text.
        if capabilities.iter().any(|cap| cap == "http:fetch") {
            let cancel = cancellation.cloned();
            // Only the exact controller-bundled Lua source may reach the
            // operator-configured local SearXNG authority.
            let searxng = (record.package.is_none()
                && record.manifest.id == crate::web_search::bundled::ID
                && record.source == crate::web_search::bundled::SOURCE
                && record.config["provider"].as_str().unwrap_or("searxng") == "searxng")
                .then(|| record.config["base_url"].as_str())
                .flatten()
                .and_then(|url| crate::browser_proxy::parse_web_url(url).ok())
                .map(|url| crate::browser_proxy::authority(&url));
            let fetch = lua
                .create_function(move |lua, args: LuaValue| {
                    let table: mlua::Table = match args {
                        LuaValue::Table(table) => table,
                        _ => return Ok(LuaValue::Nil),
                    };
                    let url: String = table.get("url")?;
                    if !url.starts_with("http://") && !url.starts_with("https://") {
                        return Err(mlua::Error::runtime(
                            "url must start with http:// or https://",
                        ));
                    }
                    if url.chars().count() > 2000 {
                        return Err(mlua::Error::runtime("url is too long"));
                    }
                    let header_pairs: Vec<(String, String)> = table
                        .get::<Option<mlua::Table>>("headers")?
                        .and_then(|headers| {
                            headers
                                .pairs::<String, String>()
                                .collect::<Result<Vec<_>, _>>()
                                .ok()
                        })
                        .unwrap_or_default();
                    if header_pairs.len() > 16 {
                        return Err(mlua::Error::runtime("too many headers"));
                    }
                    let timeout_secs = table
                        .get::<Option<u64>>("timeout")?
                        .unwrap_or(15)
                        .clamp(1, 30);
                    let (status, body) = crate::web_fetch::plugin_get(
                        &url,
                        header_pairs,
                        std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs),
                        cancel.as_ref(),
                        searxng.clone(),
                    )
                    .map_err(mlua::Error::external)?;
                    let result = lua.create_table()?;
                    result.set("status", status)?;
                    result.set("body", body)?;
                    Ok(LuaValue::Table(result))
                })
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            sdk.set("http", fetch)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
        }

        // JSON helpers: parsing and serialising provider payloads is pure
        // data work with no authority, so every plugin gets it.
        {
            let decode = lua
                .create_function(|lua, text: String| {
                    let value: Value =
                        serde_json::from_str(&text).map_err(mlua::Error::external)?;
                    lua.to_value(&value)
                })
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            let encode = lua
                .create_function(|_lua, value: LuaValue| {
                    serde_json::to_string(&serde_json::to_value(value).unwrap_or(Value::Null))
                        .map_err(mlua::Error::external)
                })
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            let json_table = lua
                .create_table()
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            json_table
                .set("decode", decode)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            json_table
                .set("encode", encode)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            sdk.set("json", json_table)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
        }

        let log_sink = logs.clone();
        let log = lua
            .create_function(move |_lua, args: LuaValue| {
                let text = match args {
                    LuaValue::Table(table) => {
                        let message: String = table.get("message").unwrap_or_default();
                        message
                    }
                    other => format!("{other:?}"),
                };
                log_sink.borrow_mut().push(text);
                Ok(())
            })
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        sdk.set("log", log)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;

        let meta = lua
            .create_table()
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        meta.set("id", record.manifest.id.clone())
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        meta.set("name", record.manifest.name.clone())
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        meta.set("version", record.manifest.version.clone())
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        sdk.set("meta", meta)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let config = lua
            .to_value(&record.config)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        sdk.set("config", config)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        Ok(())
    }

    /// Invoke one plugin's sandbox for an event.

    fn invoke(
        &self,
        record: &PluginRecord,
        event: &str,
        payload: &Value,
        capabilities: &[String],
        control: bool,
    ) -> Result<HookOutcome, PluginError> {
        let lua = limited_lua(None)?;
        // Lua 5.5 has no built-in sandbox helper. Remove every global that
        // could reach the host: filesystem, process, package loading and the
        // debug library. Rust-side `lua.load` still works through the registry.
        {
            let globals = lua.globals();
            for name in [
                "io", "os", "package", "debug", "require", "dofile", "loadfile", "load", "print",
                "warn",
            ] {
                globals
                    .set(name, LuaValue::Nil)
                    .map_err(|e| PluginError::Runtime(e.to_string()))?;
            }
        }
        let sdk = lua
            .create_table()
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        let (handlers, registrations, logs, staged, plugin_id, scope) =
            self.build_sdk(&lua, &sdk, record, capabilities, &json!({}), None)?;

        lua.globals()
            .set("entropy", sdk)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        lua.load(&record.source)
            .set_name(&format!("plugin:{}", record.manifest.id))
            .exec()
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        if let Ok(setup) = lua.globals().get::<Function>("setup") {
            let sdk = lua
                .globals()
                .get::<mlua::Table>("entropy")
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            setup
                .call::<()>(sdk)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
        }

        let mut result = HookOutcome::default();
        let payload_value = lua
            .to_value(&payload)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        for (name, reference, registered_control) in handlers.borrow().iter() {
            if name != event || *registered_control != control {
                continue;
            }
            let function: Function = lua
                .registry_value(reference)
                .map_err(|e| PluginError::Runtime(e.to_string()))?;
            match function.call::<LuaValue>(payload_value.clone()) {
                Ok(returned) => {
                    result.handled += 1;
                    if control {
                        if let Ok(table) = serde_json::from_value::<Value>(
                            serde_json::to_value(returned).unwrap_or(Value::Null),
                        ) {
                            if table.get("block").and_then(Value::as_bool) == Some(true) {
                                result.blocked = Some(
                                    table
                                        .get("reason")
                                        .and_then(Value::as_str)
                                        .unwrap_or("blocked by plugin")
                                        .to_string(),
                                );
                            }
                        }
                    }
                }
                Err(err) => result
                    .errors
                    .push(format!("{}: {}", record.manifest.id, err)),
            }
        }
        result.logs.extend(logs.borrow().iter().cloned());
        if result.errors.is_empty() && !event.is_empty() {
            if record.package.is_some() {
                let writes = staged.borrow().iter().cloned().collect();
                self.finish_package(record, &writes)?;
            } else {
                self.flush_storage(&staged, &plugin_id, &scope, &mut result.errors);
            }
        }
        result.registrations = registrations
            .borrow()
            .iter()
            .cloned()
            .map(|mut item| {
                item.plugin_id = record.manifest.id.clone();
                item
            })
            .collect();
        let detail = format!(
            "event {event}: handled {}, errors {} {}",
            result.handled,
            result.errors.len(),
            result.logs.join("\n")
        );
        if !event.is_empty() {
            let _ = self.receipt(
                &record.manifest.id,
                event,
                result.errors.is_empty(),
                &detail,
            );
        }
        // Lua 5.5 has no manual GC step here; dropping the registry values and
        // Lua state releases the plugin for this invocation.
        for (_, reference, _) in handlers.borrow_mut().drain(..) {
            let _ = lua.remove_registry_value(reference);
        }
        Ok(result)
    }
}

fn limited_lua(cancellation: Option<&crate::subagents::Cancellation>) -> Result<Lua, PluginError> {
    let lua = Lua::new();
    lua.set_memory_limit(32 * 1024 * 1024)
        .map_err(|e| PluginError::Runtime(e.to_string()))?;
    let ticks = std::cell::Cell::new(0_u32);
    let cancellation = cancellation.cloned();
    lua.set_global_hook(
        mlua::HookTriggers::new().every_nth_instruction(1000),
        move |_, _| {
            ticks.set(ticks.get() + 1);
            if ticks.get() > 10_000 {
                return Err(mlua::Error::runtime(
                    "plugin exceeded Lua instruction limit",
                ));
            }
            if let Some(reason) = cancellation
                .as_ref()
                .and_then(crate::subagents::Cancellation::reason)
            {
                return Err(mlua::Error::runtime(reason));
            }
            Ok(mlua::VmState::Continue)
        },
    )
    .map_err(|e| PluginError::Runtime(e.to_string()))?;
    Ok(lua)
}

fn storage_function(
    lua: &Lua,
    action: &'static str,
    cache: Rc<RefCell<HashMap<String, Value>>>,
    staged: Rc<RefCell<Vec<(String, Option<Value>)>>>,
) -> Result<Function, mlua::Error> {
    lua.create_function(move |lua, args: LuaValue| {
        let table: mlua::Table = match args {
            LuaValue::Table(table) => table,
            _ => return Ok(LuaValue::Nil),
        };
        let key: String = table.get("key").unwrap_or_default();
        match action {
            "get" => {
                let value = cache.borrow().get(&key).cloned().unwrap_or(Value::Null);
                lua.to_value(&value)
            }
            "set" => {
                let value: LuaValue = table.get("value")?;
                let value = serde_json::to_value(value).unwrap_or(Value::Null);
                cache.borrow_mut().insert(key.clone(), value.clone());
                staged.borrow_mut().push((key, Some(value)));
                Ok(LuaValue::Nil)
            }
            _ => {
                cache.borrow_mut().remove(&key);
                staged.borrow_mut().push((key, None));
                Ok(LuaValue::Nil)
            }
        }
    })
}

/// Convert a JSON payload into a plugin event envelope with stable additive
/// fields. The caller owns the source of truth; plugins only observe it.
pub fn envelope(event: &str, payload: Value) -> Value {
    let mut value = payload;
    if value.get("event").is_none() {
        if let Value::Object(ref mut map) = value {
            map.insert("event".to_string(), json!(event));
        }
    }
    value
}

/// Map a set of JSON event names to the canonical observer list, so an unknown
/// event is reported rather than silently accepted.
pub fn known_event(event: &str) -> bool {
    OBSERVER_EVENTS.contains(&event.to_ascii_lowercase().as_str())
        || CONTROL_EVENTS.contains(&event.to_ascii_lowercase().as_str())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlerSummary {
    pub plugin_id: String,
    pub kind: String,
    pub name: String,
}

pub fn summarize(registrations: &[PluginRegistration]) -> Vec<HandlerSummary> {
    registrations
        .iter()
        .map(|item| HandlerSummary {
            plugin_id: item.plugin_id.clone(),
            kind: item.kind.clone(),
            name: item.name.clone(),
        })
        .collect()
}
