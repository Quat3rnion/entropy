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

#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// A kind this controller version does not know. The stored string is kept as
    /// written so no reader can mistake an unknown event for a known one; it never
    /// collapses into `Completed`.
    Other(String),
}

impl NotificationKind {
    /// The wire and storage label. Known kinds keep their historical lowercase
    /// names; `Other` is the string that was stored.
    pub(crate) fn as_label(&self) -> &str {
        match self {
            Self::Dispatched => "dispatched",
            Self::Completed => "completed",
            Self::Question => "question",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Published => "published",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Other(label) => label,
        }
    }
}

impl Serialize for NotificationKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_label())
    }
}

impl<'de> Deserialize<'de> for NotificationKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let label = String::deserialize(deserializer)?;
        Ok(match label.as_str() {
            "dispatched" => Self::Dispatched,
            "completed" => Self::Completed,
            "question" => Self::Question,
            "blocked" => Self::Blocked,
            "failed" => Self::Failed,
            "published" => Self::Published,
            "info" => Self::Info,
            "warning" => Self::Warning,
            "error" => Self::Error,
            other => Self::Other(other.to_owned()),
        })
    }
}

/// A stable exclusive continuation: the last `(at, id)` of the previous page.
/// The next page holds only rows strictly older than this pair, so new arrivals
/// and rows leaving the filter cannot repeat or skip a row. The delivery cursor
/// (`since`) is separate and keeps its inclusive oldest-first semantics.
#[derive(Debug, Clone)]
pub struct NotificationCursor {
    pub at: DateTime<Utc>,
    pub id: String,
}

impl NotificationCursor {
    /// Parses the `at|id` form the inbox hands back to clients.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let (at, id) = raw.split_once('|')?;
        if at.is_empty() || id.is_empty() {
            return None;
        }
        Some(Self {
            at: at.parse().ok()?,
            id: id.to_owned(),
        })
    }
}

/// One inbox read. `limit` bounds the rows returned; `newest_first` orders an inbox
/// page and `before` continues exclusively from a previously loaded row. The
/// delivery path keeps its oldest-first cursor order and stays unbounded.
pub struct NotificationQuery {
    pub unread_only: bool,
    pub since: Option<String>,
    pub newest_first: bool,
    pub limit: Option<usize>,
    pub before: Option<NotificationCursor>,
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
    pub(crate) fn read(&self, query: &NotificationQuery) -> Result<Vec<Notification>, String>;
    pub(crate) fn count(&self, unread_only: bool) -> Result<usize, String>;
    pub(crate) fn has_forge_event(&self, event: &str) -> Result<bool, String>;
    pub(crate) fn forge_event(&self, event: &str, card: &str, title: &str, quote: &str) -> Result<(), String>;
    pub fn mark_read(&self, id: &str) -> Result<(), String>;
}

impl NotificationStore {
    pub fn list(&self, unread_only: bool) -> Result<Vec<Notification>, String> {
        self.read(&NotificationQuery {
            unread_only,
            since: None,
            newest_first: false,
            limit: None,
            before: None,
        })
    }

    pub(crate) fn since(&self, since: DateTime<Utc>) -> Result<Vec<Notification>, String> {
        self.read(&NotificationQuery {
            unread_only: false,
            since: Some(since.to_rfc3339()),
            newest_first: false,
            limit: None,
            before: None,
        })
    }

    /// 6.04: one bounded page of the inbox, newest first. `before` continues
    /// exclusively from the last row of the previous page, so pages tile the
    /// history without gaps or repeats even when rows arrive or are read between
    /// page loads; nothing is deleted.
    pub fn list_page(
        &self,
        unread_only: bool,
        limit: usize,
        before: Option<NotificationCursor>,
    ) -> Result<Vec<Notification>, String> {
        self.read(&NotificationQuery {
            unread_only,
            since: None,
            newest_first: true,
            limit: Some(limit),
            before,
        })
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
        // A poisoned SQLite connection stays usable.
        Ok(self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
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
                notice.kind.as_label(),
                notice.title,
                notice.body,
                notice.card_id,
                notice.session_id
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(notice)
    }

    fn read(&self, query: &NotificationQuery) -> Result<Vec<Notification>, String> {
        let conn = self.lock()?;
        // Equal timestamps fall back to id, so the order is total and pages never skip.
        let order = if query.newest_first {
            "ORDER BY at DESC, id DESC"
        } else {
            "ORDER BY at, id"
        };
        let limit = match query.limit {
            Some(limit) => format!(" LIMIT {limit}"),
            None => String::new(),
        };
        // The continuation is exclusive: only rows strictly older than the last
        // loaded (at, id) continue the page. Stored timestamps share one RFC 3339
        // shape and ids share one prefix shape, so text order is total order.
        let mut args: Vec<Box<dyn rusqlite::types::ToSql>> =
            vec![Box::new(query.unread_only), Box::new(query.since.clone())];
        let gate = match &query.before {
            Some(cursor) => {
                args.push(Box::new(cursor.at.to_rfc3339()));
                args.push(Box::new(cursor.id.clone()));
                " AND (at < ?3 OR (at = ?3 AND id < ?4))"
            }
            None => "",
        };
        let sql = format!(
            "SELECT id, at, kind, title, body, card_id, session_id, read FROM notifications
             WHERE (?1=0 OR read=0) AND (?2 IS NULL OR julianday(at)>=julianday(?2)){gate} {order}{limit}"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args.iter()), |row| {
                let at: String = row.get(1)?;
                let kind: String = row.get(2)?;
                let read: i64 = row.get(7)?;
                Ok(Notification {
                    id: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    kind: NotificationKind::deserialize(serde::de::IntoDeserializer::<
                        serde::de::value::Error,
                    >::into_deserializer(
                        kind.clone()
                    ))
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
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

    fn count(&self, unread_only: bool) -> Result<usize, String> {
        let conn = self.lock()?;
        let total: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM notifications WHERE (?1=0 OR read=0)",
                [unread_only],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(total as usize)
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

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let store = SqliteNotificationStore::open_in_memory().unwrap();

        store
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = store.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        store
            .append(NotificationKind::Warning, "after", "body", None, None)
            .unwrap();
        assert_eq!(
            store
                .read(&NotificationQuery {
                    unread_only: false,
                    since: None,
                    newest_first: false,
                    limit: None,
                    before: None,
                })
                .unwrap()
                .len(),
            1
        );
        let rows: i64 = store
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}
