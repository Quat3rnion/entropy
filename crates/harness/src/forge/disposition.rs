use super::ForgeOutcome;

#[derive(Clone, Copy)]
pub(crate) enum Context {
    Wait,
    Publication,
    Activity,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum CardChange {
    KeepWaiting,
    Resume(&'static str),
    NeedsInput,
    WaitOnChecks,
    CheckMergePolicy,
    Requeue,
    WaitOnReview(Option<&'static str>),
    TryMerge,
    Complete,
    Rework,
    Notify,
    Unreachable(&'static str),
}

/// The card disposition for each context and forge outcome. Callers enact it
/// using their existing ownership checks and transactions.
pub(crate) fn card_change(context: Context, outcome: &ForgeOutcome) -> CardChange {
    use CardChange::*;
    let [wait, publication, activity] = match outcome {
        ForgeOutcome::ChecksPending => [
            KeepWaiting,
            WaitOnChecks,
            Unreachable("activity does not observe the pending check rollup"),
        ],
        ForgeOutcome::ChecksPassed => [
            Resume("checks passed"),
            CheckMergePolicy,
            Unreachable("a completed activity check does not establish a passing rollup"),
        ],
        ForgeOutcome::ChecksFailed { .. } => [Resume("checks failed"), Requeue, Rework],
        ForgeOutcome::MergePending => [
            KeepWaiting,
            Unreachable("publication checks the rollup and reconciles a merge separately"),
            Unreachable("activity reports lifecycle events, not a pending merge"),
        ],
        ForgeOutcome::ReviewPending => [
            Unreachable("forge waits do not check approval"),
            WaitOnReview(None),
            Unreachable("activity reports review events, not pending review"),
        ],
        ForgeOutcome::Approved { .. } => [
            Unreachable("forge waits do not check approval"),
            TryMerge,
            Unreachable("an activity approval does not verify the approved head"),
        ],
        ForgeOutcome::ChangesRequested => [
            Unreachable("forge waits do not check approval"),
            WaitOnReview(None),
            Rework,
        ],
        ForgeOutcome::Merged { .. } => [Resume("merged"), Complete, Notify],
        ForgeOutcome::Closed => [NeedsInput, NeedsInput, Notify],
        ForgeOutcome::WaitingForMaintainer { reason } => [
            Unreachable("forge waits do not check publication policy"),
            WaitOnReview(Some(*reason)),
            Unreachable("activity does not check publication policy"),
        ],
    };
    match context {
        Context::Wait => wait,
        Context::Publication => publication,
        Context::Activity => activity,
    }
}
