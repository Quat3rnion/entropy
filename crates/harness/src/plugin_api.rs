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
use std::sync::Mutex;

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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRegistration {
    pub plugin_id: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    pub schema: Value,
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
    NotFound(String),
    Runtime(String),
    Io(String),
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "invalid plugin: {msg}"),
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

#[derive(Debug)]
pub struct PluginStore {
    conn: Mutex<Connection>,
}

impl PluginStore {
    pub fn open(path: &Path) -> Result<Self, PluginError> {
        let conn = Connection::open(path).map_err(|e| PluginError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS plugins (
                 id TEXT PRIMARY KEY, manifest TEXT NOT NULL, source TEXT NOT NULL,
                 config TEXT NOT NULL, enabled INTEGER NOT NULL, trusted INTEGER NOT NULL,
                 status TEXT NOT NULL, error TEXT, installed_at TEXT NOT NULL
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
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, PluginError> {
        Self::open(Path::new(":memory:"))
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
        let now = Utc::now();
        let record = PluginRecord {
            manifest: manifest.clone(),
            source: source.to_string(),
            config: config.clone(),
            enabled: false,
            trusted: false,
            status: "proposed".to_string(),
            error: None,
            installed_at: now,
        };
        self.save(&record)?;
        Ok(record)
    }

    fn save(&self, record: &PluginRecord) -> Result<(), PluginError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO plugins (id, manifest, source, config, enabled, trusted, status, error, installed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET manifest=excluded.manifest, source=excluded.source,
               config=excluded.config, enabled=excluded.enabled, trusted=excluded.trusted,
               status=excluded.status, error=excluded.error",
            params![
                record.manifest.id,
                serde_json::to_string(&record.manifest).map_err(|e| PluginError::Io(e.to_string()))?,
                record.source,
                serde_json::to_string(&record.config).map_err(|e| PluginError::Io(e.to_string()))?,
                record.enabled as i64,
                record.trusted as i64,
                record.status,
                record.error,
                record.installed_at.to_rfc3339()
            ],
        )
        .map_err(|e| PluginError::Io(e.to_string()))?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Option<PluginRecord>, PluginError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT manifest, source, config, enabled, trusted, status, error, installed_at FROM plugins WHERE id = ?1",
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
            installed_at: installed
                .parse()
                .map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub fn list(&self) -> Result<Vec<PluginRecord>, PluginError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT manifest, source, config, enabled, trusted, status, error, installed_at
                 FROM plugins ORDER BY manifest",
            )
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
        let known = [
            "hooks:observe",
            "hooks:control",
            "storage",
            "tools",
            "commands",
        ];
        if granted
            .iter()
            .any(|capability| !known.contains(&capability.as_str()))
        {
            return Err(PluginError::Invalid("unknown capability".to_string()));
        }
        let mut record = self
            .get(id)?
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        if trusted && !granted.is_empty() {
            record.manifest.capabilities = granted.to_vec();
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

    pub fn set_config(&self, id: &str, config: &Value) -> Result<PluginRecord, PluginError> {
        let mut record = self
            .get(id)?
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        record.config = config.clone();
        self.save(&record)?;
        Ok(record)
    }

    pub fn delete(&self, id: &str) -> Result<(), PluginError> {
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

    /// Run a plugin's setup in a fresh sandbox and dispatch one event. Lua
    /// state is per invocation, so no plugin keeps hidden in-memory state.
    pub fn emit(&self, event: &str, payload: &Value, control: bool) -> HookOutcome {
        let mut outcome = HookOutcome::default();
        let records = match self.list() {
            Ok(records) => records,
            Err(err) => {
                outcome.errors.push(err.to_string());
                return outcome;
            }
        };
        for record in records {
            if !record.enabled || !record.trusted {
                continue;
            }
            let capabilities: Vec<String> = record.manifest.capabilities.clone();
            if control && !capabilities.iter().any(|cap| cap == "hooks:control") {
                continue;
            }
            if !control && !capabilities.iter().any(|cap| cap == "hooks:observe") {
                continue;
            }
            match self.invoke(&record, event, payload, &capabilities, control) {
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
                    let _ = self.receipt(&record.manifest.id, event, false, &detail);
                }
            }
        }
        outcome
    }

    fn invoke(
        &self,
        record: &PluginRecord,
        event: &str,
        payload: &Value,
        capabilities: &[String],
        control: bool,
    ) -> Result<HookOutcome, PluginError> {
        let lua = Lua::new();
        // Lua 5.5 has no built-in sandbox helper. Remove every global that
        // could reach the host: filesystem, process, package loading and the
        // debug library. Rust-side `lua.load` still works through the registry.
        {
            let globals = lua.globals();
            for name in [
                "io", "os", "package", "debug", "require", "dofile", "loadfile", "load",
            ] {
                globals
                    .set(name, LuaValue::Nil)
                    .map_err(|e| PluginError::Runtime(e.to_string()))?;
            }
        }
        let handlers: Rc<RefCell<Vec<(String, RegistryKey, bool)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let registrations: Rc<RefCell<Vec<PluginRegistration>>> = Rc::new(RefCell::new(Vec::new()));
        let logs: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let sdk = lua
            .create_table()
            .map_err(|e| PluginError::Runtime(e.to_string()))?;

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
        let on = make_registrar(false).map_err(|e| PluginError::Runtime(e.to_string()))?;
        let before = make_registrar(true).map_err(|e| PluginError::Runtime(e.to_string()))?;
        sdk.set("on", on)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;
        sdk.set("before", before)
            .map_err(|e| PluginError::Runtime(e.to_string()))?;

        let reg = registrations.clone();
        let register = lua
            .create_function(move |_lua, args: LuaValue| {
                if let LuaValue::Table(table) = args {
                    let kind: String = table.get("kind").unwrap_or_else(|_| "tool".to_string());
                    let name: String = table.get("name").unwrap_or_default();
                    let description: String = table.get("description").unwrap_or_default();
                    let schema: LuaValue = table.get("input_schema").unwrap_or(LuaValue::Nil);
                    let schema = serde_json::to_value(schema).unwrap_or(json!({}));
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
        // Lua functions must be 'static, so stage storage writes in an Rc and
        // persist them after the invocation finishes.
        let initial = self
            .storage_list(&plugin_id, &scope)
            .unwrap_or_default()
            .into_iter()
            .collect::<HashMap<_, _>>();
        let cache = Rc::new(RefCell::new(initial));
        let staged: Rc<RefCell<Vec<(String, Option<Value>)>>> = Rc::new(RefCell::new(Vec::new()));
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
        for (key, value) in staged.borrow().iter() {
            let outcome = match value {
                Some(value) => self.storage_set(&plugin_id, &scope, key, value),
                None => self.storage_remove(&plugin_id, &scope, key),
            };
            if let Err(err) = outcome {
                result.errors.push(err.to_string());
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
            "event {event}: handled {}, errors {}",
            result.handled,
            result.errors.len()
        );
        let _ = self.receipt(
            &record.manifest.id,
            event,
            result.errors.is_empty(),
            &detail,
        );
        // Lua 5.5 has no manual GC step here; dropping the registry values and
        // Lua state releases the plugin for this invocation.
        for (_, reference, _) in handlers.borrow_mut().drain(..) {
            let _ = lua.remove_registry_value(reference);
        }
        Ok(result)
    }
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
