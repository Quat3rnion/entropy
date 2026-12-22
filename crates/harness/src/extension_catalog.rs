//! Durable extension metadata. The catalog does not load skills, grant
//! permissions, or start or connect to MCP servers.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::Path, time::Duration};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionKind {
    Skill,
    Mcp,
}

impl ExtensionKind {
    fn key(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Mcp => "mcp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionStatus {
    Available,
    Installed,
    Enabled,
    Disabled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionScope {
    User,
    Project(String),
}

impl ExtensionScope {
    pub(crate) fn key(&self) -> String {
        match self {
            Self::User => "user".into(),
            Self::Project(id) => format!("project:{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRecord {
    pub id: String,
    pub kind: ExtensionKind,
    pub name: String,
    pub source: String,
    pub scope: ExtensionScope,
    pub status: ExtensionStatus,
    pub trusted: bool,
    pub config: Value,
    pub note: String,
    pub installed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionTest {
    pub id: String,
    pub ok: bool,
    pub detail: String,
}

const AGENT_CHANGED: &str = "Changed by an agent. Review it and trust it again.";

pub struct ExtensionManager {
    db: std::sync::Mutex<Connection>,
}

impl ExtensionManager {
    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        Self::init(Connection::open(path).map_err(storage_error)?)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::init(Connection::open_in_memory().map_err(storage_error)?)
    }

    fn init(db: Connection) -> Result<Self, String> {
        db.busy_timeout(Duration::from_secs(5))
            .map_err(storage_error)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS extension_catalog (
                 id TEXT PRIMARY KEY NOT NULL,
                 kind TEXT NOT NULL,
                 name TEXT NOT NULL,
                 scope TEXT NOT NULL,
                 record TEXT NOT NULL,
                 UNIQUE (name, scope, kind)
             );",
        )
        .map_err(storage_error)?;
        Ok(Self {
            db: std::sync::Mutex::new(db),
        })
    }

    pub fn add_catalog(
        &self,
        kind: ExtensionKind,
        name: &str,
        source: &str,
        scope: ExtensionScope,
        config: Value,
    ) -> Result<ExtensionRecord, String> {
        if name.trim().is_empty() || source.trim().is_empty() {
            return Err("Extension name and source are required.".into());
        }
        if kind == ExtensionKind::Skill && config.get("hub").is_some() {
            return Err("Use Skills Hub to install a pinned skill.".into());
        }
        if matches!(&scope, ExtensionScope::Project(id) if id.trim().is_empty()) {
            return Err("Extension project ID is required.".into());
        }
        let record = ExtensionRecord {
            id: Uuid::new_v4().to_string(),
            kind,
            name: name.into(),
            source: source.into(),
            scope,
            status: ExtensionStatus::Available,
            trusted: false,
            config,
            note: String::new(),
            installed_at: None,
        };
        let changed = self
            .conn()
            .execute(
                "INSERT INTO extension_catalog (id, kind, name, scope, record)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (name, scope, kind) DO NOTHING",
                params![
                    record.id,
                    kind.key(),
                    name,
                    record.scope.key(),
                    encode(&record)?
                ],
            )
            .map_err(storage_error)?;
        if changed == 0 {
            return Err("An extension with this name, scope, and kind already exists.".into());
        }
        Ok(record)
    }

    /// Insert an exact prebuilt record under the same name/scope/kind guard
    /// as `add_catalog`. The agent-proposed lifecycle path stages inert
    /// records (Available, untrusted); trust and enabling stay operator
    /// actions. Fails closed when the target is occupied.
    pub(crate) fn insert_staged(&self, record: &ExtensionRecord) -> Result<(), String> {
        if record.name.trim().is_empty() || record.source.trim().is_empty() {
            return Err("Extension name and source are required.".into());
        }
        if record.kind == ExtensionKind::Skill && record.config.get("hub").is_some() {
            return Err("Use Skills Hub to install a pinned skill.".into());
        }
        if matches!(&record.scope, ExtensionScope::Project(id) if id.trim().is_empty()) {
            return Err("Extension project ID is required.".into());
        }
        check_config(record).map_err(|error| error.to_string())?;
        let changed = self
            .conn()
            .execute(
                "INSERT INTO extension_catalog (id, kind, name, scope, record)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (name, scope, kind) DO NOTHING",
                params![
                    record.id,
                    record.kind.key(),
                    record.name,
                    record.scope.key(),
                    encode(record)?
                ],
            )
            .map_err(storage_error)?;
        if changed == 0 {
            return Err("An extension with this name, scope, and kind already exists.".into());
        }
        Ok(())
    }

    /// Record an operator's approval without executing or connecting to the source.
    pub fn install(&self, id: &str, trusted: bool, note: &str) -> Result<ExtensionRecord, String> {
        self.update(id, |record| {
            not_hub(record)?;
            if record.trusted && record.installed_at.is_some() {
                return Ok(());
            }
            if !trusted || note.trim().is_empty() {
                return Err("Installing an extension requires explicit trust and a note.".into());
            }
            record.trusted = trusted;
            record.note = note.into();
            record.status = ExtensionStatus::Installed;
            record.installed_at = Some(Utc::now());
            Ok(())
        })
    }

    /// Replace an extension's configuration after validation. For operator
    /// and controller changes; it never changes trust or enabled status.
    pub fn set_config(&self, id: &str, config: Value) -> Result<ExtensionRecord, String> {
        self.update(id, |record| replace_config(record, config))
    }

    /// Replace the configuration with content from an agent. An approved
    /// extension loses its approval in the same transaction.
    pub(crate) fn propose_config(
        &self,
        id: &str,
        config: Value,
    ) -> Result<ExtensionRecord, String> {
        self.update(id, |record| {
            replace_config(record, config)?;
            if record.trusted || record.installed_at.is_some() {
                record.trusted = false;
                record.installed_at = None;
                record.status = ExtensionStatus::Available;
                record.note = AGENT_CHANGED.into();
            }
            Ok(())
        })
    }

    /// Delete a proposal that no operator approved.
    pub(crate) fn remove_proposal(&self, id: &str) -> Result<(), String> {
        self.remove_checked(id, |record| {
            not_hub(record)?;
            if record.trusted || record.installed_at.is_some() || record.note == AGENT_CHANGED {
                return Err(
                    "An operator approved this skill. Use skill_remove to propose its removal."
                        .into(),
                );
            }
            Ok(())
        })
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<ExtensionRecord, String> {
        self.update(id, |record| {
            not_hub(record)?;
            if !record.trusted || record.installed_at.is_none() {
                return Err("Install the extension before changing whether it is enabled.".into());
            }
            record.status = if enabled {
                ExtensionStatus::Enabled
            } else {
                ExtensionStatus::Disabled
            };
            Ok(())
        })
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        self.remove_checked(id, not_hub)
    }

    /// Check configuration shape. This does not execute code or connect to a server.
    pub fn test(&self, id: &str) -> Result<ExtensionTest, String> {
        let record = load(&self.conn(), id)?;
        let (ok, detail) = match check_config(&record) {
            Ok(()) => (
                true,
                "Configuration shape is valid. This check reads metadata only.",
            ),
            Err(detail) => (false, detail),
        };
        Ok(ExtensionTest {
            id: record.id,
            ok,
            detail: detail.into(),
        })
    }

    /// `None` lists all scopes; use `user` or a project ID for an exact scope.
    /// Use `project:<id>` to select a project whose ID is reserved by this filter.
    pub fn list(
        &self,
        scope: Option<&str>,
        kind: Option<ExtensionKind>,
    ) -> Result<Vec<ExtensionRecord>, String> {
        let scope = scope.map(|scope| {
            if scope == "user" || scope.starts_with("project:") {
                scope.to_owned()
            } else {
                ExtensionScope::Project(scope.into()).key()
            }
        });
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT record FROM extension_catalog
                 WHERE (?1 IS NULL OR scope = ?1) AND (?2 IS NULL OR kind = ?2)
                 ORDER BY name, scope, kind",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map(params![scope, kind.map(ExtensionKind::key)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(storage_error)?;
        rows.map(|row| decode(&row.map_err(storage_error)?))
            .collect()
    }

    pub(crate) fn update(
        &self,
        id: &str,
        change: impl FnOnce(&mut ExtensionRecord) -> Result<(), String>,
    ) -> Result<ExtensionRecord, String> {
        let conn = self.conn();
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let mut record = load(&tx, id)?;
        change(&mut record)?;
        tx.execute(
            "UPDATE extension_catalog SET record = ?2 WHERE id = ?1",
            params![id, encode(&record)?],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(record)
    }

    pub(crate) fn remove_checked(
        &self,
        id: &str,
        check: impl FnOnce(&ExtensionRecord) -> Result<(), String>,
    ) -> Result<(), String> {
        let conn = self.conn();
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        check(&load(&tx, id)?)?;
        tx.execute("DELETE FROM extension_catalog WHERE id=?1", [id])
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)
    }

    pub(crate) fn install_hub(
        &self,
        project: &str,
        name: &str,
        source: &str,
        config: Value,
    ) -> Result<ExtensionRecord, String> {
        let record = ExtensionRecord {
            id: Uuid::new_v4().to_string(),
            kind: ExtensionKind::Skill,
            name: name.into(),
            source: source.into(),
            scope: ExtensionScope::Project(project.into()),
            status: ExtensionStatus::Enabled,
            trusted: true,
            config,
            note: "Reviewed in Skills Hub.".into(),
            installed_at: Some(Utc::now()),
        };
        check_config(&record).map_err(str::to_owned)?;
        self.conn()
            .execute(
                "INSERT INTO extension_catalog (id,kind,name,scope,record) VALUES (?,?,?,?,?)",
                params![
                    record.id,
                    record.kind.key(),
                    name,
                    record.scope.key(),
                    encode(&record)?
                ],
            )
            .map_err(storage_error)?;
        Ok(record)
    }
}

fn not_hub(record: &ExtensionRecord) -> Result<(), String> {
    if crate::skills_hub::is_managed(record) {
        return Err("Use Skills Hub to change a pinned skill.".into());
    }
    Ok(())
}

fn replace_config(record: &mut ExtensionRecord, config: Value) -> Result<(), String> {
    not_hub(record)?;
    if config.get("hub").is_some() {
        return Err("Use Skills Hub to change a pinned skill.".into());
    }
    record.config = config;
    check_config(record).map_err(|error| error.to_string())
}

fn check_config(record: &ExtensionRecord) -> Result<(), &'static str> {
    let text = |value: &Value| {
        value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .is_some()
    };
    match record.kind {
        ExtensionKind::Skill => {
            if !record.config.get("instructions").is_some_and(text) {
                return Err("Skill configuration requires nonblank instructions text.");
            }
        }
        ExtensionKind::Mcp => {
            check_mcp_config(&record.config)?;
        }
    }
    Ok(())
}

/// Validate one MCP configuration shape: a command or a url, the command
/// carrying no shell metacharacters. This does not execute code or connect
/// to a server.
pub(crate) fn check_mcp_config(config: &Value) -> Result<(), &'static str> {
    let text = |value: &Value| {
        value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .is_some()
    };
    let command = config.get("command");
    let url = config.get("url");
    if command.is_none() && url.is_none() {
        return Err("MCP configuration requires a command or url.");
    }
    if let Some(command) = command {
        let command = command
            .as_str()
            .filter(|command| !command.trim().is_empty())
            .ok_or("MCP command must be nonblank text.")?;
        if command.chars().any(|ch| {
            ch.is_whitespace() || ch.is_control() || "|&;<>()$`\\\"'*!?[]{}~#".contains(ch)
        }) {
            return Err(
                "MCP command must not contain shell metacharacters, whitespace, or control characters.",
            );
        }
    }
    if url.is_some_and(|url| !text(url)) {
        return Err("MCP url must be nonblank text.");
    }
    Ok(())
}

fn load(db: &Connection, id: &str) -> Result<ExtensionRecord, String> {
    let record = db
        .query_row(
            "SELECT record FROM extension_catalog WHERE id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_error)?
        .ok_or_else(not_found)?;
    decode(&record)
}

fn encode(record: &ExtensionRecord) -> Result<String, String> {
    serde_json::to_string(record).map_err(|err| format!("Cannot save extension record: {err}"))
}

fn decode(record: &str) -> Result<ExtensionRecord, String> {
    serde_json::from_str(record).map_err(|err| format!("Invalid stored extension record: {err}"))
}

fn not_found() -> String {
    "Extension was not found.".into()
}

fn storage_error(err: rusqlite::Error) -> String {
    format!("Extension catalog: {err}")
}
