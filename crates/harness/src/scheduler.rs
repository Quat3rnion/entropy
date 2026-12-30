//! Durable schedules for recurring card work.

use chrono::{DateTime, Days, NaiveTime, TimeDelta, Utc};
use rusqlite::{params, types::Type, Connection, Row};
use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

const COLUMNS: &str = "id, card_id, project_id, target, kind, enabled, next_seconds, next_nanos, last_seconds, last_nanos, profile_id";

/// What a schedule executes when it is due. A card is readied and dispatched;
/// a prompt is sent to orchestrator chat with the configured model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ScheduleTarget {
    Card {
        id: String,
    },
    Prompt {
        text: String,
    },
    Goal {
        id: String,
    },
    Recipe {
        name: String,
        parameters: std::collections::BTreeMap<String, serde_json::Value>,
        fingerprint: String,
        /// Agent names reviewed when this schedule was created. New
        /// schedules persist them so binding checks never need the recipe
        /// file; schedules saved before this field keep `None` and fall
        /// back to loading the recipe.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipe_agents: Option<Vec<String>>,
    },
    #[serde(rename = "host_probe")]
    HostProbe {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ScheduleKind {
    Interval { seconds: u64 },
    Daily { time: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub card_id: String,
    pub project_id: String,
    #[serde(default = "crate::profiles::general_id")]
    pub profile_id: String,
    pub target: ScheduleTarget,
    pub kind: ScheduleKind,
    pub enabled: bool,
    pub next_at: DateTime<Utc>,
    pub last_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub struct ScheduleStore {
    db: crate::sqlite::SqliteDb,
}

impl ScheduleStore {
    const SCHEMA: &'static str = "CREATE TABLE IF NOT EXISTS schedules (
                 id TEXT PRIMARY KEY NOT NULL,
                 card_id TEXT NOT NULL,
                 project_id TEXT NOT NULL,
                 profile_id TEXT NOT NULL DEFAULT 'general',
                 target TEXT NOT NULL DEFAULT '',
                 kind TEXT NOT NULL,
                 enabled INTEGER NOT NULL,
                 next_seconds INTEGER NOT NULL,
                 next_nanos INTEGER NOT NULL,
                 last_seconds INTEGER,
                 last_nanos INTEGER
             );
             CREATE INDEX IF NOT EXISTS schedules_due
             ON schedules (next_seconds, next_nanos, id) WHERE enabled = 1;";

    pub fn open(path: &Path) -> Result<Self, String> {
        let db = crate::sqlite::SqliteDb::open(path, Self::SCHEMA).map_err(|e| e.to_string())?;
        Self::finish_open(db)
    }

    fn finish_open(db: crate::sqlite::SqliteDb) -> Result<Self, String> {
        {
            let conn = db.lock()?;
            // Older schedules targeted a card only.
            let _ = conn.execute(
                "ALTER TABLE schedules ADD COLUMN target TEXT NOT NULL DEFAULT ''",
                [],
            );
            crate::goals::initialize(&conn)?;
            if conn
                .query_row(
                    "SELECT count(*) FROM pragma_table_info('schedules') WHERE name='profile_id'",
                    [],
                    |row| row.get::<_, u32>(0),
                )
                .map_err(|e| e.to_string())?
                == 0
            {
                conn.execute(
                    "ALTER TABLE schedules ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'general'",
                    [],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(Self { db })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let db =
            crate::sqlite::SqliteDb::open_in_memory(Self::SCHEMA).map_err(|e| e.to_string())?;
        Self::finish_open(db)
    }

    pub fn create(
        &self,
        card_id: &str,
        project_id: &str,
        kind: ScheduleKind,
        from: DateTime<Utc>,
    ) -> Result<Schedule, String> {
        self.create_target(
            &ScheduleTarget::Card {
                id: card_id.to_string(),
            },
            card_id,
            project_id,
            kind,
            from,
        )
    }

    /// Create a schedule that sends a raw prompt to orchestrator chat.
    pub fn create_prompt(
        &self,
        project_id: &str,
        text: &str,
        kind: ScheduleKind,
        from: DateTime<Utc>,
    ) -> Result<Schedule, String> {
        self.create_target(
            &ScheduleTarget::Prompt {
                text: text.to_string(),
            },
            "",
            project_id,
            kind,
            from,
        )
    }

    fn create_target(
        &self,
        target: &ScheduleTarget,
        card_id: &str,
        project_id: &str,
        kind: ScheduleKind,
        from: DateTime<Utc>,
    ) -> Result<Schedule, String> {
        let conn = self.lock()?;
        Self::insert_target(&conn, target, card_id, project_id, kind, from)
    }

    pub(crate) fn create_recipe(
        &self,
        project_id: &str,
        name: &str,
        parameters: std::collections::BTreeMap<String, serde_json::Value>,
        fingerprint: String,
        recipe_agents: Vec<String>,
        kind: ScheduleKind,
        from: DateTime<Utc>,
    ) -> Result<Schedule, String> {
        self.create_target(
            &ScheduleTarget::Recipe {
                name: name.into(),
                parameters,
                fingerprint,
                recipe_agents: Some(recipe_agents),
            },
            "",
            project_id,
            kind,
            from,
        )
    }

    pub(crate) fn insert_target(
        conn: &Connection,
        target: &ScheduleTarget,
        card_id: &str,
        project_id: &str,
        kind: ScheduleKind,
        from: DateTime<Utc>,
    ) -> Result<Schedule, String> {
        Self::insert_for_profile(
            conn,
            target,
            card_id,
            project_id,
            kind,
            from,
            crate::profiles::GENERAL,
        )
    }

    pub(crate) fn create_for_profile(
        &self,
        target: &ScheduleTarget,
        project: &str,
        kind: ScheduleKind,
        from: DateTime<Utc>,
        profile: &str,
    ) -> Result<Schedule, String> {
        let card = match target {
            ScheduleTarget::Card { id } => id,
            _ => "",
        };
        let conn = self.lock()?;
        Self::insert_for_profile(&conn, target, card, project, kind, from, profile)
    }

    fn insert_for_profile(
        conn: &Connection,
        target: &ScheduleTarget,
        card_id: &str,
        project_id: &str,
        kind: ScheduleKind,
        from: DateTime<Utc>,
        profile: &str,
    ) -> Result<Schedule, String> {
        let next_at = next_occurrence(&kind, from, 0)?;
        let kind_json = serde_json::to_string(&kind).map_err(|e| e.to_string())?;
        let target_json = serde_json::to_string(target).map_err(|e| e.to_string())?;
        let schedule = Schedule {
            id: format!("sch-{}", Uuid::new_v4()),
            card_id: card_id.to_string(),
            project_id: project_id.to_string(),
            profile_id: profile.into(),
            target: target.clone(),
            kind,
            enabled: true,
            next_at,
            last_at: None,
        };
        conn.execute(
            "INSERT INTO schedules
                 (id, card_id, project_id, target, kind, enabled, next_seconds, next_nanos, profile_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?8)",
            params![
                schedule.id,
                card_id,
                project_id,
                target_json,
                kind_json,
                next_at.timestamp(),
                next_at.timestamp_subsec_nanos(),
                profile,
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

    pub fn get(&self, id: &str) -> Result<Option<Schedule>, String> {
        let conn = self.lock()?;
        Self::get_in(&conn, id)
    }

    pub(crate) fn get_in(conn: &Connection, id: &str) -> Result<Option<Schedule>, String> {
        use rusqlite::OptionalExtension;
        conn.query_row(
            &format!("SELECT {COLUMNS} FROM schedules WHERE id = ?1"),
            [id],
            read_schedule,
        )
        .optional()
        .map_err(|e| e.to_string())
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
        Self::mark_run_in(&conn, id, now)
    }

    pub(crate) fn mark_run_in(
        conn: &Connection,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<Schedule, String> {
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
        let conn = self.lock()?;
        Self::set_enabled_in(&conn, id, enabled)
    }

    pub(crate) fn set_enabled_in(
        conn: &Connection,
        id: &str,
        enabled: bool,
    ) -> Result<Schedule, String> {
        conn.query_one(
            &format!("UPDATE schedules SET enabled = ?2 WHERE id = ?1 RETURNING {COLUMNS}"),
            params![id, enabled],
            read_schedule,
        )
        .map_err(|e| e.to_string())
    }

    pub(crate) fn set_kind_in(
        conn: &Connection,
        id: &str,
        kind: &ScheduleKind,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let next = next_occurrence(kind, now, 1)?;
        conn.execute(
            "UPDATE schedules SET kind = ?2, next_seconds = ?3, next_nanos = ?4 WHERE id = ?1",
            params![
                id,
                serde_json::to_string(kind).map_err(|e| e.to_string())?,
                next.timestamp(),
                next.timestamp_subsec_nanos()
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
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

    pub(crate) fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.db.lock()
    }
}

fn read_schedule(row: &Row<'_>) -> rusqlite::Result<Schedule> {
    let target_json: String = row.get(3)?;
    let target = if target_json.trim().is_empty() {
        ScheduleTarget::Card { id: row.get(1)? }
    } else {
        serde_json::from_str(&target_json)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(e)))?
    };
    let kind_json: String = row.get(4)?;
    let kind = serde_json::from_str(&kind_json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, Type::Text, Box::new(e)))?;
    let last_at = row
        .get::<_, Option<i64>>(8)?
        .map(|seconds| read_timestamp(seconds, row.get(9)?, 8))
        .transpose()?;
    Ok(Schedule {
        id: row.get(0)?,
        card_id: row.get(1)?,
        project_id: row.get(2)?,
        profile_id: row.get(10)?,
        target,
        kind,
        enabled: row.get(5)?,
        next_at: read_timestamp(row.get(6)?, row.get(7)?, 6)?,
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
