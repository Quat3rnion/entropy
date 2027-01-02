use super::*;

impl Board {
    /// Persist an attempt row without changing card status.
    pub fn insert_attempt(&self, attempt: &Attempt) -> Result<(), BoardError> {
        let conn = self.lock()?;
        let payload =
            serde_json::to_string(attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        conn.execute(
            "INSERT INTO attempts (id, card_id, status, payload) VALUES (?1, ?2, ?3, ?4)",
            params![attempt.id, attempt.card_id, "reserved", payload],
        )
        .map_err(|e| BoardError::Io(format!("insert attempt: {e}")))?;
        Self::event(&conn, &attempt.card_id, "attempt.reserved", &attempt.id)?;
        Ok(())
    }

    /// Recorded blocks for a card, oldest first. The count field of an
    /// identical recurring block is how the circuit breaker bounds retries.
    pub fn blocks(&self, card_id: &str) -> Result<Vec<Block>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT kind, reason, count, source_phase, created_at
                 FROM blocks WHERE card_id = ?1 ORDER BY created_at, kind",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                Ok(Block {
                    card_id: card_id.to_string(),
                    kind: row.get::<_, String>(0).and_then(|k| match k.as_str() {
                        "dependency" => Ok(BlockKind::Dependency),
                        "needs_input" => Ok(BlockKind::NeedsInput),
                        "capability" => Ok(BlockKind::Capability),
                        "transient" => Ok(BlockKind::Transient),
                        "provider_quota" => Ok(BlockKind::ProviderQuota),
                        "waiting_on_forge" => Ok(BlockKind::WaitingOnForge),
                        "waiting_on_model" => Ok(BlockKind::WaitingOnModel),
                        "forge_needs_input" => Ok(BlockKind::ForgeNeedsInput),
                        "waiting_on_children" => Ok(BlockKind::WaitingOnChildren),
                        "spending_limit" => Ok(BlockKind::SpendingLimit),
                        "spending_limit_with_edits" => Ok(BlockKind::SpendingLimitWithEdits),
                        _ => Err(rusqlite::Error::InvalidColumnType(
                            0,
                            "kind".into(),
                            rusqlite::types::Type::Text,
                        )),
                    })?,
                    reason: row.get(1)?,
                    count: row.get(2)?,
                    source_phase: {
                        let phase: String = row.get(3)?;
                        [
                            CardStatus::Draft,
                            CardStatus::Ready,
                            CardStatus::Running,
                            CardStatus::PlanReady,
                            CardStatus::Paused,
                            CardStatus::Blocked,
                            CardStatus::Review,
                            CardStatus::Done,
                            CardStatus::Canceled,
                            CardStatus::Triage,
                            CardStatus::Todo,
                            CardStatus::Archived,
                        ]
                        .into_iter()
                        .find(|status| status.as_str() == phase)
                        .ok_or(rusqlite::Error::InvalidColumnType(
                            3,
                            "source_phase".into(),
                            rusqlite::types::Type::Text,
                        ))?
                    },
                    created_at: row.get::<_, String>(4)?.parse().map_err(|_| {
                        rusqlite::Error::InvalidColumnType(
                            4,
                            "created_at".into(),
                            rusqlite::types::Type::Text,
                        )
                    })?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    pub(crate) fn has_active_block(
        &self,
        card_id: &str,
        kind: BlockKind,
    ) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM blocks WHERE card_id=?1 AND kind=?2 AND active)",
                params![card_id, kind.as_str()],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    pub fn attempts(&self, card_id: &str) -> Result<Vec<Attempt>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT payload FROM attempts WHERE card_id = ?1 ORDER BY id")
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// Persist the outcome and close its owning reservation before a retry
    /// can start. Failure evidence and the board transition are one write.
    pub(crate) fn finish_card_run(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<&str>,
        candidate: Option<review::Candidate<'_>>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_delegated_run(attempt_id, detail, failure, candidate, None)
    }

    pub(crate) fn finish_delegated_run(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<&str>,
        candidate: Option<review::Candidate<'_>>,
        result: Option<&crate::delegation::Deliverable>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_card_run_in(
            attempt_id,
            detail,
            failure.map(|reason| (BlockKind::Transient, reason)),
            candidate,
            result,
        )
    }

    pub(crate) fn finish_card_run_in(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<(BlockKind, &str)>,
        candidate: Option<review::Candidate<'_>>,
        result: Option<&crate::delegation::Deliverable>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_run_with_projection(attempt_id, detail, failure, candidate, result, None, None)
    }

    pub(crate) fn finish_dispatch_failure(
        &self,
        attempt_id: &str,
        detail: &str,
        reason: &str,
        session: Option<&str>,
    ) -> Result<CardStatus, BoardError> {
        self.finish_run_with_projection(
            attempt_id,
            detail,
            Some((BlockKind::Transient, reason)),
            None,
            None,
            Some(session),
            None,
        )
    }

    /// Keep the session that runs a tracked attempt. A resumed phase reuses a
    /// session that is older than its attempt.
    pub(crate) fn record_run_session(
        &self,
        attempt: &str,
        session: &str,
    ) -> Result<(), BoardError> {
        crate::card_run_lifecycle::record_session_in(&*self.lock()?, attempt, session)
    }

    pub(crate) fn run_session(&self, attempt: &str) -> Result<Option<String>, BoardError> {
        crate::card_run_lifecycle::session_in(&*self.lock()?, attempt)
    }

    pub(crate) fn record_run_directory(
        &self,
        attempt: &str,
        directory: &std::path::Path,
    ) -> Result<(), BoardError> {
        // A path that is not UTF-8 stays unrecorded: no proof for it.
        let Some(directory) = directory.to_str() else {
            return Ok(());
        };
        crate::card_run_lifecycle::record_directory_in(&*self.lock()?, attempt, directory)
    }

    pub(crate) fn run_directory(&self, attempt: &str) -> Result<Option<PathBuf>, BoardError> {
        Ok(crate::card_run_lifecycle::directory_in(&*self.lock()?, attempt)?.map(PathBuf::from))
    }

    /// Every open attempt and its card, in one query on the open-attempt index.
    pub(crate) fn open_attempts(&self) -> Result<Vec<(Card, Attempt)>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.payload, a.payload FROM attempts a JOIN cards c ON c.id=a.card_id
                 WHERE a.status='reserved' AND json_extract(a.payload,'$.finished_at') IS NULL",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(board_io)?;
        rows.map(|row| {
            let (card, attempt) = row.map_err(board_io)?;
            let corrupt = |e: serde_json::Error| BoardError::Corrupt(e.to_string());
            Ok((
                serde_json::from_str(&card).map_err(corrupt)?,
                serde_json::from_str(&attempt).map_err(corrupt)?,
            ))
        })
        .collect()
    }

    /// The operator stopped a session of this card. Automation reads this in
    /// its own board transaction.
    pub(crate) fn record_session_stop(&self, card: &str, session: &str) -> Result<(), BoardError> {
        Self::event(
            &*self.lock()?,
            card,
            SESSION_STOPPED,
            &serde_json::json!({ "session_id": session }).to_string(),
        )
    }

    /// The recorded confinement of a tracked attempt, if it has a record.
    pub(crate) fn run_confined(&self, attempt: &str) -> Result<Option<bool>, BoardError> {
        crate::card_run_lifecycle::confined_in(&*self.lock()?, attempt)
    }

    pub(crate) fn weaken_run_confinement(&self, attempt: &str) -> Result<(), BoardError> {
        crate::card_run_lifecycle::weaken_in(&*self.lock()?, attempt)
    }

    /// True when the operator was already told that this attempt stays open.
    pub(crate) fn unresolved_attempt_reported(
        &self,
        card: &str,
        attempt: &str,
    ) -> Result<bool, BoardError> {
        self.lock()?
            .prepare(
                "SELECT 1 FROM events WHERE card_id=?1 AND kind='attempt.unresolved' AND detail=?2",
            )
            .and_then(|mut stmt| stmt.exists([card, attempt]))
            .map_err(board_io)
    }

    /// Call only after the notification was stored.
    pub(crate) fn record_unresolved_attempt(
        &self,
        card: &str,
        attempt: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card, "attempt.unresolved", attempt)
    }

    pub(crate) fn has_open_tracked_attempt(&self, attempt: &str) -> Result<bool, BoardError> {
        crate::card_run_lifecycle::open_in(&*self.lock()?, attempt)
    }

    /// Close an attempt whose worker can no longer write and left no result.
    /// An operator stop of one of `sessions`, the sessions of the attempt,
    /// keeps it open. The card is Blocked. The failure does not count toward recurrence
    /// triage. Returns false when the attempt or card already moved on.
    pub(crate) fn settle_unknown_attempt(
        &self,
        attempt: &Attempt,
        session: Option<&str>,
        reason: &str,
        error: Option<&str>,
        sessions: &[String],
    ) -> Result<bool, BoardError> {
        let open = |board: &Self| -> Result<bool, BoardError> {
            Ok(board.card(&attempt.card_id)?.status == CardStatus::Running
                && board
                    .attempts(&attempt.card_id)?
                    .iter()
                    .any(|a| a.id == attempt.id && a.finished_at.is_none()))
        };
        if !open(self)? {
            return Ok(false);
        }
        let detail = serde_json::json!({
            "attempt_id": attempt.id,
            "instructions": [],
            "error": reason,
            "files_changed": "",
            "failed_checks": [],
            "failure_stage": "infrastructure",
            "outcome": "unknown",
            "worker_error": error,
        });
        match self.finish_run_with_projection(
            &attempt.id,
            &detail.to_string(),
            Some((BlockKind::Transient, reason)),
            None,
            None,
            None,
            Some((session, sessions)),
        ) {
            // A settled card is never Running.
            Ok(status) => Ok(status != CardStatus::Running),
            Err(_) if !open(self)? => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn finish_run_with_projection(
        &self,
        attempt_id: &str,
        detail: &str,
        failure: Option<(BlockKind, &str)>,
        candidate: Option<review::Candidate<'_>>,
        result: Option<&crate::delegation::Deliverable>,
        dispatch_failure: Option<Option<&str>>,
        unknown: Option<(Option<&str>, &[String])>,
    ) -> Result<CardStatus, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if let Some((session, sessions)) = unknown {
            let stopped: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM events e, attempts a
                     WHERE a.id=?1 AND e.card_id=a.card_id AND e.kind=?2
                       AND json_extract(e.detail,'$.session_id') IN (SELECT value FROM json_each(?3)))",
                    params![
                        attempt_id,
                        SESSION_STOPPED,
                        serde_json::json!(sessions).to_string()
                    ],
                    |row| row.get(0),
                )
                .map_err(board_io)?;
            if stopped {
                return Ok(CardStatus::Running);
            }
            crate::card_run_lifecycle::project_unknown_in(&tx, attempt_id, session)?;
        }
        if let Some((_, reason)) = failure {
            if let Some(status) = best_of::finish_in(
                &tx,
                attempt_id,
                "failed",
                Some(reason),
                &serde_json::json!({}),
                None,
                false,
            )? {
                tx.commit().map_err(board_io)?;
                return Ok(status);
            }
        }
        let payload: String = tx
            .query_row(
                "SELECT payload FROM attempts WHERE id = ?1",
                [attempt_id],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        let mut attempt: Attempt = serde_json::from_str(&payload)
            .map_err(|error| BoardError::Corrupt(error.to_string()))?;
        let mut card = Self::card_in(&tx, &attempt.card_id)?;
        // An operator stop moves the card away from Running whatever state it
        // ends in (a repeated Block parks it in Triage). Close the exact open
        // attempt in every such state so re-readying cannot hit AlreadyRunning.
        let stopped = dispatch_failure.is_some() && card.status != CardStatus::Running;
        if attempt.finished_at.is_some() || (card.status != CardStatus::Running && !stopped) {
            return Err(BoardError::Io(
                "card run no longer owns its reservation".into(),
            ));
        }
        if let Some(session) = dispatch_failure {
            crate::card_run_lifecycle::project_dispatch_failure_in(&tx, attempt_id, session)?;
        }
        attempt.finished_at = Some(Utc::now());
        let payload = serde_json::to_string(&attempt)
            .map_err(|error| BoardError::Corrupt(error.to_string()))?;
        tx.execute(
            "UPDATE attempts SET status = ?1, payload = ?2 WHERE id = ?3",
            params![
                if failure.is_some() {
                    "released"
                } else {
                    "finished"
                },
                payload,
                attempt_id
            ],
        )
        .map_err(board_io)?;
        let evidence_event = if stopped {
            "attempt.operator_stopped"
        } else {
            "attempt.run_outcome"
        };
        Self::event(&tx, &card.id, evidence_event, detail)?;
        if let Some((kind, reason)) = failure {
            Self::event(&tx, &card.id, "attempt.released", attempt_id)?;
            if !stopped {
                // Worker inaction and unavailable verification are not
                // repeated test failures. Keep the card actionable in Blocked.
                // The attempt limit ends a series that is retried.
                let retry = auto_retry::retryable_in(&tx, &card.project_id, attempt_id, detail)?;
                let triage_repeats = retry.is_none()
                    && !serde_json::from_str::<serde_json::Value>(detail).is_ok_and(|v| {
                        matches!(
                            v["failure_stage"].as_str(),
                            Some("implementation" | "infrastructure" | "verification_setup")
                        )
                    });
                card = Self::block_with_recurrence(&tx, &card.id, kind, reason, triage_repeats)?;
                if let Some(class) = retry.filter(|_| card.status == CardStatus::Blocked) {
                    auto_retry::record_in(&tx, &card.id, attempt_id, class)?;
                }
            }
        } else {
            if let Some(result) = result {
                delegation::record_deliverable(&tx, &card.id, result)?;
            }
            if let Some(candidate) = candidate {
                review::record_candidate(&tx, &card.id, attempt_id, candidate)?;
            }
            if let Ok(outcome) = serde_json::from_str::<serde_json::Value>(detail) {
                if let Some(claim) = outcome["no_change"].as_str() {
                    Self::event(&tx, &card.id, "card.commented", &format!("Human review required. The worker reported no changes. No checks ran.\n{claim}"))?;
                }
            }
            Self::move_card(&tx, &mut card, CardStatus::Review, "card.review", "review")?;
        }
        use crate::card_run_lifecycle::Exit;
        crate::card_run_lifecycle::close_in(
            &tx,
            attempt_id,
            if failure.is_some() {
                Exit::Failed
            } else {
                Exit::Review
            },
            card.status,
        )?;
        tx.commit().map_err(board_io)?;
        Ok(card.status)
    }

    /// Atomically close an owning attempt and restore its card for retry.
    /// Returns false when the attempt is already finished, so a stale worker
    /// cannot requeue a successor's run.
    pub fn retry_attempt(&self, attempt_id: &str) -> Result<bool, BoardError> {
        self.release_attempt_with_block(attempt_id, None)
    }

    /// Release the attempt and park the card in one transaction. A ready
    /// card must not be reserved between these two effects.
    pub(crate) fn release_for_interaction(
        &self,
        attempt_id: &str,
        reason: &str,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_block(attempt_id, Some((BlockKind::NeedsInput, reason)))
    }

    pub(crate) fn release_for_forge(
        &self,
        attempt_id: &str,
        wait: &crate::forge_wait::Parked,
    ) -> Result<bool, BoardError> {
        let reason =
            serde_json::to_string(wait).map_err(|error| BoardError::Corrupt(error.to_string()))?;
        self.release_attempt_with_block(attempt_id, Some((BlockKind::WaitingOnForge, &reason)))
    }

    pub(crate) fn parked_forge_waits(&self) -> Result<Vec<(String, String)>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT blocks.card_id, reason FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.status='blocked' AND kind='waiting_on_forge' AND active ORDER BY blocks.card_id",
        ).map_err(board_io)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(board_io)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(board_io)
    }

    pub(crate) fn active_forge_block(
        &self,
        id: &str,
    ) -> Result<Option<(String, String)>, BoardError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT kind, reason FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE cards.status='blocked' AND card_id=?1 AND active
             AND kind IN ('waiting_on_forge', 'forge_needs_input')",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(board_io)
    }

    pub(crate) fn release_for_model_phase(
        &self,
        attempt: &str,
        handoff: &str,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_block(attempt, Some((BlockKind::WaitingOnModel, handoff)))
    }

    pub(crate) fn model_phase_wait(&self, card: &str) -> Result<Option<String>, BoardError> {
        self.lock()?
            .query_row(
                "SELECT reason FROM blocks JOIN cards ON cards.id=blocks.card_id
             WHERE card_id=?1 AND cards.status='blocked' AND kind='waiting_on_model' AND active",
                [card],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)
    }

    pub(super) fn reject_queued_model(conn: &Connection, card: &str) -> Result<(), BoardError> {
        let waiting: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM blocks WHERE card_id=?1 AND kind='waiting_on_model' AND active)",
            [card], |row| row.get(0),
        ).map_err(board_io)?;
        if waiting {
            return Err(BoardError::Io(
                "This card is waiting in its model provider queue.".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn cancel_model_phase(
        &self,
        card: &str,
        handoff: &str,
        reason: &str,
    ) -> Result<(), BoardError> {
        self.lock()?
            .execute(
                "UPDATE OR REPLACE blocks SET kind='needs_input', reason=?3
             WHERE card_id=?1 AND kind='waiting_on_model' AND reason=?2 AND active",
                params![card, handoff, reason],
            )
            .map_err(board_io)?;
        Ok(())
    }

    pub(crate) fn update_forge_wait(
        &self,
        card: &str,
        previous: &str,
        next: &str,
    ) -> Result<bool, BoardError> {
        self.lock()?.execute(
            "UPDATE blocks SET reason=?3 WHERE card_id=?1 AND kind='waiting_on_forge' AND reason=?2
             AND active AND EXISTS(SELECT 1 FROM cards WHERE id=?1 AND status='blocked')",
            params![card, previous, next],
        ).map(|count| count != 0).map_err(board_io)
    }

    pub(crate) fn resolve_forge_wait(
        &self,
        id: &str,
        previous: &str,
        reason: &str,
        needs_operator: bool,
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        if card.status != CardStatus::Blocked || tx.execute(
            "UPDATE blocks SET active=0 WHERE card_id=?1 AND kind='waiting_on_forge' AND reason=?2 AND active",
            params![id, previous],
        ).map_err(board_io)? == 0 {
            return Ok(false);
        }
        if needs_operator {
            tx.execute(
                "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
                 VALUES (?1, 'forge_needs_input', ?2, 1, 'running', ?3, 1)
                 ON CONFLICT(card_id, kind, reason) DO UPDATE SET created_at=excluded.created_at, active=1",
                params![id, reason, Utc::now().to_rfc3339()],
            ).map_err(board_io)?;
            Self::event(&tx, id, "forge.wait_blocked", reason)?;
        } else {
            Self::event(&tx, id, "forge.wait_resolved", reason)?;
            Self::unblock_in(&tx, &mut card, None, "card.unblocked")?;
        }
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(crate) fn release_attempt_with_block(
        &self,
        attempt_id: &str,
        reason: Option<(BlockKind, &str)>,
    ) -> Result<bool, BoardError> {
        self.release_attempt_with_checkout(attempt_id, reason, None, false)
    }

    /// An operator release: requeue the card and hold it back from automatic
    /// dispatch in the same transaction, so the sweep cannot start it between
    /// the two writes.
    pub(crate) fn release_attempt_and_hold(&self, attempt_id: &str) -> Result<bool, BoardError> {
        self.release_attempt_with_checkout(attempt_id, None, None, true)
    }

    /// Release every listed open attempt of a Running card and requeue/hold
    /// the card in a single transaction (handles corrupt/legacy cards with
    /// multiple open attempts without failing on the second transition).
    pub(crate) fn release_open_attempts_and_hold(
        &self,
        card_id: &str,
        attempt_ids: &[String],
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        best_of::require_idle(&tx, card_id)?;
        let mut card = Self::card_in(&tx, card_id)?;
        if card.status != CardStatus::Running {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Ready,
            });
        }
        let target_status = if Self::has_open_parent(&tx, card_id)? {
            CardStatus::Todo
        } else {
            CardStatus::Ready
        };
        let now = Utc::now();
        let mut released_any = false;
        use crate::card_run_lifecycle::Exit;
        for attempt_id in attempt_ids {
            let payload: Option<String> = tx
                .query_row(
                    "SELECT payload FROM attempts WHERE id = ?1 AND card_id = ?2",
                    params![attempt_id, card_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(board_io)?;
            let Some(payload) = payload else {
                continue;
            };
            let mut attempt: Attempt =
                serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            if attempt.finished_at.is_some() {
                continue;
            }
            attempt.finished_at = Some(now);
            let updated =
                serde_json::to_string(&attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            tx.execute(
                "UPDATE attempts SET status = 'released', payload = ?1 WHERE id = ?2",
                params![updated, attempt_id],
            )
            .map_err(board_io)?;
            Self::event(&tx, card_id, "attempt.released", attempt_id)?;
            crate::card_run_lifecycle::close_in(&tx, attempt_id, Exit::Released, target_status)?;
            released_any = true;
        }
        if !released_any {
            return Ok(false);
        }
        card.status = target_status;
        Self::save(&tx, &card)?;
        Self::event(&tx, card_id, "card.requeued", card.status.as_str())?;
        Self::hold_in(&tx, card_id)?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }

    pub(super) fn release_attempt_with_checkout(
        &self,
        attempt_id: &str,
        reason: Option<(BlockKind, &str)>,
        checkout: Option<&crate::delegation::PausedCheckout>,
        hold: bool,
    ) -> Result<bool, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(board_io)?;
        let payload: Option<String> = tx
            .query_row(
                "SELECT payload FROM attempts WHERE id = ?1",
                params![attempt_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)?;
        let Some(payload) = payload else {
            return Ok(false);
        };
        let mut attempt: Attempt =
            serde_json::from_str(&payload).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        best_of::require_idle(&tx, &attempt.card_id)?;
        if attempt.finished_at.is_some() {
            return Ok(false);
        }
        attempt.finished_at = Some(Utc::now());
        let updated =
            serde_json::to_string(&attempt).map_err(|e| BoardError::Corrupt(e.to_string()))?;
        tx.execute(
            "UPDATE attempts SET status = 'released', payload = ?1 WHERE id = ?2",
            params![updated, attempt_id],
        )
        .map_err(board_io)?;
        let mut card = Self::card_in(&tx, &attempt.card_id)?;
        if card.status != CardStatus::Running {
            return Err(BoardError::InvalidTransition {
                from: card.status,
                to: CardStatus::Ready,
            });
        }
        if let Some(checkout) = checkout {
            delegation::save_paused_checkout(&tx, &card.id, checkout)?;
        }
        Self::event(&tx, &card.id, "attempt.released", attempt_id)?;
        if let Some((kind, reason)) = reason {
            let block = Block {
                card_id: card.id.clone(),
                kind,
                reason: reason.into(),
                count: 1,
                source_phase: card.status,
                created_at: Utc::now(),
            };
            tx.execute(
                "INSERT INTO blocks (card_id, kind, reason, count, source_phase, created_at, active)
                 VALUES (?1, ?2, ?3, 1, ?4, ?5, 1)
                 ON CONFLICT(card_id, kind, reason) DO UPDATE SET created_at=excluded.created_at, active=1",
                params![card.id, kind.as_str(), reason, block.source_phase.as_str(), block.created_at.to_rfc3339()],
            ).map_err(board_io)?;
            let detail =
                serde_json::to_string(&block).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            Self::move_card(&tx, &mut card, CardStatus::Blocked, "card.blocked", &detail)?;
        } else {
            card.status = if Self::has_open_parent(&tx, &card.id)? {
                CardStatus::Todo
            } else {
                CardStatus::Ready
            };
            Self::save(&tx, &card)?;
            Self::event(&tx, &card.id, "card.requeued", card.status.as_str())?;
            if hold {
                Self::hold_in(&tx, &card.id)?;
            }
        }
        use crate::card_run_lifecycle::Exit;
        let exit = match reason.map(|(kind, _)| kind) {
            Some(BlockKind::WaitingOnModel) => Exit::Model,
            Some(BlockKind::SpendingLimit | BlockKind::SpendingLimitWithEdits) => Exit::Spend,
            Some(BlockKind::WaitingOnForge) => Exit::Forge,
            Some(BlockKind::NeedsInput) => Exit::Operator,
            Some(BlockKind::WaitingOnChildren) => Exit::Children,
            Some(_) => Exit::Failed,
            None => Exit::Released,
        };
        crate::card_run_lifecycle::close_in(&tx, attempt_id, exit, card.status)?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }
}
