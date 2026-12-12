use super::*;
use crate::spending::{CardLimit, ProjectLimit, SpendingBlock};
use std::collections::BTreeMap;

pub(super) fn initialize(conn: &Connection) -> Result<(), BoardError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS spending_projects (
             id TEXT PRIMARY KEY, config TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS spending_cards (
             id TEXT PRIMARY KEY, config TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS spending_grants (card_id TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS spending_warnings (
             subject TEXT NOT NULL, warning TEXT NOT NULL, PRIMARY KEY(subject, warning)
         );",
    )
    .map_err(board_io)
}

fn spending_config<T: serde::de::DeserializeOwned + Default>(
    conn: &Connection,
    sql: &str,
    id: &str,
) -> Result<T, BoardError> {
    let value: Option<String> = conn
        .query_row(sql, [id], |r| r.get(0))
        .optional()
        .map_err(board_io)?;
    value
        .map(|json| serde_json::from_str(&json).map_err(|e| BoardError::Corrupt(e.to_string())))
        .transpose()
        .map(|v| v.unwrap_or_default())
}

impl Board {
    pub(crate) fn project_spending(&self, id: &str) -> Result<ProjectLimit, BoardError> {
        spending_config(
            &*self.lock()?,
            "SELECT config FROM spending_projects WHERE id=?1",
            id,
        )
    }

    pub(crate) fn card_spending(&self, id: &str) -> Result<CardLimit, BoardError> {
        spending_config(
            &*self.lock()?,
            "SELECT config FROM spending_cards WHERE id=?1",
            id,
        )
    }

    pub(crate) fn save_project_spending(
        &self,
        id: &str,
        config: &ProjectLimit,
    ) -> Result<(), BoardError> {
        self.lock()?.execute(
            "INSERT INTO spending_projects VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET config=excluded.config",
            params![id, serde_json::to_string(config).map_err(|e| BoardError::Corrupt(e.to_string()))?],
        ).map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn save_card_spending(
        &self,
        id: &str,
        config: &CardLimit,
    ) -> Result<(), BoardError> {
        self.lock()?.execute(
            "INSERT INTO spending_cards VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET config=excluded.config",
            params![id, serde_json::to_string(config).map_err(|e| BoardError::Corrupt(e.to_string()))?],
        ).map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn spending_parents(
        &self,
        project: &str,
    ) -> Result<BTreeMap<String, String>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT l.card_id, l.parent_id FROM delegated_card_links l JOIN cards c ON c.id=l.card_id
             JOIN cards p ON p.id=l.parent_id AND p.project_id=c.project_id WHERE c.project_id=?1",
        ).map_err(board_io)?;
        let rows = stmt
            .query_map([project], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(board_io)?;
        rows.collect::<Result<_, _>>().map_err(board_io)
    }

    fn spending_block_in(conn: &Connection, id: &str) -> Result<Option<String>, BoardError> {
        conn.query_row(
            "SELECT reason FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.status='blocked' AND card_id=?1 AND active
               AND kind IN ('spending_limit', 'spending_limit_with_edits')",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(board_io)
    }

    pub(super) fn reject_spending_unblock(conn: &Connection, id: &str) -> Result<(), BoardError> {
        if Self::spending_block_in(conn, id)?.is_some() {
            return Err(BoardError::PlanConflict(
                "Change the spending limit or use Resume once.".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn spending_block(&self, id: &str) -> Result<Option<String>, BoardError> {
        Self::spending_block_in(&*self.lock()?, id)
    }

    pub(crate) fn project_spending_blocks(
        &self,
        project: &str,
    ) -> Result<BTreeMap<String, SpendingBlock>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT card_id, reason, kind='spending_limit_with_edits'
             FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.project_id=?1 AND cards.status='blocked' AND active
               AND kind IN ('spending_limit', 'spending_limit_with_edits')",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([project], |r| {
                Ok((
                    r.get(0)?,
                    SpendingBlock {
                        reason: r.get(1)?,
                        unsaved_child_edits: r.get(2)?,
                    },
                ))
            })
            .map_err(board_io)?;
        rows.collect::<Result<_, _>>().map_err(board_io)
    }

    pub(crate) fn release_for_spending(
        &self,
        attempt: &str,
        reason: &str,
        edits_at_risk: bool,
    ) -> Result<bool, BoardError> {
        let kind = if edits_at_risk {
            BlockKind::SpendingLimitWithEdits
        } else {
            BlockKind::SpendingLimit
        };
        self.release_attempt_with_block(attempt, Some((kind, reason)))
    }

    pub(crate) fn release_for_spending_with_checkout(
        &self,
        attempt: &str,
        reason: &str,
        checkout: Option<&crate::delegation::PausedCheckout>,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_checkout(
            attempt,
            Some((BlockKind::SpendingLimit, reason)),
            checkout,
            false,
        )
    }

    pub(crate) fn resume_spending(&self, id: &str, once: bool) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if Self::spending_block_in(&tx, id)?.is_none() {
            return Ok(false);
        }
        if once {
            let block = Self::spending_block_in(&tx, id)?;
            if block.is_some_and(|reason| reason.starts_with("Recipe budget ")) {
                return Err(BoardError::Io("A pinned recipe budget cannot be bypassed. Create a new recipe version to change it.".into()));
            }
            tx.execute("INSERT OR IGNORE INTO spending_grants VALUES (?1)", [id])
                .map_err(board_io)?;
        }
        let mut card = Self::card_in(&tx, id)?;
        Self::unblock_in(&tx, &mut card, None, "spend.resumed")?;
        best_of::resume_in(&tx, &mut card)?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(crate) fn take_spending_grant(&self, id: &str) -> Result<bool, BoardError> {
        self.lock()?
            .execute("DELETE FROM spending_grants WHERE card_id=?1", [id])
            .map(|n| n != 0)
            .map_err(board_io)
    }

    /// Non-consuming peek: whether a one-request grant is stored for a card.
    /// Preflight admission checks this without consuming; the request
    /// admission consumes with `take_spending_grant`.
    pub(crate) fn spending_grant(&self, id: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM spending_grants WHERE card_id=?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    pub(crate) fn spending_warning(
        &self,
        project: &str,
        card: Option<&str>,
        key: &str,
        detail: &str,
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(board_io)?;
        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO spending_warnings VALUES (?1, ?2)",
                params![card.unwrap_or(project), key],
            )
            .map_err(board_io)?
            != 0;
        if inserted {
            if let Some(card) = card {
                Self::event(&tx, card, "spend.warning", detail)?;
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(inserted)
    }
}
