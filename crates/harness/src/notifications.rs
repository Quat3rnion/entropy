//! Durable operator notifications. A run that finishes, blocks or asks a
//! question leaves a record here; the operator does not need to watch a page.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

/// Controller-side selection of which notices a signed-in install should be
/// pushed. Kept separate from the durable inbox so selection rules can evolve
/// without touching storage or routes.
pub(crate) mod eligibility;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/notifications.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationKind {
    Dispatched,
    Completed,
    Question,
    Blocked,
    Failed,
    Published,
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub id: String,
    pub at: DateTime<Utc>,
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
    pub card_id: Option<String>,
    pub session_id: Option<String>,
    pub read: bool,
}

crate::store_facade::store_facade! {
NotificationStore(NotificationStorage, SqliteNotificationStore) -> String;
    [in_memory open_in_memory;]
    pub fn append(&self, kind: NotificationKind, title: &str, body: &str, card_id: Option<&str>, session_id: Option<&str>) -> Result<Notification, String>;
    fn read(&self, unread_only: bool, since: Option<String>) -> Result<Vec<Notification>, String>;
    pub(crate) fn has_forge_event(&self, event: &str) -> Result<bool, String>;
    pub(crate) fn forge_event(&self, event: &str, card: &str, title: &str, quote: &str) -> Result<(), String>;
    pub fn mark_read(&self, id: &str) -> Result<(), String>;
}

impl NotificationStore {
    pub fn list(&self, unread_only: bool) -> Result<Vec<Notification>, String> {
        self.read(unread_only, None)
    }

    pub(crate) fn since(&self, since: DateTime<Utc>) -> Result<Vec<Notification>, String> {
        self.read(false, Some(since.to_rfc3339()))
    }
}

#[derive(Debug)]
struct SqliteNotificationStore {
    conn: Mutex<Connection>,
}

impl SqliteNotificationStore {
    fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS notifications (
                 id TEXT PRIMARY KEY, at TEXT NOT NULL, kind TEXT NOT NULL,
                 title TEXT NOT NULL, body TEXT NOT NULL,
                 card_id TEXT, session_id TEXT, read INTEGER NOT NULL DEFAULT 0
             );",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(|e| format!("lock: {e}"))
    }

    fn append(
        &self,
        kind: NotificationKind,
        title: &str,
        body: &str,
        card_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Notification, String> {
        let conn = self.lock()?;
        let label = match kind {
            NotificationKind::Dispatched => "dispatched",
            NotificationKind::Completed => "completed",
            NotificationKind::Question => "question",
            NotificationKind::Blocked => "blocked",
            NotificationKind::Failed => "failed",
            NotificationKind::Published => "published",
            NotificationKind::Info => "info",
            NotificationKind::Warning => "warning",
            NotificationKind::Error => "error",
        };
        let notice = Notification {
            id: format!("note-{}", Uuid::new_v4()),
            at: Utc::now(),
            kind,
            title: title.to_string(),
            body: body.to_string(),
            card_id: card_id.map(str::to_string),
            session_id: session_id.map(str::to_string),
            read: false,
        };
        conn.execute(
            "INSERT INTO notifications (id, at, kind, title, body, card_id, session_id, read)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
            params![
                notice.id,
                notice.at.to_rfc3339(),
                label,
                notice.title,
                notice.body,
                notice.card_id,
                notice.session_id
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(notice)
    }

    fn read(&self, unread_only: bool, since: Option<String>) -> Result<Vec<Notification>, String> {
        let conn = self.lock()?;
        let sql = "SELECT id, at, kind, title, body, card_id, session_id, read FROM notifications
                   WHERE (?1=0 OR read=0) AND (?2 IS NULL OR julianday(at)>=julianday(?2)) ORDER BY at";
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![unread_only, since], |row| {
                let at: String = row.get(1)?;
                let kind: String = row.get(2)?;
                let read: i64 = row.get(7)?;
                Ok(Notification {
                    id: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    kind: match kind.as_str() {
                        "dispatched" => NotificationKind::Dispatched,
                        "question" => NotificationKind::Question,
                        "blocked" => NotificationKind::Blocked,
                        "failed" => NotificationKind::Failed,
                        "published" => NotificationKind::Published,
                        "info" => NotificationKind::Info,
                        "warning" => NotificationKind::Warning,
                        "error" => NotificationKind::Error,
                        _ => NotificationKind::Completed,
                    },
                    title: row.get(3)?,
                    body: row.get(4)?,
                    card_id: row.get(5)?,
                    session_id: row.get(6)?,
                    read: read != 0,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    fn has_forge_event(&self, event: &str) -> Result<bool, String> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM notifications WHERE id=?1)",
                [format!("forge-{event}")],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())
    }

    fn forge_event(&self, event: &str, card: &str, title: &str, quote: &str) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT OR IGNORE INTO notifications (id,at,kind,title,body,card_id,read)
             VALUES (?1,?2,'info',?3,?4,?5,0)",
                params![
                    format!("forge-{event}"),
                    Utc::now().to_rfc3339(),
                    title,
                    quote,
                    card
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn mark_read(&self, id: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE notifications SET read = 1 WHERE id = ?1",
            params![id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }
}
