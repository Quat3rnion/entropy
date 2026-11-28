//! Versioned project procedures. Procedures are plain text, not executable
//! packages, tool registrations, or permission grants.

use crate::board::{Board, BoardError};
use rusqlite::{params, Connection, Row, Transaction, TransactionBehavior};
use serde::Serialize;
use std::{fmt, path::Path, time::Duration};

/// An immutable revision of a procedure learned on a Board card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillRevision {
    pub name: String,
    pub version: u32,
    pub origin_card: String,
    pub procedure: String,
    pub trigger: Option<String>,
}

/// The exact revision served to a consuming run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillUse {
    pub card_id: String,
    pub run_id: String,
    pub version: u32,
}

/// A disabled, unknown, or out-of-project skill is unavailable.
#[derive(Debug)]
pub enum SkillError {
    Invalid,
    Unavailable,
    Board(BoardError),
    Storage(rusqlite::Error),
}

impl fmt::Display for SkillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("skill name, procedure, or trigger is empty"),
            Self::Unavailable => f.write_str("skill or revision is unavailable"),
            Self::Board(err) => write!(f, "skill card: {err}"),
            Self::Storage(err) => write!(f, "skill storage: {err}"),
        }
    }
}

impl std::error::Error for SkillError {}

impl From<BoardError> for SkillError {
    fn from(err: BoardError) -> Self {
        Self::Board(err)
    }
}

impl From<rusqlite::Error> for SkillError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(err)
    }
}

/// Durable project skill catalog with consumption records.
pub struct SkillStore {
    db: Connection,
}

fn revision(row: &Row<'_>) -> rusqlite::Result<SkillRevision> {
    Ok(SkillRevision {
        name: row.get("name")?,
        version: row.get("version")?,
        origin_card: row.get("origin_card")?,
        procedure: row.get("procedure")?,
        trigger: row.get("trigger")?,
    })
}

impl SkillStore {
    /// Open the catalog. Deployment gives this store only to trusted callers.
    pub fn open(path: &Path) -> Result<Self, SkillError> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS skill_revisions (
                 project TEXT NOT NULL, name TEXT NOT NULL, version INTEGER NOT NULL,
                 origin_card TEXT NOT NULL, procedure TEXT NOT NULL, trigger TEXT,
                 PRIMARY KEY (project, name, version)
             );
             CREATE TABLE IF NOT EXISTS skill_heads (
                 project TEXT NOT NULL, name TEXT NOT NULL, version INTEGER NOT NULL,
                 enabled INTEGER NOT NULL, PRIMARY KEY (project, name)
             );
             CREATE TABLE IF NOT EXISTS skill_uses (
                 project TEXT NOT NULL, name TEXT NOT NULL, version INTEGER NOT NULL,
                 card_id TEXT NOT NULL, run_id TEXT NOT NULL,
                 UNIQUE (project, name, version, card_id, run_id)
             );",
        )?;
        Ok(Self { db })
    }

    /// Add an immutable revision to the origin card's project. The newest
    /// revision is selected unless an operator has disabled the skill.
    pub fn publish(
        &self,
        board: &Board,
        origin_card: &str,
        name: &str,
        procedure: &str,
        trigger: Option<&str>,
    ) -> Result<SkillRevision, SkillError> {
        if name.trim().is_empty()
            || procedure.trim().is_empty()
            || trigger.is_some_and(|text| text.trim().is_empty())
        {
            return Err(SkillError::Invalid);
        }
        let project = board.inspect(origin_card)?.project_id;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let version = tx.query_row(
            "SELECT coalesce(max(version), 0) + 1 FROM skill_revisions
             WHERE project = ?1 AND name = ?2",
            params![project, name],
            |row| row.get::<_, u32>(0),
        )?;
        let revision = tx.query_row(
            "INSERT INTO skill_revisions (project, name, version, origin_card, procedure, trigger)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING *",
            params![project, name, version, origin_card, procedure, trigger],
            revision,
        )?;
        tx.execute(
            "INSERT INTO skill_heads (project, name, version, enabled) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT (project, name) DO UPDATE SET version = excluded.version",
            params![project, name, version],
        )?;
        tx.commit()?;
        Ok(revision)
    }

    /// Load enabled procedures by explicit name or literal trigger in the
    /// goal. Log the selected revisions atomically before returning them.
    pub fn activate(
        &self,
        board: &Board,
        card: &str,
        run: &str,
        goal: &str,
        requested: &[&str],
    ) -> Result<Vec<SkillRevision>, SkillError> {
        let project = board.inspect(card)?.project_id;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let selected = {
            let mut stmt = tx.prepare(
                "SELECT s.* FROM skill_heads h JOIN skill_revisions s USING (project, name, version)
                 WHERE h.project = ?1 AND h.enabled = 1 ORDER BY h.name",
            )?;
            let rows = stmt.query_map([&project], revision)?;
            rows.collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|item| {
                    requested.contains(&item.name.as_str())
                        || item
                            .trigger
                            .as_ref()
                            .is_some_and(|text| goal.contains(text))
                })
                .collect::<Vec<_>>()
        };
        if requested
            .iter()
            .any(|name| !selected.iter().any(|item| item.name == *name))
        {
            return Err(SkillError::Unavailable);
        }
        for item in &selected {
            tx.execute(
                "INSERT INTO skill_uses (project, name, version, card_id, run_id)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
                params![project, item.name, item.version, card, run],
            )?;
        }
        tx.commit()?;
        Ok(selected)
    }

    /// Stop automatic and explicit use of a skill without removing history.
    pub fn disable(&self, board: &Board, card: &str, name: &str) -> Result<(), SkillError> {
        let project = board.inspect(card)?.project_id;
        let changed = self.db.execute(
            "UPDATE skill_heads SET enabled = 0 WHERE project = ?1 AND name = ?2",
            params![project, name],
        )?;
        if changed == 0 {
            return Err(SkillError::Unavailable);
        }
        Ok(())
    }

    /// Select and re-enable an existing revision in this project.
    pub fn rollback(
        &self,
        board: &Board,
        card: &str,
        name: &str,
        version: u32,
    ) -> Result<(), SkillError> {
        let project = board.inspect(card)?.project_id;
        let changed = self.db.execute(
            "UPDATE skill_heads SET enabled = 1, version = ?3
             WHERE project = ?1 AND name = ?2
             AND EXISTS (SELECT 1 FROM skill_revisions
                         WHERE project = ?1 AND name = ?2 AND version = ?3)",
            params![project, name, version],
        )?;
        if changed == 0 {
            return Err(SkillError::Unavailable);
        }
        Ok(())
    }

    /// List run provenance for a named skill in the card's project.
    pub fn consumptions(
        &self,
        board: &Board,
        card: &str,
        name: &str,
    ) -> Result<Vec<SkillUse>, SkillError> {
        let project = board.inspect(card)?.project_id;
        let mut stmt = self.db.prepare(
            "SELECT card_id, run_id, version FROM skill_uses
             WHERE project = ?1 AND name = ?2 ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![project, name], |row| {
            Ok(SkillUse {
                card_id: row.get(0)?,
                run_id: row.get(1)?,
                version: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
