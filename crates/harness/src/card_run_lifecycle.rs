//! Durable execution of a card attempt. Publication owns its own effects.

mod admission;
mod dispatch;
mod execute;
mod handoff;
pub(crate) mod split_base;
mod state;

pub(crate) use admission::{admit_request, permit};
pub(crate) use execute::{
    consecutive_failures, resume_phase, run_card_background, run_sibling, CardStream, CardStreams,
    PhaseHandoff, PhoneRuns, QueuedPhase, SiblingRun,
};
pub use execute::{run_card, CardRunOutcome, CardRunPolicy};
pub(crate) use handoff::handoff_publication;
pub(crate) use state::{close_in, initialize, start_in, Exit};

pub(crate) fn reconcile(controller: &crate::controller::Controller) -> Result<(), String> {
    state::reconcile(
        &controller.board,
        &controller.sessions,
        &controller.lifecycle,
    )
    .map_err(|error| error.to_string())
}
