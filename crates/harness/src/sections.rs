//! Project-defined board sections. A section names a lane and maps it to a
//! canonical card status; the controller still enforces every transition.

use crate::board::CardStatus;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub position: i32,
    pub status: CardStatus,
}

#[derive(Debug)]
pub struct SectionStore {
    conn: Mutex<Connection>,
}

impl SectionStore {
    pub fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS sections (
                 id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                 name TEXT NOT NULL, position INTEGER NOT NULL, status TEXT NOT NULL,
                 UNIQUE(project_id, name)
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

    pub fn create(
        &self,
        project_id: &str,
        name: &str,
        status: CardStatus,
        position: i32,
    ) -> Result<Section, String> {
        if name.trim().is_empty() {
            return Err("section name is required".to_string());
        }
        let conn = self.lock()?;
        let section = Section {
            id: format!("sec-{}", Uuid::new_v4()),
            project_id: project_id.to_string(),
            name: name.to_string(),
            position,
            status,
        };
        let label = match status {
            CardStatus::Triage => "triage",
            CardStatus::Todo => "todo",
            CardStatus::Ready => "ready",
            CardStatus::Running => "running",
            CardStatus::Paused => "paused",
            CardStatus::Blocked => "blocked",
            CardStatus::Review => "review",
            CardStatus::Done => "done",
            CardStatus::Canceled => "canceled",
            CardStatus::Draft => "draft",
            CardStatus::Archived => "archived",
        };
        conn.execute(
            "INSERT INTO sections (id, project_id, name, position, status) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![section.id, section.project_id, section.name, section.position, label],
        )
        .map_err(|e| e.to_string())?;
        Ok(section)
    }

    pub fn list(&self, project_id: &str) -> Result<Vec<Section>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, name, position, status FROM sections
                 WHERE project_id = ?1 ORDER BY position, name",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let status: String = row.get(4)?;
                Ok(Section {
                    id: row.get(0)?,
                    project_id: row.get(1)?,
                    name: row.get(2)?,
                    position: row.get(3)?,
                    status: parse_status(&status),
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM sections WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn parse_status(value: &str) -> CardStatus {
    match value {
        "triage" => CardStatus::Triage,
        "todo" => CardStatus::Todo,
        "ready" => CardStatus::Ready,
        "running" => CardStatus::Running,
        "paused" => CardStatus::Paused,
        "blocked" => CardStatus::Blocked,
        "review" => CardStatus::Review,
        "done" => CardStatus::Done,
        "canceled" => CardStatus::Canceled,
        "draft" => CardStatus::Draft,
        _ => CardStatus::Archived,
    }
}
