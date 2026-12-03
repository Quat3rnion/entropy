use super::{board_io, Board, BoardError};
use crate::recipes::Snapshot;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

pub(super) fn initialize(conn: &Connection) -> Result<(), BoardError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS recipe_runs (
            card_id TEXT PRIMARY KEY, snapshot TEXT NOT NULL, limit_usd REAL,
            retry INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS recipe_progress (
            card_id TEXT NOT NULL, step TEXT NOT NULL, evidence TEXT NOT NULL,
            PRIMARY KEY(card_id, step)
         );",
    )
    .map_err(board_io)
}

pub(super) fn insert(conn: &Connection, card: &str, snapshot: &Snapshot) -> Result<(), BoardError> {
    let text = serde_json::to_string(snapshot).map_err(corrupt)?;
    conn.execute(
        "INSERT INTO recipe_runs (card_id, snapshot, limit_usd) VALUES (?1, ?2, ?3)",
        params![card, text, snapshot.limit_usd],
    )
    .map_err(board_io)?;
    Ok(())
}

impl Board {
    pub(crate) fn recipe_set_retry(&self, id: &str, pending: bool) -> Result<(), BoardError> {
        self.lock()?
            .execute(
                "UPDATE recipe_runs SET retry=?2 WHERE card_id=?1",
                params![id, pending],
            )
            .map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn recipe_retry(&self, id: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT retry FROM recipe_runs WHERE card_id=?1",
                [id],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    pub(crate) fn recipe_snapshot(&self, card: &str) -> Result<Snapshot, BoardError> {
        let text: String = self
            .lock()?
            .query_row(
                "SELECT snapshot FROM recipe_runs WHERE card_id=?1",
                [card],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        serde_json::from_str(&text).map_err(corrupt)
    }

    pub(crate) fn recipe_limit(&self, card: &str) -> Result<Option<f64>, BoardError> {
        Ok(self
            .lock()?
            .query_row(
                "SELECT limit_usd FROM recipe_runs WHERE card_id=?1",
                [card],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?
            .flatten())
    }

    pub(crate) fn recipe_progress(
        &self,
        card: &str,
    ) -> Result<std::collections::BTreeMap<String, Value>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT step, evidence FROM recipe_progress WHERE card_id=?1")
            .map_err(board_io)?;
        let rows = stmt
            .query_map([card], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(board_io)?;
        rows.map(|row| {
            let (key, text) = row.map_err(board_io)?;
            Ok((key, serde_json::from_str(&text).map_err(corrupt)?))
        })
        .collect()
    }

    pub(crate) fn recipe_step(&self, id: &str, step: &str) -> Result<Option<Value>, BoardError> {
        let text: Option<String> = self
            .lock()?
            .query_row(
                "SELECT evidence FROM recipe_progress WHERE card_id=?1 AND step=?2",
                params![id, step],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        text.map(|text| serde_json::from_str(&text).map_err(corrupt))
            .transpose()
    }

    pub(crate) fn recipe_record(
        &self,
        card: &str,
        attempt: &str,
        step: &str,
        evidence: &Value,
    ) -> Result<(), BoardError> {
        let updated = self
            .lock()?
            .execute(
                "INSERT INTO recipe_progress (card_id, step, evidence)
             SELECT ?1, ?3, ?4 WHERE EXISTS(
                 SELECT 1 FROM attempts JOIN cards ON cards.id = attempts.card_id
                 WHERE attempts.id=?2 AND cards.id=?1 AND cards.status='running'
                   AND json_extract(attempts.payload, '$.finished_at') IS NULL)
             ON CONFLICT(card_id, step) DO UPDATE SET evidence=excluded.evidence",
                params![card, attempt, step, evidence.to_string()],
            )
            .map_err(board_io)?;
        if updated != 1 {
            return Err(BoardError::Io(
                "Recipe worker no longer owns the attempt".into(),
            ));
        }
        Ok(())
    }
}

fn corrupt(error: serde_json::Error) -> BoardError {
    BoardError::Corrupt(error.to_string())
}
