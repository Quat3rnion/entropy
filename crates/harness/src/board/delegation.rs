use super::{board_io, publication, Block, BlockKind, Board, BoardError, Card, CardStatus};
use crate::delegation::{AssignmentRecord, ChildCard, Deliverable, PausedCheckout};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

const WAIT_REASON: &str = "Waiting for child card deliverables";

#[cfg(test)]
#[test]
fn premature_close_keeps_a_delegated_child_runnable_and_its_parent_assemblable() {
    let board = Board::open_in_memory().unwrap();
    let project = board.create_project("Parent assembly").unwrap();
    let parent = board
        .create_card(&project.id, "Parent", "", 0, &[])
        .unwrap();
    let spec = crate::delegation::AssignmentSpec {
        title: "Child".into(),
        goal: "Do the work".into(),
        deliverable: "Result".into(),
        owner: "worker".into(),
        files: vec![],
        tool_allow: None,
        budget: None,
    };
    let ids = board
        .delegate_batch(
            "fixture",
            &parent.id,
            vec![AssignmentRecord {
                parent_id: parent.id.clone(),
                spec,
                tools: vec![],
                ceilings: vec![],
                budget: Default::default(),
            }],
            false,
        )
        .unwrap();
    let child = board.card(&ids[0]).unwrap();
    let hints = board.card_moves(&child).unwrap();
    assert!(!hints.allowed_moves.contains(&CardStatus::Canceled));
    assert!(!hints.allowed_moves.contains(&CardStatus::Archived));
    for error in [board.cancel(&child.id), board.archive(&child.id)] {
        let error = error.unwrap_err().to_string();
        assert!(
            error.contains(&parent.id) && error.contains("deliverable"),
            "{error}"
        );
    }
    assert_eq!(
        board.pending_children(&parent.id).unwrap(),
        [child.id.clone()]
    );
    board.ready(&child.id).unwrap();
    board.mark_running(&child.id).unwrap();
    record_deliverable(
        &*board.lock().unwrap(),
        &child.id,
        &Deliverable {
            summary: "Finished".into(),
            deltas: vec![],
        },
    )
    .unwrap();
    board.request_review(&child.id).unwrap();
    assert!(board.pending_children(&parent.id).unwrap().is_empty());
    assert_eq!(board.ready_for_assembly().unwrap(), [parent.id.clone()]);
    assert!(board.activate_assembly(&parent.id).unwrap());
    assert_eq!(board.card(&parent.id).unwrap().status, CardStatus::Ready);
}

pub(super) fn initialize(db: &Connection) -> Result<(), BoardError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS delegated_assignments (
             card_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL, payload TEXT NOT NULL, result TEXT
         );
         CREATE INDEX IF NOT EXISTS delegated_assignments_parent ON delegated_assignments(parent_id);
         CREATE TABLE IF NOT EXISTS delegated_claims (
             project TEXT NOT NULL, path TEXT NOT NULL, card_id TEXT NOT NULL,
             PRIMARY KEY(project, path, card_id)
         );
         CREATE TABLE IF NOT EXISTS delegated_batches (key TEXT PRIMARY KEY, children TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS delegated_parents (card_id TEXT PRIMARY KEY, run_ready INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS delegated_paused_checkouts (
             card_id TEXT PRIMARY KEY, snapshot TEXT NOT NULL
         );
        ",
    )
    .map_err(board_io)
}

fn encode<T: serde::Serialize>(value: &T) -> Result<String, BoardError> {
    serde_json::to_string(value).map_err(|e| BoardError::Corrupt(e.to_string()))
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, BoardError> {
    serde_json::from_str(value).map_err(|e| BoardError::Corrupt(e.to_string()))
}

pub(super) fn record_deliverable(
    db: &Connection,
    child: &str,
    result: &Deliverable,
) -> Result<(), BoardError> {
    if db
        .execute(
            "UPDATE delegated_assignments SET result=?2 WHERE card_id=?1",
            params![child, encode(result)?],
        )
        .map_err(board_io)?
        != 1
    {
        return Err(BoardError::NotFound(child.into()));
    }
    db.execute(
        "DELETE FROM delegated_paused_checkouts WHERE card_id=?1",
        [child],
    )
    .map_err(board_io)?;
    Ok(())
}

pub(super) fn require_early_close_allowed(db: &Connection, card: &Card) -> Result<(), BoardError> {
    let parent: Option<String> = db
        .query_row(
            "SELECT parent_id FROM delegated_assignments WHERE card_id=?1",
            [&card.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)?;
    if let Some(parent) = parent {
        return Err(BoardError::PlanConflict(format!(
            "Cannot close this delegated child in an early phase. The parent needs a deliverable from a finished child. Open parent card {parent} to manage the delegation."
        )));
    }
    super::agent_writes::require_idle(db, card)
}

pub(super) fn save_paused_checkout(
    db: &Connection,
    child: &str,
    checkout: &PausedCheckout,
) -> Result<(), BoardError> {
    db.execute(
        "INSERT INTO delegated_paused_checkouts VALUES (?1,?2)
         ON CONFLICT(card_id) DO UPDATE SET snapshot=excluded.snapshot",
        params![child, encode(checkout)?],
    )
    .map_err(board_io)?;
    Ok(())
}

fn can_split(status: CardStatus) -> bool {
    matches!(
        status,
        CardStatus::Draft
            | CardStatus::Triage
            | CardStatus::Todo
            | CardStatus::Ready
            | CardStatus::Running
            | CardStatus::Blocked
    )
}

fn rows(db: &Connection, parent: &str) -> Result<Vec<ChildCard>, BoardError> {
    let mut stmt = db
        .prepare(
            "SELECT c.payload, a.payload, a.result
         FROM delegated_assignments a JOIN cards c ON c.id=a.card_id
         WHERE a.parent_id=?1 ORDER BY c.rowid",
        )
        .map_err(board_io)?;
    let raw = stmt
        .query_map([parent], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(board_io)?;
    raw.map(|row| {
        let (card, assignment, result) = row.map_err(board_io)?;
        Ok(ChildCard {
            card: decode(&card)?,
            assignment: decode(&assignment)?,
            result: result.as_deref().map(decode).transpose()?,
        })
    })
    .collect()
}

fn received(row: &ChildCard) -> bool {
    matches!(
        row.card.status,
        CardStatus::Review | CardStatus::Done | CardStatus::Archived
    ) && row.result.is_some()
}

fn rest_parent(db: &Connection, card: &mut Card) -> Result<(), BoardError> {
    db.execute(
        "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
         VALUES (?1, 'waiting_on_children', ?2, 1, ?3, ?4, 1)
         ON CONFLICT(card_id, kind, reason) DO UPDATE SET created_at=excluded.created_at, active=1",
        params![
            card.id,
            WAIT_REASON,
            card.status.as_str(),
            Utc::now().to_rfc3339()
        ],
    )
    .map_err(board_io)?;
    let block = Block {
        card_id: card.id.clone(),
        kind: BlockKind::WaitingOnChildren,
        reason: WAIT_REASON.into(),
        count: 1,
        source_phase: card.status,
        created_at: Utc::now(),
    };
    Board::move_card(
        db,
        card,
        CardStatus::Blocked,
        "card.blocked",
        &encode(&block)?,
    )
}

impl Board {
    pub(crate) fn delegate_batch(
        &self,
        key: &str,
        parent_id: &str,
        specs: Vec<AssignmentRecord>,
        from_running_parent: bool,
    ) -> Result<Vec<String>, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if let Some(existing) = batch(&tx, key)? {
            return Ok(existing);
        }
        let mut parent = Self::card_in(&tx, parent_id)?;
        super::best_of::require_idle(&tx, parent_id)?;
        publication::require_idle(&tx, parent_id)?;
        let assembling = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM delegated_parents WHERE card_id=?1 AND run_ready=1)",
                [parent_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?;
        if !can_split(parent.status)
            || crate::delegation::is_delegated(&parent)
            || super::auto_triage::is_tracker(&tx, parent_id)?
            || (parent.status == CardStatus::Running && !from_running_parent)
            || assembling
        {
            return Err(BoardError::ReviewConflict(
                "This card cannot be split.".into(),
            ));
        }
        if parent.status == CardStatus::Blocked && !waiting(&tx, parent_id)? {
            return Err(BoardError::ReviewConflict(
                "Resolve the active block before splitting this card.".into(),
            ));
        }
        let mut ids = Vec::new();
        for assignment in specs {
            let card: Card = assignment.make_card(&parent);
            for path in &assignment.spec.files {
                let busy: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM delegated_claims f
                     JOIN delegated_assignments a ON a.card_id=f.card_id
                     JOIN cards p ON p.id=a.parent_id
                     WHERE f.project=?1 AND f.path=?2
                     AND p.status NOT IN ('review','done','archived','canceled'))",
                        params![card.project_id, path],
                        |row| row.get(0),
                    )
                    .map_err(board_io)?;
                if busy {
                    return Err(BoardError::ReviewConflict(format!(
                        "File already claimed by a child card: {path}"
                    )));
                }
                tx.execute(
                    "INSERT INTO delegated_claims VALUES (?1,?2,?3)",
                    params![card.project_id, path, card.id],
                )
                .map_err(board_io)?;
            }
            tx.execute(
                "INSERT INTO cards (id,project_id,status,priority,created_at,payload) VALUES (?1,?2,?3,?4,?5,?6)",
                params![card.id, card.project_id, card.status.as_str(), card.priority, card.created_at.to_rfc3339(), encode(&card)?],
            ).map_err(board_io)?;
            tx.execute(
                "INSERT INTO delegated_assignments VALUES (?1,?2,?3,NULL)",
                params![card.id, parent_id, encode(&assignment)?],
            )
            .map_err(board_io)?;
            tx.execute(
                "INSERT INTO delegated_card_links VALUES (?1,?2,?3)",
                params![card.id, parent_id, assignment.spec.owner],
            )
            .map_err(board_io)?;
            Self::event(&tx, &card.id, "card.created", &card.title)?;
            Self::event(&tx, &card.id, "card.delegated", parent_id)?;
            ids.push(card.id);
        }
        if !matches!(parent.status, CardStatus::Running | CardStatus::Blocked) {
            rest_parent(&tx, &mut parent)?;
        }
        tx.execute(
            "INSERT INTO delegated_batches VALUES (?1,?2)",
            params![key, encode(&ids)?],
        )
        .map_err(board_io)?;
        tx.commit().map_err(board_io)?;
        Ok(ids)
    }

    pub(crate) fn delegation_batch(&self, key: &str) -> Result<Option<Vec<String>>, BoardError> {
        batch(&*self.lock()?, key)
    }

    pub(crate) fn assigned_children(&self, parent: &str) -> Result<Vec<ChildCard>, BoardError> {
        let db = self.lock()?;
        Self::card_in(&db, parent)?;
        rows(&db, parent)
    }

    #[cfg(test)]
    pub(crate) fn pending_children(&self, parent: &str) -> Result<Vec<String>, BoardError> {
        Self::pending_children_in(&*self.lock()?, parent)
    }

    pub(crate) fn has_assignments(&self, parent: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM delegated_assignments WHERE parent_id=?1)",
                [parent],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    pub(crate) fn pending_children_in(
        db: &Connection,
        parent: &str,
    ) -> Result<Vec<String>, BoardError> {
        let mut stmt = db.prepare(
            "SELECT c.id FROM delegated_assignments a JOIN cards c ON c.id=a.card_id
             WHERE a.parent_id=?1 AND (a.result IS NULL OR c.status NOT IN ('review','done','archived'))
             ORDER BY c.rowid",
        ).map_err(board_io)?;
        let ids = stmt
            .query_map([parent], |row| row.get(0))
            .map_err(board_io)?;
        ids.collect::<Result<Vec<_>, _>>().map_err(board_io)
    }

    pub(crate) fn child_assignment(
        &self,
        card: &str,
    ) -> Result<Option<AssignmentRecord>, BoardError> {
        let data: Option<String> = self
            .lock()?
            .query_row(
                "SELECT payload FROM delegated_assignments WHERE card_id=?1",
                [card],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        data.as_deref().map(decode).transpose()
    }

    pub(crate) fn has_nonterminal_child_owner(&self, name: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM delegated_assignments a JOIN cards c ON c.id=a.card_id
                 WHERE c.status NOT IN ('done', 'canceled', 'archived')
                   AND json_extract(a.payload, '$.spec.owner') = ?1)",
                [name],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    pub(crate) fn paused_child_checkout(
        &self,
        card: &str,
    ) -> Result<Option<PausedCheckout>, BoardError> {
        let data: Option<String> = self
            .lock()?
            .query_row(
                "SELECT snapshot FROM delegated_paused_checkouts WHERE card_id=?1",
                [card],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        data.as_deref().map(decode).transpose()
    }

    pub(crate) fn park_for_children(&self, attempt: &str) -> Result<bool, BoardError> {
        self.release_attempt_with_block(attempt, Some((BlockKind::WaitingOnChildren, WAIT_REASON)))
    }

    pub(crate) fn activate_assembly(&self, parent: &str) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, parent)?;
        let children = rows(&tx, parent)?;
        if children.is_empty() || !children.iter().all(received) {
            return Ok(false);
        }
        if waiting(&tx, parent)? {
            Self::unblock_in(&tx, &mut card, None, "card.children_ready")?;
            tx.execute(
                "INSERT INTO delegated_parents VALUES (?1,1) ON CONFLICT(card_id) DO UPDATE SET run_ready=1",
                [parent],
            ).map_err(board_io)?;
        }
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(crate) fn ready_for_assembly(&self) -> Result<Vec<String>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare(
                "SELECT c.id FROM cards c
             WHERE (c.status='blocked' AND EXISTS (SELECT 1 FROM blocks b
                    WHERE b.card_id=c.id AND b.kind='waiting_on_children' AND b.active))
                OR (c.status='ready' AND EXISTS (SELECT 1 FROM delegated_parents p
                    WHERE p.card_id=c.id AND p.run_ready=1))",
            )
            .map_err(board_io)?;
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(board_io)?;
        ids.filter_map(|id| match id {
            Ok(id) => match rows(&db, &id) {
                Ok(rows) if !rows.is_empty() && rows.iter().all(received) => Some(Ok(id)),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            },
            Err(e) => Some(Err(board_io(e))),
        })
        .collect()
    }
}

fn batch(db: &Connection, key: &str) -> Result<Option<Vec<String>>, BoardError> {
    let row: Option<String> = db
        .query_row(
            "SELECT children FROM delegated_batches WHERE key=?1",
            [key],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)?;
    row.as_deref().map(decode).transpose()
}

fn waiting(db: &Connection, parent: &str) -> Result<bool, BoardError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM blocks b JOIN cards c ON c.id=b.card_id
         WHERE c.id=?1 AND c.status='blocked' AND b.kind='waiting_on_children' AND b.active)",
        [parent],
        |row| row.get(0),
    )
    .map_err(board_io)
}
