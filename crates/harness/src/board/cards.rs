use super::*;

impl Board {
    pub(super) fn event_static(
        conn: &Connection,
        card_id: &str,
        kind: &str,
        detail: &str,
    ) -> Result<(), String> {
        conn.execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![Utc::now().to_rfc3339(), card_id, kind, detail],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Create a Draft card. Dependencies are validated for cycles at creation.
    pub fn create_card(
        &self,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
        dependencies: &[&str],
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            None,
            None,
            project_id,
            title,
            body,
            priority,
            dependencies,
            CardStatus::Draft,
        )
    }

    pub fn create_triage_card(
        &self,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            None,
            None,
            project_id,
            title,
            body,
            priority,
            &[],
            CardStatus::Triage,
        )
    }

    /// Same Draft creation path as operator cards, with a durable effect ID.
    pub(crate) fn create_goal_card(
        &self,
        id: &str,
        project_id: &str,
        title: &str,
        body: &str,
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            Some(id),
            None,
            project_id,
            title,
            body,
            0,
            &[],
            CardStatus::Draft,
        )
    }

    pub(crate) fn create_recipe_card(
        &self,
        id: Option<&str>,
        project: &str,
        snapshot: &crate::recipes::Snapshot,
        description: &str,
    ) -> Result<Card, BoardError> {
        self.create_card_in_phase(
            id,
            Some(snapshot),
            project,
            &format!("Recipe: {}", snapshot.pin.name),
            description,
            0,
            &[],
            CardStatus::Draft,
        )
    }

    /// A typed host runbook has its own operator gates. Its controller
    /// worker projects evidence and phase onto the recipe card.
    pub(crate) fn runbook_phase(
        &self,
        id: &str,
        status: CardStatus,
        detail: &str,
    ) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if card.recipe.is_none()
            || matches!(
                card.status,
                CardStatus::Done | CardStatus::Archived | CardStatus::Canceled
            )
        {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: status,
            });
        }
        Self::move_card(&tx, &mut card, status, "runbook.phase", detail)?;
        tx.commit().map_err(board_io)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_card_in_phase(
        &self,
        id: Option<&str>,
        recipe: Option<&crate::recipes::Snapshot>,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
        dependencies: &[&str],
        status: CardStatus,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let card = Self::insert_card_in(
            &tx,
            id,
            recipe,
            project_id,
            title,
            body,
            priority,
            dependencies,
            status,
            title,
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_card_in(
        conn: &Connection,
        id: Option<&str>,
        recipe: Option<&crate::recipes::Snapshot>,
        project_id: &str,
        title: &str,
        body: &str,
        priority: i32,
        dependencies: &[&str],
        status: CardStatus,
        detail: &str,
    ) -> Result<Card, BoardError> {
        let exists = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                [project_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(board_io)?;
        if !exists {
            return Err(BoardError::NotFound(project_id.into()));
        }
        if let Some(id) = id {
            match Self::card_in(conn, id) {
                Ok(card)
                    if card.project_id == project_id
                        && card.recipe.as_ref() == recipe.map(|r| &r.pin) =>
                {
                    return Ok(card)
                }
                Err(BoardError::NotFound(_)) => {}
                Ok(_) => {
                    return Err(BoardError::Corrupt(
                        "Goal card ID belongs to another project.".into(),
                    ))
                }
                Err(err) => return Err(err),
            }
        }
        // Every dependency must be an existing card of this project: a missing
        // parent would keep the new card permanently unready with no way to
        // release it. The check runs before the insert, so a refusal leaves no
        // card and no events behind.
        for dep in dependencies {
            let exists = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM cards WHERE id = ?1 AND project_id = ?2)",
                    params![dep, project_id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(board_io)?;
            if !exists {
                return Err(BoardError::NotFound(dep.to_string()));
            }
        }
        let card = Card {
            id: id
                .map(str::to_owned)
                .unwrap_or_else(|| format!("card-{}", Uuid::new_v4())),
            project_id: project_id.to_string(),
            owner_profile: crate::profiles::general_id(),
            title: title.to_string(),
            body: body.to_string(),
            status,
            priority,
            dependencies: dependencies.iter().map(|s| s.to_string()).collect(),
            created_at: Utc::now(),
            plan: None,
            recipe: recipe.map(|r| r.pin.clone()),
        };
        let payload =
            serde_json::to_string(&card).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        conn.execute(
            "INSERT INTO cards (id, project_id, status, priority, created_at, payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                card.id,
                card.project_id,
                card.status.as_str(),
                card.priority,
                card.created_at.to_rfc3339(),
                payload
            ],
        )
        .map_err(|e| BoardError::Io(format!("insert card: {e}")))?;
        if let Some(snapshot) = recipe {
            recipe_runs::insert(conn, &card.id, snapshot)?;
        }
        for dep in dependencies {
            conn.execute(
                "INSERT INTO deps (card_id, dep_id) VALUES (?1, ?2)",
                params![card.id, dep],
            )
            .map_err(|e| BoardError::Io(format!("insert dep: {e}")))?;
        }
        Self::event(conn, &card.id, "card.created", detail)?;
        Ok(card)
    }

    pub fn specify_card(
        &self,
        id: &str,
        goal: &str,
        approach: &str,
        acceptance: &str,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if !card.status.can_specify() {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Todo,
            });
        }
        if auto_triage::is_tracker(&tx, id)? {
            return Err(BoardError::PlanConflict(
                "This card already tracks an automatic triage split.".into(),
            ));
        }
        tx.execute(
            "INSERT INTO card_specs (card_id, goal, approach, acceptance) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(card_id) DO UPDATE SET
                 goal=excluded.goal, approach=excluded.approach, acceptance=excluded.acceptance",
            params![id, goal, approach, acceptance],
        )
        .map_err(board_io)?;
        Self::move_card(&tx, &mut card, CardStatus::Todo, "card.specified", goal)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub(super) fn move_card(
        conn: &Connection,
        card: &mut Card,
        to: CardStatus,
        kind: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        if matches!(card.status, CardStatus::Triage | CardStatus::Done)
            && !matches!(
                to,
                CardStatus::Triage | CardStatus::Done | CardStatus::Canceled | CardStatus::Archived
            )
            && auto_triage::is_tracker(conn, &card.id)?
        {
            return Err(BoardError::PlanConflict(
                "A split tracker cannot move into a worker phase.".into(),
            ));
        }
        card.status = to;
        Self::save(conn, card)?;
        Self::event(conn, &card.id, kind, detail)
    }

    pub(super) fn has_open_parent(conn: &Connection, card_id: &str) -> Result<bool, BoardError> {
        conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM deps LEFT JOIN cards AS parent ON parent.id = deps.dep_id
                 WHERE deps.card_id = ?1
                   AND (parent.status IS NULL OR parent.status NOT IN ('done', 'archived'))
             )",
            params![card_id],
            |row| row.get(0),
        )
        .map_err(board_io)
    }

    pub(super) fn promote_if_clear(conn: &Connection, card: &mut Card) -> Result<bool, BoardError> {
        if card.status != CardStatus::Todo
            || Self::has_open_parent(conn, &card.id)?
            || review::held_for_manual_rework(conn, &card.id)?
        {
            return Ok(false);
        }
        if Self::clear_active_block(conn, &card.id)? {
            Self::event(conn, &card.id, "card.unblocked", "dependency cleared")?;
        }
        Self::move_card(conn, card, CardStatus::Ready, "card.promoted", "ready")?;
        Ok(true)
    }

    pub fn promote_ready(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        auto_triage::settle_trackers_in(&tx, project_id)?;
        let ids = {
            let mut stmt = tx
                .prepare(
                    "SELECT id FROM cards WHERE project_id = ?1 AND status = 'todo'
                 ORDER BY priority DESC, created_at ASC, id",
                )
                .map_err(board_io)?;
            let rows = stmt
                .query_map(params![project_id], |row| row.get::<_, String>(0))
                .map_err(board_io)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(board_io)?
        };
        let mut promoted = Vec::new();
        for id in ids {
            let mut card = Self::card_in(&tx, &id)?;
            if Self::promote_if_clear(&tx, &mut card)? {
                promoted.push(card);
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(promoted)
    }

    pub(super) fn card_in(conn: &Connection, id: &str) -> Result<Card, BoardError> {
        let payload: String = conn
            .query_row(
                "SELECT payload FROM cards WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|_| BoardError::NotFound(id.to_string()))?;
        serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))
    }

    pub fn card(&self, id: &str) -> Result<Card, BoardError> {
        let conn = self.lock()?;
        Self::card_in(&conn, id)
    }

    pub(crate) fn card_moves(&self, card: &Card) -> Result<CardMoves, BoardError> {
        let conn = self.lock()?;
        let blocked_todo = card.status == CardStatus::Todo
            && Self::active_block_source(&conn, &card.id)?.is_some();
        let mut moves = CardMoves::for_card(card.status, blocked_todo);
        if matches!(
            card.status,
            CardStatus::Draft | CardStatus::Triage | CardStatus::Todo
        ) && Self::require_early_close_allowed(&conn, card).is_err()
        {
            moves.allowed_moves = if card.status == CardStatus::Draft {
                &[CardStatus::Ready]
            } else {
                &[]
            };
            moves
                .allowed_actions
                .retain(|&action| !matches!(action, "cancel" | "archive"));
        }
        if card.status == CardStatus::Triage && auto_triage::is_tracker(&conn, &card.id)? {
            moves.allowed_actions.retain(|action| *action != "specify");
        }
        Ok(moves)
    }

    pub(crate) fn set_owner_profile(&self, id: &str, profile: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let delegated: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM delegated_assignments WHERE card_id=?1 OR parent_id=?1)",
            [id], |row| row.get(0),
        ).map_err(board_io)?;
        Self::reject_queued_model(&tx, id)?;
        if !matches!(
            card.status,
            CardStatus::Draft
                | CardStatus::Triage
                | CardStatus::Todo
                | CardStatus::Blocked
                | CardStatus::Ready
        ) || card.recipe.is_some()
            || delegated
        {
            return Err(BoardError::Io(
                "Only an idle, standalone card can change its owner profile.".into(),
            ));
        }
        card.owner_profile = profile.into();
        Self::save(&tx, &card)?;
        Self::event(&tx, id, "card.owner_profile", profile)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    /// Inspect a card. This records an event but reserves no attempt and
    /// changes no status: viewing must never start work.
    pub fn inspect(&self, id: &str) -> Result<Card, BoardError> {
        let conn = self.lock()?;
        let card = Self::card_in(&conn, id)?;
        Self::event(&conn, id, "card.inspected", card.status.as_str())?;
        Ok(card)
    }

    pub(super) fn transition(
        &self,
        id: &str,
        to: CardStatus,
        kind: &str,
    ) -> Result<Card, BoardError> {
        self.transition_checked(id, to, kind, false)
    }

    pub(super) fn transition_checked(
        &self,
        id: &str,
        to: CardStatus,
        kind: &str,
        require_idle: bool,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        Self::transition_in(&tx, &mut card, to, kind, require_idle, None)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub(super) fn require_early_close_allowed(
        conn: &Connection,
        card: &Card,
    ) -> Result<(), BoardError> {
        auto_triage::require_early_close_allowed(conn, card)?;
        delegation::require_early_close_allowed(conn, card)
    }

    pub(super) fn transition_in(
        conn: &Connection,
        card: &mut Card,
        to: CardStatus,
        kind: &str,
        require_idle: bool,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let id = card.id.clone();
        let id = id.as_str();
        best_of::require_idle(conn, id)?;
        if require_idle && card.status == CardStatus::Running {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to,
            });
        }
        if require_idle && card.status == to {
            return Ok(());
        }
        // A blocked Todo can retain an attempt. The early-close transitions
        // must not close a card while its worker still owns that attempt.
        if matches!(
            card.status,
            CardStatus::Draft | CardStatus::Triage | CardStatus::Todo
        ) && matches!(to, CardStatus::Canceled | CardStatus::Archived)
        {
            Self::require_early_close_allowed(conn, card)?;
        }
        publication::require_idle(conn, id)?;
        let manual_rework = card.status == CardStatus::Todo
            && to == CardStatus::Ready
            && review::held_for_manual_rework(conn, id)?
            && !Self::has_open_parent(conn, id)?;
        let allowed = manual_rework || card.status.move_targets().contains(&to);
        if !allowed {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to,
            });
        }
        if to == CardStatus::Ready {
            Self::release_hold_in(conn, id)?;
        }
        let source = if card.status == CardStatus::Blocked && to == CardStatus::Ready {
            Self::reject_spending_unblock(conn, id)?;
            let source = Self::active_block_source(conn, id)?;
            Self::reject_queued_model(conn, id)?;
            source
        } else {
            None
        };
        if let Some(source) = source {
            if actor.is_some() && Self::unblocked_target(conn, id, Some(&source))? != to {
                return Err(BoardError::Io(
                    "This card cannot move to ready while its review or dependency blocks it."
                        .into(),
                ));
            }
            Self::unblock_in(conn, card, Some(&source), kind)?;
        } else {
            Self::move_card(conn, card, to, kind, to.as_str())?;
        }
        if let Some(actor) = actor {
            Self::event(
                conn,
                id,
                "board.agent_move",
                &actor.detail(&format!("Moved to {}", card.status.as_str())),
            )?;
        }
        if manual_rework {
            conn.execute("DELETE FROM review_manual_queue WHERE card_id = ?1", [id])
                .map_err(board_io)?;
        }
        if matches!(to, CardStatus::Archived | CardStatus::Canceled) {
            Self::clear_active_block(conn, id)?;
        }
        if to == CardStatus::Archived {
            Self::release_children_in(conn, id, actor)?;
        }
        Ok(())
    }

    pub fn ready(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Ready, "card.ready")
    }

    /// A schedule may admit a Draft but cannot clear a hold. Check the
    /// current phase in the write transaction so a concurrent block wins.
    pub(crate) fn ready_scheduled_card(
        &self,
        id: &str,
    ) -> Result<(), crate::card_run_lifecycle::AdmissionRefusal> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let hold = tx
            .query_row(
                "SELECT kind, reason FROM blocks WHERE card_id = ?1 AND active
                 ORDER BY created_at DESC LIMIT 1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(board_io)?;
        if let Some((kind, reason)) = hold {
            return Err(
                if matches!(
                    kind.as_str(),
                    "waiting_on_model"
                        | "waiting_on_children"
                        | "waiting_on_forge"
                        | "spending_limit"
                        | "spending_limit_with_edits"
                ) {
                    crate::card_run_lifecycle::AdmissionRefusal::waiting(reason)
                } else {
                    crate::card_run_lifecycle::AdmissionRefusal::permanent(reason)
                },
            );
        }
        match card.status {
            CardStatus::Ready => {}
            CardStatus::Draft => {
                Self::transition_in(&tx, &mut card, CardStatus::Ready, "card.ready", true, None)?;
            }
            CardStatus::Running => {
                return Err(crate::card_run_lifecycle::AdmissionRefusal::waiting(
                    "already running",
                ));
            }
            status => {
                return Err(crate::card_run_lifecycle::AdmissionRefusal::permanent(
                    format!("card is not ready: {status:?}"),
                ));
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(())
    }

    /// Return a queued Draft card to Draft after a temporary admission refusal.
    pub(crate) fn revert_scheduled_draft(&self, id: &str) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let has_open_attempt = tx
            .prepare("SELECT 1 FROM attempts WHERE card_id = ?1 AND status = 'reserved' LIMIT 1")
            .and_then(|mut stmt| stmt.exists([id]))
            .map_err(board_io)?;
        if card.status != CardStatus::Ready
            || has_open_attempt
            || Self::active_block_source(&tx, id)?.is_some()
            || Self::auto_dispatch_held_in(&tx, id)?
        {
            return Ok(false);
        }
        card.status = CardStatus::Draft;
        Self::save(&tx, &card)?;
        Self::event(&tx, id, "card.draft", "draft")?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub fn mark_running(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Running, "card.dispatched")
    }

    pub(crate) fn move_goal_card(&self, id: &str, status: CardStatus) -> Result<Card, BoardError> {
        self.transition_checked(id, status, "card.moved", true)
    }

    pub fn block(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Blocked, "card.blocked")
    }

    pub fn block_card(&self, id: &str, kind: BlockKind, reason: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        best_of::require_idle(&tx, id)?;
        publication::require_idle(&tx, id)?;
        let card = Self::block_in(&tx, id, kind, reason)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub(crate) fn block_queued_refusal(&self, id: &str, reason: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        match Self::card_in(&tx, id) {
            Ok(card)
                if card.status == CardStatus::Ready
                    && Self::active_block_source(&tx, id)?.is_none()
                    && !best_of::active(&tx, id)? =>
            {
                Self::block_in(&tx, id, BlockKind::Capability, reason)?;
            }
            Ok(_) | Err(BoardError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        tx.commit().map_err(board_io)
    }

    pub(super) fn block_in(
        conn: &Connection,
        id: &str,
        kind: BlockKind,
        reason: &str,
    ) -> Result<Card, BoardError> {
        Self::block_with_recurrence(conn, id, kind, reason, true)
    }

    pub(super) fn block_with_recurrence(
        conn: &Connection,
        id: &str,
        kind: BlockKind,
        reason: &str,
        triage_repeats: bool,
    ) -> Result<Card, BoardError> {
        let mut card = Self::card_in(conn, id)?;
        if !card.status.can_block(false) || Self::active_block_source(conn, id)?.is_some() {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Blocked,
            });
        }
        let previous: Option<u32> = conn
            .query_row(
                "SELECT count FROM blocks WHERE card_id = ?1 AND kind = ?2 AND reason = ?3",
                params![id, kind.as_str(), reason],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let block = Block {
            card_id: id.to_string(),
            kind,
            reason: reason.to_string(),
            count: previous.unwrap_or(0).saturating_add(1),
            source_phase: card.status,
            created_at: Utc::now(),
        };
        let (to, event) = if triage_repeats
            && block.count >= BLOCK_RECURRENCE_LIMIT
            && !matches!(
                kind,
                BlockKind::SpendingLimit
                    | BlockKind::SpendingLimitWithEdits
                    | BlockKind::ProviderQuota
            ) {
            (CardStatus::Triage, "block.recurrence_triage")
        } else if kind == BlockKind::Dependency && Self::has_open_parent(conn, id)? {
            (CardStatus::Todo, "dependency_wait")
        } else {
            (CardStatus::Blocked, "card.blocked")
        };
        conn.execute(
            "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(card_id, kind, reason) DO UPDATE SET
                 count=excluded.count, source_phase=excluded.source_phase,
                 created_at=excluded.created_at, active=excluded.active",
            params![
                id,
                kind.as_str(),
                reason,
                block.count,
                block.source_phase.as_str(),
                block.created_at.to_rfc3339(),
                to != CardStatus::Triage
            ],
        )
        .map_err(board_io)?;
        let detail =
            serde_json::to_string(&block).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        Self::move_card(conn, &mut card, to, event, &detail)?;
        Ok(card)
    }

    /// Record a terminal block from the circuit breaker, whatever phase the
    /// card sits in (a recurring failure can have triaged it). Unlike
    /// block_card this never demotes to Triage: the breaker's block is the
    /// card's resting state until the operator unblocks it.
    pub fn force_block(&self, id: &str, kind: BlockKind, reason: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        best_of::require_idle(&tx, id)?;
        Self::force_block_in(&tx, &mut card, kind, reason)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub(super) fn force_block_in(
        tx: &Connection,
        card: &mut Card,
        kind: BlockKind,
        reason: &str,
    ) -> Result<(), BoardError> {
        let id = card.id.as_str();
        let previous: Option<u32> = tx
            .query_row(
                "SELECT count FROM blocks WHERE card_id = ?1 AND kind = ?2 AND reason = ?3",
                params![id, kind.as_str(), reason],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let block = Block {
            card_id: id.to_string(),
            kind,
            reason: reason.to_string(),
            count: previous.unwrap_or(0).saturating_add(1),
            source_phase: card.status,
            created_at: Utc::now(),
        };
        let detail =
            serde_json::to_string(&block).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        tx.execute(
            "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)
             ON CONFLICT(card_id, kind, reason) DO UPDATE SET
                 count=excluded.count, source_phase=excluded.source_phase,
                 created_at=excluded.created_at, active=1",
            params![
                id,
                kind.as_str(),
                reason,
                block.count,
                block.source_phase.as_str(),
                block.created_at.to_rfc3339(),
            ],
        )
        .map_err(board_io)?;
        if card.status != CardStatus::Blocked {
            Self::move_card(tx, card, CardStatus::Blocked, "card.blocked", &detail)?;
        }
        Ok(())
    }

    pub fn unblock_card(&self, id: &str) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let card = Self::unblock_card_in(&tx, id)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    /// The operator's unblock and its preconditions.
    pub(super) fn unblock_card_in(conn: &Connection, id: &str) -> Result<Card, BoardError> {
        let mut card = Self::card_in(conn, id)?;
        publication::require_idle(conn, id)?;
        Self::reject_spending_unblock(conn, id)?;
        Self::reject_queued_model(conn, id)?;
        let source = Self::active_block_source(conn, id)?;
        if !card.status.can_unblock(source.is_some()) {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Ready,
            });
        }
        Self::unblock_in(conn, &mut card, source.as_deref(), "card.unblocked")?;
        Ok(card)
    }

    /// Resolve only the active block owned by this interaction, not another
    /// operator block that may have superseded it.
    pub(crate) fn unblock_interaction(&self, id: &str, reason: &str) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let Some(source) = Self::interaction_block(&tx, id, reason)? else {
            return Ok(false);
        };
        let mut card = Self::card_in(&tx, id)?;
        Self::unblock_in(&tx, &mut card, Some(&source), "card.unblocked")?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(crate) fn owns_interaction_block(
        &self,
        id: &str,
        reason: &str,
    ) -> Result<bool, BoardError> {
        Ok(Self::interaction_block(&*self.lock()?, id, reason)?.is_some())
    }

    pub(super) fn interaction_block(
        conn: &Connection,
        id: &str,
        reason: &str,
    ) -> Result<Option<String>, BoardError> {
        conn.query_row(
            "SELECT blocks.source_phase FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.status='blocked' AND card_id=?1 AND kind='needs_input' AND reason=?2 AND active",
            params![id, reason], |row| row.get(0),
        ).optional().map_err(board_io)
    }

    pub(super) fn active_block_source(
        conn: &Connection,
        id: &str,
    ) -> Result<Option<String>, BoardError> {
        conn.query_row(
            "SELECT source_phase FROM blocks WHERE card_id = ?1 AND active",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(board_io)
    }

    pub(super) fn clear_active_block(conn: &Connection, id: &str) -> Result<bool, BoardError> {
        conn.execute(
            "UPDATE blocks SET active = 0 WHERE card_id = ?1 AND active",
            params![id],
        )
        .map(|changed| changed != 0)
        .map_err(board_io)
    }

    pub(super) fn unblock_in(
        conn: &Connection,
        card: &mut Card,
        source: Option<&str>,
        event: &str,
    ) -> Result<(), BoardError> {
        let to = Self::unblocked_target(conn, &card.id, source)?;
        Self::clear_active_block(conn, &card.id)?;
        Self::move_card(conn, card, to, event, to.as_str())
    }

    pub(super) fn unblocked_target(
        conn: &Connection,
        id: &str,
        source: Option<&str>,
    ) -> Result<CardStatus, BoardError> {
        Ok(if source == Some(CardStatus::Review.as_str()) {
            CardStatus::Review
        } else if Self::has_open_parent(conn, id)? {
            CardStatus::Todo
        } else {
            CardStatus::Ready
        })
    }

    pub fn pause(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Paused, "card.paused")
    }
    pub fn cancel(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Canceled, "card.canceled")
    }
    pub fn resume(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Ready, "card.resumed")
    }
    pub fn request_review(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Review, "card.review")
    }

    pub fn mark_done(&self, id: &str) -> Result<Card, BoardError> {
        self.complete(id, "", "{}", false)
    }

    pub fn request_changes(
        &self,
        id: &str,
        reviewer: &str,
        rationale: &str,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if !card.status.can_request_changes() {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Ready,
            });
        }
        review::require_not_pending(&tx, id)?;
        let to = if Self::has_open_parent(&tx, id)? {
            CardStatus::Todo
        } else {
            CardStatus::Ready
        };
        let detail = serde_json::json!({"reviewer": reviewer, "rationale": rationale, "to": to});
        Self::move_card(
            &tx,
            &mut card,
            to,
            "review.changes_requested",
            &detail.to_string(),
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub fn reopen_review(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Review, "review.reopened")
    }

    pub fn archive(&self, id: &str) -> Result<Card, BoardError> {
        self.transition(id, CardStatus::Archived, "card.archived")
    }

    pub fn set_completion_contract(
        &self,
        id: &str,
        required_checks: &[&str],
    ) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        Self::card_in(&tx, id)?;
        publication::require_idle(&tx, id)?;
        let checks = serde_json::json!(required_checks).to_string();
        tx.execute(
            "INSERT INTO completion_contracts (card_id, required_checks) VALUES (?1, ?2)
             ON CONFLICT(card_id) DO UPDATE SET required_checks=excluded.required_checks",
            params![id, checks],
        )
        .map_err(board_io)?;
        Self::event(&tx, id, "completion.contract_set", &checks)?;
        tx.commit().map_err(board_io)
    }

    pub fn complete_card(
        &self,
        id: &str,
        summary: &str,
        metadata_json: &str,
    ) -> Result<Card, BoardError> {
        self.complete(id, summary, metadata_json, true)
    }

    pub(super) fn complete(
        &self,
        id: &str,
        summary: &str,
        metadata_json: &str,
        allow_running: bool,
    ) -> Result<Card, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        best_of::require_idle(&tx, id)?;
        if !card.status.can_complete(allow_running) {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Done,
            });
        }
        if card.status == CardStatus::Review {
            review::require_legacy_review(&tx, id)?;
        }
        Self::complete_in(&tx, &mut card, summary, metadata_json)?;
        tx.commit().map_err(board_io)?;
        Ok(card)
    }

    pub(super) fn complete_in(
        conn: &Connection,
        card: &mut Card,
        summary: &str,
        metadata_json: &str,
    ) -> Result<(), BoardError> {
        let id = &card.id;
        let metadata: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(metadata_json)
                .map_err(|e| BoardError::InvalidCompletionMetadata(e.to_string()))?;
        let passed: Vec<String> = match metadata.get("checks_passed") {
            None => Vec::new(),
            Some(value) => serde_json::from_value(value.clone()).map_err(|e| {
                BoardError::InvalidCompletionMetadata(format!("checks_passed: {e}"))
            })?,
        };
        Self::check_completion_contract(conn, id, &passed)?;
        // A card that an older version requeued can still hold a handoff.
        Self::retire_handoff(conn, id, None)?;
        conn.execute(
            "INSERT INTO card_handoffs (card_id, summary, metadata_json, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, summary, metadata_json, Utc::now().to_rfc3339()],
        )
        .map_err(board_io)?;
        conn.execute("DELETE FROM blocks WHERE card_id = ?1", params![id])
            .map_err(board_io)?;
        // Releasing children depends on the persisted parent being done.
        Self::move_card(conn, card, CardStatus::Done, "card.done", "done")?;
        Self::close_open_attempts(conn, card)?;
        Self::release_children(conn, &card.id)
    }

    /// Keep the old handoff as history, not as proof for a new run. `from`
    /// records the reopen of a card that has no handoff.
    pub(super) fn retire_handoff(
        conn: &Connection,
        card_id: &str,
        from: Option<CardStatus>,
    ) -> Result<(), BoardError> {
        let handoff: Option<String> = conn
            .query_row(
                "SELECT json_object('summary',summary,'metadata_json',metadata_json,'created_at',created_at) FROM card_handoffs WHERE card_id=?1",
                [card_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        if let Some(detail) = handoff.as_deref().or(from.map(CardStatus::as_str)) {
            Self::event(conn, card_id, "card.reopened", detail)?;
            conn.execute("DELETE FROM card_handoffs WHERE card_id=?1", [card_id])
                .map_err(board_io)?;
        }
        Ok(())
    }

    /// Completion is a terminal handoff for any run that still holds the card
    /// (ADR 0004): close its open attempts so the completed card has no
    /// running attempt. A late worker handoff is then refused by the existing
    /// finished_at checks; nothing replays.
    pub(super) fn close_open_attempts(conn: &Connection, card: &Card) -> Result<(), BoardError> {
        let card_id = &card.id;
        let mut stmt = conn
            .prepare(
                "SELECT id, payload FROM attempts
                 WHERE card_id = ?1 AND json_extract(payload, '$.finished_at') IS NULL",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(board_io)?;
        let open = rows.collect::<Result<Vec<_>, _>>().map_err(board_io)?;
        use crate::card_run_lifecycle::Exit;
        for (id, payload) in open {
            let mut attempt: Attempt =
                serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            attempt.finished_at = Some(Utc::now());
            let payload =
                serde_json::to_string(&attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            conn.execute(
                "UPDATE attempts SET status = 'released', payload = ?1 WHERE id = ?2",
                params![payload, id],
            )
            .map_err(board_io)?;
            Self::event(conn, card_id, "attempt.released", &id)?;
            crate::card_run_lifecycle::close_in(conn, &id, Exit::Released, card.status)?;
        }
        Ok(())
    }

    pub(super) fn check_completion_contract(
        conn: &Connection,
        id: &str,
        passed: &[String],
    ) -> Result<(), BoardError> {
        let required: Option<String> = conn
            .query_row(
                "SELECT required_checks FROM completion_contracts WHERE card_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        if let Some(required) = required {
            let required: Vec<String> =
                serde_json::from_str(&required).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            let missing: Vec<_> = required
                .into_iter()
                .filter(|check| !passed.contains(check))
                .collect();
            if !missing.is_empty() {
                return Err(BoardError::MissingCompletionChecks(missing));
            }
        }
        Ok(())
    }
}
