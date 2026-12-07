# FAQ

## Does creating a card start an agent?

No. Creating or viewing a card does not start a run. Move eligible work to Ready. If auto-dispatch is on (the default), the controller then starts the card itself when capacity allows. You can also select **Dispatch** to start work in the project, or **Run automatically** to target one card. The controller uses the card owner's agent when capacity, dependencies, and project policy allow it.

## Does a healthy controller mean worker runs are ready?

No. The health response checks the controller. Worker isolation can still be unavailable because the host or outer container blocks Bubblewrap.

## Does `not_run` mean a check passed?

No. It means the check has no recorded run result. Treat it as missing evidence.

## Can an agent approve or publish its own work?

No. Board tools do not let agents complete a card or approve a review. Review approval and publication are separate controller operations.

## Does event-log memory replace classic memory?

No. Classic memory stays the default. Event recording is a separate controller setting, and an operator selects event-log memory for a profile.

## Does self-managed context edit the transcript?

No. It changes a run's working context. The saved transcript and event log remain unchanged. The turn meter and self-managed context are off by default.

## Can Android run models on the phone?

No. Android local mode uses a remote model provider. It cannot run local shell or check tools.

## Can I switch a controller from SQLite to SurrealDB later?

No. The controller refuses a backend change on existing state. This release has no storage migration tool.

## Is v0.1.0 ready for every production workflow?

The release is a pre-release for evaluation. The M8.4 release gate remains open, and [Known Gaps](Known-Gaps) lists the unqualified checks.

For detailed procedures, see [Getting Started](Getting-Started), [Install](Install), and the linked [release notes](https://github.com/Quat3rnion/entropy/blob/main/docs/release-notes/v0.1.0.md).
