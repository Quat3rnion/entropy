# Run a Card

Use one card for one unit of work. Write a goal and checks that the operator can inspect.

1. Create a card in the correct project. Add a clear goal and acceptance checks. Expected result: the card appears on that project's board.
2. Review the agent, model route, tool policy, project network rules, and worker sandbox. Expected result: the run has the required tools and a usable model, without broader authority than needed.
3. Move the card to Ready when it is safe to dispatch. Select **Dispatch** to start eligible cards in the project, or **Run automatically** to start only this card.
4. Watch the run and wait for its terminal handoff. Expected result: the attempt completes, requests review, or blocks with a reason.
5. Open the card activity and inspect the result, files, and checks. Expected result: each check has evidence or shows `not_run`.
6. Reconcile any uncertain external effect before you resume or retry work. Expected result: no unknown effect is repeated on assumption.

Creating or viewing a card does not start it. The controller runs dispatched work with the card owner's configured agent. A Ready card can still wait for capacity, dependencies, provider availability, or a worker sandbox. A healthy controller listener does not prove that worker isolation is ready.

Do not treat a missing check as success. Inspect the transcript and patch, then use [Review and Publish](Review-and-Publish) if the attempt is ready for review.

## Restore a workstation

On a Linux controller, open **Workstations** in the project. Use **Take snapshot** to save the agent's home and overlay. Use **View snapshots** to see the snapshot IDs, dates, sizes, and scope. When sign-in is on, these actions require Admin or Owner.

Select **Restore snapshot** on the correct row. Confirm only if you want to replace the current home and overlay. The restore does not change the project checkout or saved terminal state. If the workstation is in use, wait for its runs and commands to finish. If the controller reports an unfinished restore, ask the controller host administrator to inspect it before you try again.

API clients can list metadata at `GET /api/workstations/{project}/{agent}/snapshots`. To restore, send `POST /api/workstations/{project}/{agent}/snapshots/restore` with the snapshot ID and a request UUID:

```json
{"id":"ws-92e84450-f4ce-432f-8bdb-c5f4c3380e98","request_id":"39abd123-1281-43a3-9c18-88d7ac71045a"}
```

Use one UUID per confirmed restore. The controller does not run a recorded request again. Snapshots from before this feature have no workstation record and do not appear in the list.

See [Cards and the Board](Concepts-Cards-and-the-Board), [Card Run Lifecycle](Concepts-Card-Run-Lifecycle), and the [kanban workflow guide](https://github.com/Quat3rnion/entropy/blob/main/docs/kanban-workflow.md).
