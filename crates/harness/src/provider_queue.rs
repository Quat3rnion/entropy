//! Durable per-provider FIFO queues for deferred work.
//!
//! When the scheduler or dispatcher cannot run work because a provider is at
//! its concurrency limit, it enqueues the item instead of failing it. The
//! queue is SQLite-backed so a controller restart preserves order. Dequeue is
//! FIFO per provider, first-in first-out; a paused provider (limit 0) keeps
//! its queue intact until the operator raises the limit.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedItem {
    pub id: String,
    pub provider_id: String,
    /// What to run when dequeued: a schedule id or a card id.
    pub kind: String,
    pub target_id: String,
    pub project_id: String,
    pub enqueued_at: String,
}

#[derive(Debug)]
pub struct ProviderQueue {
    conn: Mutex<Connection>,
}

impl ProviderQueue {
    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS provider_queue (
                 id TEXT PRIMARY KEY,
                 provider_id TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 target_id TEXT NOT NULL,
                 project_id TEXT NOT NULL,
                 enqueued_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS provider_queue_provider
             ON provider_queue (provider_id, enqueued_at);",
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

    pub fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    /// Append an item to one provider's queue. Order is insertion order.
    pub fn enqueue(
        &self,
        provider_id: &str,
        kind: &str,
        target_id: &str,
        project_id: &str,
    ) -> Result<QueuedItem, String> {
        if kind != "schedule" && kind != "card" && kind != "card_phase" && kind != "recipe" {
            return Err(format!("unknown queue kind '{kind}'"));
        }
        let item = QueuedItem {
            id: format!("pq-{}", Uuid::new_v4()),
            provider_id: provider_id.to_string(),
            kind: kind.to_string(),
            target_id: target_id.to_string(),
            project_id: project_id.to_string(),
            enqueued_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        };
        if kind == "schedule" {
            // One row per firing: a repeated sweep keeps the first place.
            let conn = self.lock()?;
            let existing = conn
                .query_row(
                    "SELECT id, provider_id, kind, target_id, project_id, enqueued_at
                     FROM provider_queue WHERE kind='schedule' AND target_id=?1
                     ORDER BY enqueued_at, id LIMIT 1",
                    [target_id],
                    read_item,
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some(existing) = existing {
                return Ok(existing);
            }
            conn.execute(
                "INSERT INTO provider_queue (id, provider_id, kind, target_id, project_id, enqueued_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    item.id,
                    item.provider_id,
                    item.kind,
                    item.target_id,
                    item.project_id,
                    item.enqueued_at
                ],
            )
            .map_err(|e| e.to_string())?;
            return Ok(item);
        }
        self.insert(&item)?;
        Ok(item)
    }

    /// Whether any row of this kind already waits for the target.
    pub(crate) fn has_target(&self, kind: &str, target_id: &str) -> Result<bool, String> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_queue WHERE kind=?1 AND target_id=?2)",
                [kind, target_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())
    }

    pub(crate) fn is_first(&self, item: &QueuedItem) -> Result<bool, String> {
        self.lock()?.query_row(
            "SELECT id = (SELECT id FROM provider_queue WHERE provider_id=?1 ORDER BY enqueued_at, id LIMIT 1)
             FROM provider_queue WHERE id=?2",
            params![item.provider_id, item.id], |row| row.get::<_, bool>(0),
        ).optional().map_err(|e| e.to_string())?
            .ok_or_else(|| "The queued model phase was cancelled.".into())
    }

    pub(crate) fn contains(&self, id: &str) -> Result<bool, String> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_queue WHERE id=?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())
    }

    pub(crate) fn head(&self, provider_id: &str) -> Result<Option<QueuedItem>, String> {
        self.lock()?
            .query_row(
                "SELECT id, provider_id, kind, target_id, project_id, enqueued_at
             FROM provider_queue WHERE provider_id=?1 ORDER BY enqueued_at, id LIMIT 1",
                [provider_id],
                read_item,
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    /// New work yields to the same queue head used by dispatcher admission.
    /// Keep the queue check and gate acquisition ordered against enqueue.
    pub(crate) fn try_acquire_unqueued(
        &self,
        gate: &std::sync::Arc<crate::concurrency::ConcurrencyGate>,
        provider: &str,
    ) -> Result<Option<crate::concurrency::OwnedPermit>, crate::concurrency::GateError> {
        use crate::concurrency::GateError;
        let conn = self.lock().map_err(GateError::Persist)?;
        let queued: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_queue WHERE provider_id=?1)",
                [provider],
                |row| row.get(0),
            )
            .map_err(|error| GateError::Persist(error.to_string()))?;
        if queued && gate.limit_for(provider).map_err(GateError::Persist)? != Some(0) {
            return Ok(None);
        }
        gate.try_acquire_owned(provider).map(Some)
    }

    pub(crate) fn enqueue_best_of(
        &self,
        provider: &str,
        attempt: &str,
        project: &str,
    ) -> Result<(), String> {
        self.insert(&QueuedItem {
            id: format!("pq-{attempt}"),
            provider_id: provider.into(),
            kind: "best_of".into(),
            target_id: attempt.into(),
            project_id: project.into(),
            enqueued_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        })
    }

    pub(crate) fn restore(&self, item: &QueuedItem) -> Result<(), String> {
        self.insert(item)
    }

    fn insert(&self, item: &QueuedItem) -> Result<(), String> {
        self.lock()?
            .execute(
                "INSERT INTO provider_queue (id, provider_id, kind, target_id, project_id, enqueued_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(id) DO NOTHING",
                params![
                    item.id,
                    item.provider_id,
                    item.kind,
                    item.target_id,
                    item.project_id,
                    item.enqueued_at
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Pop the oldest item for a provider, FIFO. None when the queue is empty.
    pub fn dequeue(&self, provider_id: &str) -> Result<Option<QueuedItem>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "DELETE FROM provider_queue WHERE id = (
                 SELECT id FROM provider_queue WHERE provider_id = ?1
                 ORDER BY enqueued_at, id LIMIT 1
             ) AND kind != 'card_phase'
               RETURNING id, provider_id, kind, target_id, project_id, enqueued_at",
            params![provider_id],
            read_item,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// Peek without popping: the queue depth per provider, for the UI.
    pub fn depth(&self, provider_id: &str) -> Result<u64, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT COUNT(*) FROM provider_queue WHERE provider_id = ?1",
            params![provider_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count as u64)
        .map_err(|e| e.to_string())
    }

    /// Depth for every provider that has queued work.
    pub fn depths(&self) -> Result<Vec<(String, u64)>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT provider_id, COUNT(*) FROM provider_queue GROUP BY provider_id ORDER BY provider_id")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Every queued item for a provider, oldest first (the drain order).
    pub fn items(&self, provider_id: &str) -> Result<Vec<QueuedItem>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, provider_id, kind, target_id, project_id, enqueued_at
                 FROM provider_queue WHERE provider_id = ?1 ORDER BY enqueued_at, id",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![provider_id], read_item)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Drop every queued row of one kind for a target that no longer exists
    /// or must not run, such as a deleted schedule or an archived card.
    pub fn remove_target(&self, kind: &str, target_id: &str) -> Result<usize, String> {
        self.lock()?
            .execute(
                "DELETE FROM provider_queue WHERE kind = ?1 AND target_id = ?2",
                params![kind, target_id],
            )
            .map_err(|e| e.to_string())
    }

    /// Remove one row and return it, so the caller owns it. None when it is
    /// already gone.
    pub(crate) fn take(&self, id: &str) -> Result<Option<QueuedItem>, String> {
        self.lock()?
            .query_row(
                "DELETE FROM provider_queue WHERE id = ?1
                 RETURNING id, provider_id, kind, target_id, project_id, enqueued_at",
                params![id],
                read_item,
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    /// Remove a queued item by id (operator cancellation).
    pub fn remove(&self, id: &str) -> Result<bool, String> {
        let conn = self.lock()?;
        let changed = conn
            .execute("DELETE FROM provider_queue WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }
}

fn read_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueuedItem> {
    Ok(QueuedItem {
        id: row.get(0)?,
        provider_id: row.get(1)?,
        kind: row.get(2)?,
        target_id: row.get(3)?,
        project_id: row.get(4)?,
        enqueued_at: row.get(5)?,
    })
}

/// JSON view for the API/UI.
pub fn item_view(item: &QueuedItem) -> serde_json::Value {
    json!({
        "id": item.id,
        "provider_id": item.provider_id,
        "kind": item.kind,
        "target_id": item.target_id,
        "project_id": item.project_id,
        "enqueued_at": item.enqueued_at,
    })
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let queue = ProviderQueue::open_in_memory().unwrap();

        queue
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = queue.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        queue
            .enqueue("provider", "card", "card", "project")
            .unwrap();
        assert_eq!(queue.depth("provider").unwrap(), 1);
        let rows: i64 = queue
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}
