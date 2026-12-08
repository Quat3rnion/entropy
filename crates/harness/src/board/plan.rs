//! Planning intent and its operator decision live in the card's transaction.

use super::{board_io, Attempt, Board, BoardError, CardStatus};
use chrono::Utc;
use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub steps: Vec<String>,
    pub files: Vec<String>,
    pub checks: Vec<String>,
}

impl Draft {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let text = text
            .strip_prefix("```json")
            .or_else(|| text.strip_prefix("```"))
            .and_then(|text| text.strip_suffix("```"))
            .unwrap_or(text);
        let draft: Self = serde_json::from_str(text).map_err(|_| {
            "Plan must be a JSON object with steps, files, and checks arrays.".to_string()
        })?;
        draft.validate()?;
        Ok(draft)
    }

    fn validate(&self) -> Result<(), String> {
        if self.steps.is_empty()
            || [&self.steps, &self.files, &self.checks]
                .iter()
                .any(|items| {
                    items.len() > 32
                        || items.iter().any(|item| {
                            item.trim().is_empty()
                                || item.len() > 512
                                || item.contains(['\0', '\r', '\n'])
                        })
                })
        {
            return Err("Provide at least one step, at most 32 entries per list, and one line of 1 to 512 bytes per entry.".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Planning,
    Ready,
    Approved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardPlan {
    pub state: State,
    pub revision: u64,
    pub draft: Option<Draft>,
    pub comment: Option<String>,
    pub approval_comment: Option<String>,
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipe_gate: Option<String>,
}

impl CardPlan {
    pub(crate) fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub(crate) fn recipe_gate(&self) -> Option<&str> {
        self.recipe_gate.as_deref()
    }
}

pub(crate) enum Change {
    Edit(Draft),
    Approve(Option<String>),
    Reject(String),
}

fn owned_attempt(conn: &Connection, id: &str) -> Result<Attempt, BoardError> {
    let payload: String = conn
        .query_row("SELECT payload FROM attempts WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .map_err(board_io)?;
    let row: Attempt =
        serde_json::from_str(&payload).map_err(|err| BoardError::Corrupt(err.to_string()))?;
    if row.finished_at.is_some() {
        return Err(BoardError::PlanConflict(
            "The planning attempt is no longer active.".into(),
        ));
    }
    Ok(row)
}

fn record(conn: &Connection, card: &str, event: &str, plan: &CardPlan) -> Result<(), BoardError> {
    let detail = serde_json::to_string(plan).map_err(|err| BoardError::Corrupt(err.to_string()))?;
    Board::event(conn, card, event, &detail)
}

impl Board {
    /// Once the first planning attempt starts, settings changes cannot skip
    /// approval. Record that intent before the model gets any tools.
    pub(crate) fn begin_plan(&self, attempt: &str) -> Result<CardPlan, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let attempt = owned_attempt(&tx, attempt)?;
        let mut card = Self::card_in(&tx, &attempt.card_id)?;
        if card.status != CardStatus::Running
            || card
                .plan
                .as_ref()
                .is_some_and(|plan| plan.state != State::Planning)
        {
            return Err(BoardError::PlanConflict(
                "The card cannot start a planning attempt.".into(),
            ));
        }
        let plan = card
            .plan
            .get_or_insert(CardPlan {
                state: State::Planning,
                revision: 0,
                draft: None,
                comment: None,
                approval_comment: None,
                session_id: None,
                recipe_gate: None,
            })
            .clone();
        Self::save(&tx, &card)?;
        Self::event(&tx, &card.id, "plan.started", &attempt.id)?;
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }

    pub(crate) fn finish_plan(
        &self,
        attempt_id: &str,
        session: &str,
        draft: Draft,
        outcome: &str,
    ) -> Result<CardStatus, BoardError> {
        self.finish_plan_in(attempt_id, Some(session), draft, outcome, None)
    }

    pub(crate) fn finish_recipe_gate(
        &self,
        attempt_id: &str,
        gate: &str,
        draft: Draft,
        outcome: &str,
    ) -> Result<CardStatus, BoardError> {
        self.finish_plan_in(attempt_id, None, draft, outcome, Some(gate))
    }

    fn finish_plan_in(
        &self,
        attempt_id: &str,
        session: Option<&str>,
        draft: Draft,
        outcome: &str,
        gate: Option<&str>,
    ) -> Result<CardStatus, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut attempt = owned_attempt(&tx, attempt_id)?;
        let mut card = Self::card_in(&tx, &attempt.card_id)?;
        if let Some(gate) = gate.filter(|_| card.recipe.is_some()) {
            card.plan = Some(CardPlan {
                state: State::Planning,
                revision: card.plan.as_ref().map_or(0, |plan| plan.revision),
                draft: None,
                comment: None,
                approval_comment: None,
                session_id: None,
                recipe_gate: Some(gate.into()),
            });
        }
        let plan = card
            .plan
            .as_mut()
            .filter(|plan| plan.state == State::Planning)
            .filter(|_| card.status == CardStatus::Running)
            .ok_or_else(|| BoardError::PlanConflict("The card is not planning.".into()))?;
        plan.state = State::Ready;
        plan.revision += 1;
        plan.draft = Some(draft);
        plan.session_id = session.map(str::to_owned);
        record(&tx, &card.id, "plan.ready", plan)?;
        attempt.finished_at = Some(Utc::now());
        let payload =
            serde_json::to_string(&attempt).map_err(|err| BoardError::Corrupt(err.to_string()))?;
        tx.execute(
            "UPDATE attempts SET status = 'finished', payload = ?1 WHERE id = ?2",
            params![payload, attempt_id],
        )
        .map_err(board_io)?;
        Self::event(&tx, &card.id, "attempt.run_outcome", outcome)?;
        card.status = CardStatus::PlanReady;
        Self::save(&tx, &card)?;
        if gate.is_none() {
            crate::card_run_lifecycle::close_in(
                &tx,
                attempt_id,
                crate::card_run_lifecycle::Exit::PlanReady,
                card.status,
            )?;
        }
        tx.commit().map_err(board_io)?;
        Ok(card.status)
    }

    pub(crate) fn change_plan(
        &self,
        id: &str,
        revision: u64,
        change: Change,
        hold: bool,
    ) -> Result<CardPlan, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, id)?;
        let plan = card
            .plan
            .as_mut()
            .filter(|plan| plan.state == State::Ready && plan.revision == revision)
            .filter(|_| card.status == CardStatus::PlanReady)
            .ok_or_else(|| {
                BoardError::PlanConflict(
                    "The plan changed or is no longer waiting for review. Reload it and try again."
                        .into(),
                )
            })?;
        let kind = match change {
            Change::Edit(draft) => {
                if plan.recipe_gate.is_some() {
                    return Err(BoardError::PlanConflict(
                        "Edit the recipe and create a new run to change these steps.".into(),
                    ));
                }
                draft.validate().map_err(BoardError::Io)?;
                plan.draft = Some(draft);
                "plan.edited"
            }
            Change::Approve(comment) => {
                let comment = comment
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty());
                if comment.is_some_and(|text| text.len() > 2048 || text.contains('\0')) {
                    return Err(BoardError::Io(
                        "Use at most 2048 bytes for an approval comment.".into(),
                    ));
                }
                plan.state = State::Approved;
                plan.approval_comment = comment.map(str::to_owned);
                "plan.approved"
            }
            Change::Reject(comment) => {
                let comment = comment.trim();
                if comment.is_empty() || comment.len() > 2048 || comment.contains('\0') {
                    return Err(BoardError::Io(
                        "Give a rejection comment of 1 to 2048 bytes.".into(),
                    ));
                }
                plan.state = State::Planning;
                plan.comment = Some(comment.into());
                "plan.rejected"
            }
        };
        plan.revision += 1;
        let plan = plan.clone();
        if plan.state != State::Ready {
            card.status = if plan.state == State::Planning && plan.recipe_gate.is_some() {
                CardStatus::Canceled
            } else {
                CardStatus::Ready
            };
        }
        Self::save(&tx, &card)?;
        record(&tx, id, kind, &plan)?;
        // "Approve plan only": hold the card in the same transaction, so the
        // sweep cannot see it Ready and unheld.
        if hold && kind == "plan.approved" {
            Self::hold_in(&tx, id)?;
        }
        tx.commit().map_err(board_io)?;
        Ok(plan)
    }
}
