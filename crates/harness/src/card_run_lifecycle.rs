//! Durable execution of a card attempt. Publication owns its own effects.

mod admission;
mod dispatch;
mod execute;
mod handoff;
mod service_proof;
#[cfg(test)]
pub(crate) use service_proof::with_test_host;
pub(crate) use service_proof::{prove_at_start, record_instance, settle_record, Host};
pub(crate) mod split_base;
mod ssh;
mod state;

pub(crate) use admission::{admit_request, permit};
mod checkout;
pub(crate) use checkout::{CheckoutGuard, CHECKOUT_BUSY};
pub(crate) use dispatch::AdmissionRefusal;
pub(crate) use execute::{
    consecutive_failures, resume_phase, run_sibling, CardStream, CardStreams, PhaseHandoff,
    PhoneRuns, QueuedPhase, SiblingRun,
};
pub use execute::{run_card, CardRunOutcome, CardRunPolicy};
pub(crate) use handoff::handoff_publication;
pub use ssh::SshBridge;
pub(crate) use state::{
    close_in, confined_in, directory_in, initialize, initialize_run_record, open_in,
    project_dispatch_failure_in, project_unknown_in, record_directory_in, record_session_in,
    session_in, start_in, weaken_in, Exit,
};

pub(crate) fn reconcile(controller: &crate::controller::Controller) -> Result<(), String> {
    state::reconcile(
        &controller.board,
        &controller.sessions,
        &controller.lifecycle,
    )
    .map_err(|error| error.to_string())
}
