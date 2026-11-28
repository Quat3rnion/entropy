//! Deterministic dispatch: Ready authorizes work, finished dependencies and
//! free capacity make a card eligible. Highest priority wins, oldest Ready
//! card wins a tie, and one attempt is reserved atomically per dispatch.

use crate::board::{Attempt, Board, BoardError, Card, CardStatus};
use chrono::Utc;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    NotReady(CardStatus),
    UnfinishedDependencies(Vec<String>),
    AlreadyRunning,
    CapacityFull { active: usize, capacity: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Reserved { card_id: String, attempt_id: String },
    Waiting { card_id: String, reason: WaitReason },
}

impl Decision {
    pub fn card_id(&self) -> &str {
        match self {
            Self::Reserved { card_id, .. } => card_id,
            Self::Waiting { card_id, .. } => card_id,
        }
    }
}

pub struct Dispatcher {
    pub board: Arc<Board>,
    pub capacity: usize,
    gate: Mutex<()>,
}

impl Dispatcher {
    pub fn new(board: Arc<Board>, capacity: usize) -> Self {
        Self {
            board,
            capacity,
            gate: Mutex::new(()),
        }
    }

    /// Explain the decision for every card, including why each one waits.
    pub fn plan(&self, project_id: &str) -> Result<Vec<Decision>, BoardError> {
        let cards = self.board.cards(project_id)?;
        let active = cards
            .iter()
            .filter(|c| c.status == CardStatus::Running)
            .count();
        let by_id: std::collections::HashMap<&str, &Card> =
            cards.iter().map(|c| (c.id.as_str(), c)).collect();
        let mut reserved = 0usize;
        let mut decisions = Vec::new();

        for card in &cards {
            if card.status != CardStatus::Ready {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::NotReady(card.status),
                });
                continue;
            }
            let unfinished: Vec<String> = card
                .dependencies
                .iter()
                .filter(|dep| {
                    by_id
                        .get(dep.as_str())
                        .map(|c| c.status != CardStatus::Done)
                        .unwrap_or(true)
                })
                .cloned()
                .collect();
            if !unfinished.is_empty() {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::UnfinishedDependencies(unfinished),
                });
                continue;
            }
            if !self.board.attempts(&card.id)?.is_empty() {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::AlreadyRunning,
                });
                continue;
            }
            if active + reserved >= self.capacity {
                decisions.push(Decision::Waiting {
                    card_id: card.id.clone(),
                    reason: WaitReason::CapacityFull {
                        active,
                        capacity: self.capacity,
                    },
                });
                continue;
            }
            reserved += 1;
            decisions.push(Decision::Reserved {
                card_id: card.id.clone(),
                attempt_id: format!("attempt-{}", Uuid::new_v4()),
            });
        }
        Ok(decisions)
    }

    /// Atomically reserve the planned attempts and move their cards to
    /// Running. A second concurrent dispatch cannot win the same card.
    pub fn dispatch(&self, project_id: &str) -> Result<Vec<Attempt>, BoardError> {
        let _gate = self
            .gate
            .lock()
            .map_err(|e| BoardError::Io(format!("dispatch lock: {e}")))?;
        let decisions = self.plan(project_id)?;
        let mut attempts = Vec::new();
        for decision in decisions {
            if let Decision::Reserved {
                card_id,
                attempt_id,
            } = decision
            {
                let attempt = Attempt {
                    id: attempt_id,
                    card_id: card_id.clone(),
                    reserved_at: Utc::now(),
                    finished_at: None,
                };
                self.board.insert_attempt(&attempt)?;
                self.board.mark_running(&card_id)?;
                attempts.push(attempt);
            }
        }
        Ok(attempts)
    }
}
