//! Forge links: the durable join between cards and GitLab items, and project
//! forge settings. Tokens stay in the controller environment; the store keeps
//! only the variable NAME.

mod feed;
pub(crate) mod upstreams;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

// Reserve this namespace in the legacy project-key column. The unique index
// already includes that column, the card, the item kind, and the item number.
pub(crate) const CONNECTED_KEY_PREFIX: &str = "connected:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeLinkKind {
    Issue,
    MergeRequest,
}

impl ForgeLinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::MergeRequest => "merge_request",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "issue" => Some(Self::Issue),
            "merge_request" => Some(Self::MergeRequest),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForgeLink {
    pub id: String,
    pub card_id: String,
    pub project_id: String,
    pub kind: ForgeLinkKind,
    pub gitlab_project: String,
    pub iid: u64,
    pub web_url: String,
    pub title: String,
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ForgeLink {
    pub(crate) fn connected_provider(&self) -> Option<&str> {
        let (provider, _) = self
            .gitlab_project
            .strip_prefix(CONNECTED_KEY_PREFIX)?
            .split_once(':')?;
        self.id.starts_with("flnk-connected-").then_some(provider)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForgeSettings {
    pub project_id: String,
    /// GitLab project id or URL-encoded path.
    pub gitlab_project: Option<String>,
    /// Environment variable that holds the token. Never the value.
    pub token_var: Option<String>,
    /// The username the token belongs to, cached from a successful whoami.
    pub account: Option<String>,
    /// Default branch used when opening merge requests from cards.
    pub default_branch: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct ForgeStore {
    db: crate::sqlite::SqliteDb,
    /// Serialize secret attachment and removal of its owning registry entry.
    pub(crate) upstream_changes: Mutex<()>,
}

pub(crate) const TOKEN_VAR_RULE: &str =
    "token_var must be the name of a GitLab token variable, such as GITLAB_TOKEN. \
     Use capital letters, digits and underscores, include GITLAB and end with TOKEN or _PAT.";

/// The value of this variable is sent to GitLab, so it can name only a
/// variable that holds a GitLab token.
pub(crate) fn gitlab_token_var(name: &str) -> bool {
    name.bytes()
        .all(|c| c.is_ascii_uppercase() || c == b'_' || c.is_ascii_digit())
        && name.contains("GITLAB")
        && (name.ends_with("TOKEN") || name.ends_with("_PAT"))
}

impl ForgeStore {
    const SCHEMA: &'static str = "CREATE TABLE IF NOT EXISTS forge_links (
                 id TEXT PRIMARY KEY, card_id TEXT NOT NULL, project_id TEXT NOT NULL,
                 kind TEXT NOT NULL, gitlab_project TEXT NOT NULL, iid INTEGER NOT NULL,
                 web_url TEXT NOT NULL, title TEXT NOT NULL, state TEXT NOT NULL,
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                 UNIQUE (card_id, gitlab_project, kind, iid)
             );
             CREATE INDEX IF NOT EXISTS forge_links_card ON forge_links (card_id);
             CREATE TABLE IF NOT EXISTS card_worktrees (
                 card_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, path TEXT NOT NULL,
                 branch TEXT NOT NULL, base_branch TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS forge_settings (
                 project_id TEXT PRIMARY KEY, gitlab_project TEXT, token_var TEXT,
                 account TEXT, default_branch TEXT, updated_at TEXT NOT NULL
             );";

    pub fn open(path: &Path) -> Result<Self, String> {
        let db = crate::sqlite::SqliteDb::open(path, Self::SCHEMA).map_err(|e| e.to_string())?;
        Self::finish_open(db)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let db =
            crate::sqlite::SqliteDb::open_in_memory(Self::SCHEMA).map_err(|e| e.to_string())?;
        Self::finish_open(db)
    }

    fn finish_open(db: crate::sqlite::SqliteDb) -> Result<Self, String> {
        {
            let conn = db.lock()?;
            feed::initialize(&conn)?;
            upstreams::initialize(&conn)?;
        }
        Ok(Self {
            db,
            upstream_changes: Mutex::new(()),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.db.lock()
    }

    pub fn link(&self, link: &ForgeLink) -> Result<ForgeLink, String> {
        if link.gitlab_project.starts_with(CONNECTED_KEY_PREFIX)
            || link.gitlab_project.starts_with("upstream:")
        {
            return Err("This project key is reserved for connected forge links.".into());
        }
        self.store_link(link, false)
    }

    pub(crate) fn link_connected(&self, link: &ForgeLink) -> Result<ForgeLink, String> {
        self.store_link(link, true)
    }

    pub(crate) fn link_secondary_item(&self, link: &ForgeLink) -> Result<ForgeLink, String> {
        self.store_link(link, false)
    }

    fn store_link(&self, link: &ForgeLink, connected: bool) -> Result<ForgeLink, String> {
        let now = Utc::now();
        let mut stored = link.clone();
        stored.created_at = now;
        stored.updated_at = now;
        if connected {
            stored.id = format!("flnk-connected-{}", Uuid::new_v4());
        } else if stored.id.trim().is_empty() {
            stored.id = format!("flnk-{}", Uuid::new_v4());
        }
        let write = "INSERT INTO forge_links (id, card_id, project_id, kind, gitlab_project, iid, web_url, title, state, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(card_id, gitlab_project, kind, iid) DO UPDATE SET
                   web_url=excluded.web_url, title=excluded.title, state=excluded.state,
                   updated_at=excluded.updated_at";
        let created = stored.created_at.to_rfc3339();
        let updated = stored.updated_at.to_rfc3339();
        let iid = stored.iid as i64;
        let kind = stored.kind.as_str();
        let args = params![
            stored.id,
            stored.card_id,
            stored.project_id,
            kind,
            stored.gitlab_project,
            iid,
            stored.web_url,
            stored.title,
            stored.state,
            created,
            updated
        ];
        let conn = self.lock()?;
        if connected || stored.gitlab_project.starts_with("upstream:") {
            return conn.query_row(
                &format!("{write} RETURNING id, card_id, project_id, kind, gitlab_project, iid, web_url, title, state, created_at, updated_at"),
                args,
                Self::parse,
            )
            .map_err(|e| e.to_string());
        }
        conn.execute(write, args).map_err(|e| e.to_string())?;
        Ok(stored)
    }

    fn parse(row: &rusqlite::Row<'_>) -> Result<ForgeLink, rusqlite::Error> {
        let kind: String = row.get(3)?;
        let created: String = row.get(9)?;
        let updated: String = row.get(10)?;
        Ok(ForgeLink {
            id: row.get(0)?,
            card_id: row.get(1)?,
            project_id: row.get(2)?,
            kind: ForgeLinkKind::parse(&kind).ok_or(rusqlite::Error::InvalidQuery)?,
            gitlab_project: row.get(4)?,
            iid: row.get::<_, i64>(5)? as u64,
            web_url: row.get(6)?,
            title: row.get(7)?,
            state: row.get(8)?,
            created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
            updated_at: updated.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub fn links_for_card(&self, card_id: &str) -> Result<Vec<ForgeLink>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, project_id, kind, gitlab_project, iid, web_url, title, state, created_at, updated_at
                 FROM forge_links WHERE card_id = ?1 ORDER BY created_at",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![card_id], Self::parse)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn links_for_project(&self, project_id: &str) -> Result<Vec<ForgeLink>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, card_id, project_id, kind, gitlab_project, iid, web_url, title, state, created_at, updated_at
                 FROM forge_links WHERE project_id = ?1 ORDER BY updated_at DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![project_id], Self::parse)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn unlink(&self, id: &str) -> Result<(), String> {
        if id.starts_with("flnk-published-") {
            return Err("A published change remains linked to its card.".into());
        }
        self.lock()?
            .execute("DELETE FROM forge_links WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn settings(&self, project_id: &str) -> Result<ForgeSettings, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT gitlab_project, token_var, account, default_branch, updated_at FROM forge_settings WHERE project_id = ?1",
            params![project_id],
            |row| {
                let at: String = row.get(4)?;
                Ok(ForgeSettings {
                    project_id: project_id.to_string(),
                    gitlab_project: row.get(0)?,
                    token_var: row.get(1)?,
                    account: row.get(2)?,
                    default_branch: row.get(3)?,
                    updated_at: at.parse().unwrap_or_else(|_| Utc::now()),
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?
        .map(Ok)
        .unwrap_or_else(|| {
            Ok(ForgeSettings {
                project_id: project_id.to_string(),
                gitlab_project: None,
                token_var: None,
                account: None,
                default_branch: None,
                updated_at: Utc::now(),
            })
        })
    }

    pub fn save_settings(&self, settings: &ForgeSettings) -> Result<ForgeSettings, String> {
        let mut stored = settings.clone();
        stored.updated_at = Utc::now();
        if let Some(var) = stored.token_var.as_deref() {
            let clean = var.trim();
            if !gitlab_token_var(clean) {
                return Err(TOKEN_VAR_RULE.into());
            }
            stored.token_var = Some(clean.to_string());
        }
        self.lock()?
            .execute(
                "INSERT INTO forge_settings (project_id, gitlab_project, token_var, account, default_branch, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(project_id) DO UPDATE SET gitlab_project=excluded.gitlab_project,
                   token_var=excluded.token_var, account=excluded.account,
                   default_branch=excluded.default_branch, updated_at=excluded.updated_at",
                params![
                    stored.project_id,
                    stored.gitlab_project,
                    stored.token_var,
                    stored.account,
                    stored.default_branch,
                    stored.updated_at.to_rfc3339()
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(stored)
    }

    /// Resolve a client from saved settings, or the conventional variable.
    /// Record a provisioned card worktree.
    pub fn worktree_put(
        &self,
        card_id: &str,
        project_id: &str,
        path: &str,
        branch: &str,
        base_branch: &str,
    ) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO card_worktrees (card_id, project_id, path, branch, base_branch, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(card_id) DO UPDATE SET path=excluded.path, branch=excluded.branch,
                   base_branch=excluded.base_branch, created_at=excluded.created_at",
                params![card_id, project_id, path, branch, base_branch, Utc::now().to_rfc3339()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn worktree_get(
        &self,
        card_id: &str,
    ) -> Result<Option<(String, String, String, String)>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT path, branch, base_branch, created_at FROM card_worktrees WHERE card_id = ?1",
            params![card_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn worktree_delete(&self, card_id: &str) -> Result<(), String> {
        self.lock()?
            .execute(
                "DELETE FROM card_worktrees WHERE card_id = ?1",
                params![card_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Which transport this controller uses for forge operations: the glab
    /// CLI when installed and responsive (its keyring probe hangs on a
    /// locked keyring, which the probe catches), else the REST client.
    pub fn transport(&self) -> crate::forge_transport::ForgeTransport {
        match crate::forge_transport::glab_available(None) {
            Ok(()) => crate::forge_transport::ForgeTransport::Glab,
            Err(_) => crate::forge_transport::ForgeTransport::Rest,
        }
    }

    /// The CLI adapter for merge operations when the transport is glab;
    /// None means REST (the caller uses its existing client).
    pub fn glab_for_merge(
        &self,
        project_id: &str,
    ) -> Result<Option<crate::forge_cli::GlabCli>, String> {
        if self.transport() != crate::forge_transport::ForgeTransport::Glab {
            return Ok(None);
        }
        let settings = self.settings(project_id)?;
        let host = crate::gitlab::host_of(settings.gitlab_project.as_deref())
            .unwrap_or_else(|| "gitlab.com".to_string());
        Ok(Some(crate::forge_cli::GlabCli { host }))
    }
}

/// Card body template when importing a GitLab item. Untrusted remote text is
/// quoted with its source; nothing else is copied.
pub fn import_body(kind: ForgeLinkKind, item: &Value) -> String {
    let state = item["state"].as_str().unwrap_or("unknown");
    let author = item["author"]["username"]
        .as_str()
        .or_else(|| item["author"].as_str())
        .unwrap_or("unknown");
    let url = item["web_url"].as_str().unwrap_or("");
    let description = item["description"].as_str().unwrap_or("");
    let mut body = String::new();
    body.push_str(&format!(
        "Imported from GitLab {} !{} by {author}, state {state}.\nSource: {url}\n\n---\n",
        kind.as_str(),
        item["iid"].as_u64().unwrap_or(0)
    ));
    if description.trim().is_empty() {
        body.push_str("(no description was provided upstream)");
    } else {
        body.push_str(description.trim());
    }
    body.chars().take(12_000).collect()
}

pub fn labels_of(item: &Value) -> Vec<String> {
    item["labels"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn link_payload(
    card_id: &str,
    project_id: &str,
    kind: ForgeLinkKind,
    gitlab_project: &str,
    item: &Value,
) -> ForgeLink {
    ForgeLink {
        id: String::new(),
        card_id: card_id.to_string(),
        project_id: project_id.to_string(),
        kind,
        gitlab_project: gitlab_project.to_string(),
        iid: item["iid"].as_u64().unwrap_or(0),
        web_url: item["web_url"].as_str().unwrap_or("").to_string(),
        title: item["title"].as_str().unwrap_or("").to_string(),
        state: item["state"].as_str().unwrap_or("unknown").to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    }
}

/// Status comment posted back to GitLab when a card completes. Plain facts
/// only; no invented results.
pub fn completion_comment(card_id: &str, ok: bool, detail: &str) -> String {
    let verdict = if ok { "completed" } else { "failed" };
    format!(
        "Entropy card `{card_id}` {verdict}. {detail}\n\n_This comment was posted by the Entropy harness._"
    )
}

/// Compact JSON for API responses: a link row without timestamps.
pub fn link_view(link: &ForgeLink) -> Value {
    json!({
        "id": link.id, "card_id": link.card_id, "project_id": link.project_id,
        "kind": link.kind.as_str(), "gitlab_project": link.gitlab_project,
        "iid": link.iid, "web_url": link.web_url, "title": link.title,
        "state": link.state, "updated_at": link.updated_at.to_rfc3339()
    })
}
