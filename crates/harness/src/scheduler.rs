//! Durable schedules for recurring card work.

use chrono::{DateTime, Days, NaiveTime, TimeDelta, Utc};
use rusqlite::{params, types::Type, Connection, Row};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

const COLUMNS: &str =
    "id, card_id, project_id, kind, enabled, next_seconds, next_nanos, last_seconds, last_nanos";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleKind {
    Interval { seconds: u64 },
    Daily { time: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub card_id: String,
    pub project_id: String,
    pub kind: ScheduleKind,
    pub enabled: bool,
    pub next_at: DateTime<Utc>,
    pub last_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub struct ScheduleStore {
    conn: Mutex<Connection>,
}

impl ScheduleStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS schedules (
                 id TEXT PRIMARY KEY NOT NULL,
                 card_id TEXT NOT NULL,
                 project_id TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 enabled INTEGER NOT NULL,
                 next_seconds INTEGER NOT NULL,
                 next_nanos INTEGER NOT NULL,
                 last_seconds INTEGER,
                 last_nanos INTEGER
             );
             CREATE INDEX IF NOT EXISTS schedules_due
             ON schedules (next_seconds, next_nanos, id) WHERE enabled = 1;",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::open(Path::new(":memory:"))
    }

    pub fn create(
        &self,
        card_id: &str,
        project_id: &str,
        kind: ScheduleKind,
        from: DateTime<Utc>,
    ) -> Result<Schedule, String> {
        let next_at = next_occurrence(&kind, from, 0)?;
        let kind_json = serde_json::to_string(&kind).map_err(|e| e.to_string())?;
        let schedule = Schedule {
            id: format!("sch-{}", Uuid::new_v4()),
            card_id: card_id.to_string(),
            project_id: project_id.to_string(),
            kind,
            enabled: true,
            next_at,
            last_at: None,
        };
        self.lock()?
            .execute(
                "INSERT INTO schedules
                 (id, card_id, project_id, kind, enabled, next_seconds, next_nanos)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
                params![
                    schedule.id,
                    card_id,
                    project_id,
                    kind_json,
                    next_at.timestamp(),
                    next_at.timestamp_subsec_nanos()
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(schedule)
    }

    pub fn list(&self, project_id: Option<&str>) -> Result<Vec<Schedule>, String> {
        self.query(
            &format!(
                "SELECT {COLUMNS} FROM schedules WHERE (?1 IS NULL OR project_id = ?1) ORDER BY id"
            ),
            [project_id],
        )
    }

    pub fn due(&self, now: DateTime<Utc>) -> Result<Vec<Schedule>, String> {
        self.query(
            &format!(
                "SELECT {COLUMNS} FROM schedules
                 WHERE enabled = 1 AND (next_seconds, next_nanos) <= (?1, ?2)
                 ORDER BY next_seconds, next_nanos, id"
            ),
            params![now.timestamp(), now.timestamp_subsec_nanos()],
        )
    }

    pub fn mark_run(&self, id: &str, now: DateTime<Utc>) -> Result<Schedule, String> {
        let conn = self.lock()?;
        let kind_json: String = conn
            .query_row("SELECT kind FROM schedules WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .map_err(|e| e.to_string())?;
        let kind = serde_json::from_str(&kind_json).map_err(|e| e.to_string())?;
        let next_at = next_occurrence(&kind, now, 1)?;
        conn.query_one(
            &format!(
                "UPDATE schedules
                 SET next_seconds = ?2, next_nanos = ?3, last_seconds = ?4, last_nanos = ?5
                 WHERE id = ?1 RETURNING {COLUMNS}"
            ),
            params![
                id,
                next_at.timestamp(),
                next_at.timestamp_subsec_nanos(),
                now.timestamp(),
                now.timestamp_subsec_nanos()
            ],
            read_schedule,
        )
        .map_err(|e| e.to_string())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<Schedule, String> {
        self.lock()?
            .query_one(
                &format!("UPDATE schedules SET enabled = ?2 WHERE id = ?1 RETURNING {COLUMNS}"),
                params![id, enabled],
                read_schedule,
            )
            .map_err(|e| e.to_string())
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        self.lock()?
            .execute("DELETE FROM schedules WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn query(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Schedule>, String> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params, read_schedule)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(|e| format!("lock: {e}"))
    }
}

fn read_schedule(row: &Row<'_>) -> rusqlite::Result<Schedule> {
    let kind_json: String = row.get(3)?;
    let kind = serde_json::from_str(&kind_json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(e)))?;
    let last_at = row
        .get::<_, Option<i64>>(7)?
        .map(|seconds| read_timestamp(seconds, row.get(8)?, 7))
        .transpose()?;
    Ok(Schedule {
        id: row.get(0)?,
        card_id: row.get(1)?,
        project_id: row.get(2)?,
        kind,
        enabled: row.get(4)?,
        next_at: read_timestamp(row.get(5)?, row.get(6)?, 5)?,
        last_at,
    })
}

fn read_timestamp(seconds: i64, nanos: u32, column: usize) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::from_timestamp(seconds, nanos)
        .ok_or(rusqlite::Error::IntegralValueOutOfRange(column, seconds))
}

fn next_occurrence(
    kind: &ScheduleKind,
    from: DateTime<Utc>,
    min_seconds: u64,
) -> Result<DateTime<Utc>, String> {
    let next_at = match kind {
        ScheduleKind::Interval { seconds } => i64::try_from((*seconds).max(min_seconds))
            .ok()
            .and_then(TimeDelta::try_seconds)
            .and_then(|delta| from.checked_add_signed(delta)),
        ScheduleKind::Daily { time } => {
            let bytes = time.as_bytes();
            let invalid_time = || "daily schedule time must be HH:MM in UTC".to_string();
            if bytes.len() != 5
                || bytes[2] != b':'
                || !bytes[..2].iter().chain(&bytes[3..]).all(u8::is_ascii_digit)
            {
                return Err(invalid_time());
            }
            let time = NaiveTime::parse_from_str(time, "%H:%M").map_err(|_| invalid_time())?;
            let today = from.date_naive().and_time(time).and_utc();
            if today > from {
                Some(today)
            } else {
                today.checked_add_days(Days::new(1))
            }
        }
    };
    next_at.ok_or_else(|| "next schedule time is out of range".to_string())
}
