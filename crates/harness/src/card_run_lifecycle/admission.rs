//! Spend admission at the existing request boundary.

use crate::agent::AgentError;
use crate::board::Card;
use crate::controller::Controller;
use crate::spending::RunSpend;
use chrono::{DateTime, Utc};
use std::time::Instant;

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(super) fn refresh_card(c: &Controller, card: &Card) -> Result<Option<String>, String> {
    if c.board.spending_block(&card.id).map_err(error)?.is_none() {
        return Ok(None);
    }
    crate::spending::refresh_pauses(c, &card.project_id)?;
    c.board.spending_block(&card.id).map_err(error)
}

pub(super) fn deadline(
    c: &Controller,
    card: &str,
    assignment: Option<&crate::delegation::AssignmentRecord>,
    started: Instant,
    budget: Option<crate::run_budget::RunBudget>,
) -> Result<Option<crate::subagents::Deadline>, String> {
    let delegated = assignment
        .map(|child| crate::delegation::prepare_budget(c, card, child))
        .transpose()?
        .flatten()
        .and_then(|left| started.checked_add(left))
        .map(crate::subagents::Deadline::card_budget);
    Ok(crate::subagents::Deadline::earliest(
        delegated,
        budget.and_then(|budget| budget.deadline(started)),
    ))
}

pub(super) fn record_elapsed(c: &Controller, card: &str, started: Instant) -> Result<(), String> {
    c.budgets
        .add_usage(
            card,
            &crate::budget::Usage {
                elapsed_secs: started.elapsed().as_secs(),
                cost: Some(0.0),
                ..Default::default()
            },
        )
        .map_err(error)
}

pub(crate) fn permit(
    c: &Controller,
    project: &str,
    card: Option<&str>,
    session: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(), AgentError> {
    if let Some(reason) =
        crate::spending::assess(c, project, card, session, now).map_err(AgentError::Tool)?
    {
        if let Some(card) = card.filter(|_| !reason.starts_with("Recipe budget ")) {
            if c.board
                .take_spending_grant(card)
                .map_err(error)
                .map_err(AgentError::Tool)?
            {
                return Ok(());
            }
        }
        return Err(AgentError::SpendingPaused(reason));
    }
    // A grant applies to the next request only, even if a reset or price
    // change made that request eligible in the meantime.
    if let Some(card) = card {
        c.board
            .take_spending_grant(card)
            .map_err(error)
            .map_err(AgentError::Tool)?;
    }
    Ok(())
}

pub(crate) fn admit_request(spend: &RunSpend<'_>) -> Result<(), AgentError> {
    if let Some((ledger, card)) = spend.call_budget {
        ledger.allow_model_call(card).map_err(AgentError::Tool)?;
    }
    permit(
        spend.controller,
        spend.project,
        spend.card,
        Some(spend.session),
        Utc::now(),
    )?;
    if let Some((ledger, card)) = spend.call_budget {
        ledger.charge_model_call(card).map_err(AgentError::Tool)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{BlockKind, CardStatus};
    use crate::spending::CardLimit;

    #[test]
    fn unlimited_card_has_no_time_stop_after_the_saved_minutes_elapse() {
        let c = Controller::open_fixture(&Controller::scratch("unlimited-deadline"), 1).unwrap();
        let mut settings = crate::sandbox::ProjectSettings {
            max_minutes: Some(1),
            ..Default::default()
        };
        let started = Instant::now() - std::time::Duration::from_secs(61);
        let effective = |settings: &crate::sandbox::ProjectSettings| {
            deadline(
                &c,
                "card",
                None,
                started,
                crate::run_budget::RunBudget::for_card(settings, None),
            )
            .unwrap()
        };
        assert!(effective(&settings).unwrap().reached());
        settings.unlimited_run_budget = true;
        assert!(effective(&settings).is_none());
    }

    #[test]
    fn admission_consumes_a_durable_grant_for_one_request_only() {
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("card-run-spend-{}", uuid::Uuid::new_v4()));
        let c = Controller::open_fixture(&dir, 1).unwrap();
        let project = c.board.create_project("Card run").unwrap();
        let card = c
            .board
            .create_card(&project.id, "Run", "Inspect", 1, &[])
            .unwrap();
        c.board.ready(&card.id).unwrap();
        c.board
            .save_card_spending(
                &card.id,
                &CardLimit {
                    limit_usd: Some(0.0),
                },
            )
            .unwrap();
        c.board
            .force_block(&card.id, BlockKind::SpendingLimit, "test limit")
            .unwrap();
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Blocked);
        assert!(c.board.resume_spending(&card.id, true).unwrap());
        drop(c);

        let c = Controller::open_fixture(&dir, 1).unwrap();
        permit(&c, &project.id, Some(&card.id), None, Utc::now()).unwrap();
        assert!(matches!(
            permit(&c, &project.id, Some(&card.id), None, Utc::now()),
            Err(AgentError::SpendingPaused(_))
        ));
        drop(c);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
