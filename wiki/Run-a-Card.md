# Run a Card

Use one card for one unit of work. Write a goal and checks that the operator can inspect.

1. Create a card in the correct project. Add a clear goal and acceptance checks. Expected result: the card appears on that project's board.
2. Review the agent, model route, tool policy, project network rules, and worker sandbox. Expected result: the run has the required tools and a usable model, without broader authority than needed.
3. Move the card to Ready when it is safe to dispatch. Expected result: the dispatcher can reserve the card when a worker slot is available.
4. Watch the run and wait for its terminal handoff. Expected result: the attempt completes, requests review, or blocks with a reason.
5. Open the card activity and inspect the result, files, and checks. Expected result: each check has evidence or shows `not_run`.
6. Reconcile any uncertain external effect before you resume or retry work. Expected result: no unknown effect is repeated on assumption.

Creating or viewing a card does not start it. A Ready card can still wait for capacity, dependencies, provider availability, or a worker sandbox. A healthy controller listener does not prove that worker isolation is ready.

Do not treat a missing check as success. Inspect the transcript and patch, then use [Review and Publish](Review-and-Publish) if the attempt is ready for review.

See [Cards and the Board](Concepts-Cards-and-the-Board), [Card Run Lifecycle](Concepts-Card-Run-Lifecycle), and the [kanban workflow guide](https://github.com/Quat3rnion/entropy/blob/main/docs/kanban-workflow.md).
