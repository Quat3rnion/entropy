use super::*;

impl Board {
    /// An operator can organize idle work without giving the same transitions
    /// to agents, goals, schedules or the dispatcher.
    pub fn move_card_status(&self, id: &str, to: CardStatus) -> Result<Card, BoardError> {
        use CardStatus::*;
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let from = card.status;
        let conflict = |s: &str| BoardError::PlanConflict(s.into());
        match to {
            Running => return Err(conflict("Use Run to reserve and start a worker.")),
            PlanReady
                if !card.plan.as_ref().is_some_and(|plan| {
                    plan.state == plan::State::Ready && plan.draft.is_some()
                }) =>
            {
                return Err(conflict(
                    "A plan run must produce a proposal before plan review.",
                ))
            }
            Review => return Err(conflict("Request review from a running card.")),
            Done => {
                return Err(conflict(
                    "Complete the handoff or approve the verified review.",
                ))
            }
            _ => {}
        }
        if from == to {
            return Ok(card);
        }
        if from == Running {
            best_of::require_idle(&tx, id)?;
            publication::require_idle(&tx, id)?;
            if !matches!(to, Paused | Canceled | Blocked) {
                return Err(conflict("Release or stop the running worker first."));
            }
        } else {
            agent_writes::require_idle(&tx, &card)?;
        }
        if !(from == Done && to == Archived) {
            review::require_not_pending(&tx, id)?;
        }
        if from == Review && to != Blocked {
            return Err(conflict(
                "Use the review controls to request changes or approve the handoff.",
            ));
        }
        if (from == PlanReady
            || card
                .plan
                .as_ref()
                .is_some_and(|p| p.state == plan::State::Ready))
            && !matches!(to, PlanReady | Canceled | Archived)
        {
            return Err(conflict("Approve or reject the pending plan first."));
        }
        if to == Ready && Self::has_open_parent(&tx, id)? {
            return Err(conflict(
                "An unfinished dependency prevents this card from moving to Ready.",
            ));
        }
        Self::reject_spending_unblock(&tx, id)?;
        let protected: Option<String> = tx.query_row(
            "SELECT kind || ': ' || reason FROM blocks WHERE card_id=?1 AND active AND
             (kind NOT IN ('transient','needs_input','capability','dependency') OR source_phase='review'
              OR (kind='needs_input' AND reason LIKE 'waiting for the operator: %')) LIMIT 1",
            [id], |r| r.get(0)
        ).optional().map_err(board_io)?;
        if let Some(reason) = protected {
            return Err(conflict(&format!(
                "Resolve the active block first: {reason}"
            )));
        }
        if Self::clear_active_block(&tx, id)? {
            Self::event(&tx, id, "card.unblocked", "Operator moved the card")?;
        }
        if matches!(to, Archived | Canceled) && !matches!(from, Done | Running) {
            Self::require_early_close_allowed(&tx, &card)?;
        }
        if from.satisfies_dependency() && !to.satisfies_dependency() {
            Self::require_early_close_allowed(&tx, &card)?;
            let dependent: Option<String> = tx
                .query_row(
                    "SELECT card_id FROM deps WHERE dep_id=?1 LIMIT 1",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(board_io)?;
            if let Some(child) = dependent {
                return Err(conflict(&format!("Card {child} depends on this closed card. Remove the dependency before reopening it.")));
            }
            // Keep the old handoff as history, not as proof for a new run.
            let handoff: Option<String> = tx.query_row(
                "SELECT json_object('summary',summary,'metadata_json',metadata_json,'created_at',created_at) FROM card_handoffs WHERE card_id=?1",
                [id], |r| r.get(0)
            ).optional().map_err(board_io)?;
            Self::event(
                &tx,
                id,
                "card.reopened",
                handoff.as_deref().unwrap_or(from.as_str()),
            )?;
            tx.execute("DELETE FROM card_handoffs WHERE card_id=?1", [id])
                .map_err(board_io)?;
        }
        if to == Ready {
            Self::release_hold_in(&tx, id)?;
            tx.execute("DELETE FROM review_manual_queue WHERE card_id=?1", [id])
                .map_err(board_io)?;
        }
        if to == Blocked {
            Self::force_block_in(
                &tx,
                &mut card,
                BlockKind::NeedsInput,
                "Blocked by the operator",
            )?;
        } else {
            let event = match to {
                Canceled => "card.canceled",
                Archived => "card.archived",
                Paused => "card.paused",
                Ready if from == Paused => "card.resumed",
                Ready => "card.ready",
                _ => "card.moved",
            };
            Self::move_card(&tx, &mut card, to, event, to.as_str())?;
        }
        if to == Archived {
            Self::release_children(&tx, id)?;
        }
        tx.commit().map_err(board_io)?;
        Ok(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canceled_pending_plan_returns_to_approval_not_to_ready() {
        let board = Board::open_in_memory().unwrap();
        let project = board.create_project("plan").unwrap();
        let card = board.create_card(&project.id, "Plan", "", 0, &[]).unwrap();
        board.ready(&card.id).unwrap();
        board.mark_running(&card.id).unwrap();
        board
            .insert_attempt(&Attempt {
                id: "planning".into(),
                card_id: card.id.clone(),
                reserved_at: Utc::now(),
                finished_at: None,
            })
            .unwrap();
        board.begin_plan("planning").unwrap();
        board
            .finish_plan(
                "planning",
                "session",
                plan::Draft {
                    steps: vec!["Check".into()],
                    files: vec![],
                    checks: vec!["test".into()],
                },
                "{}",
            )
            .unwrap();
        let pending = board.card(&card.id).unwrap();
        board
            .move_card_status(&card.id, CardStatus::Canceled)
            .unwrap();
        assert!(board.move_card_status(&card.id, CardStatus::Ready).is_err());
        assert_eq!(
            board
                .move_card_status(&card.id, CardStatus::PlanReady)
                .unwrap(),
            pending
        );
    }
}
