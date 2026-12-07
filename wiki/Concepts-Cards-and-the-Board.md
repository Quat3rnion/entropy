# Concepts: Cards and the Board

A card is Entropy's unit of work. The board stores the goal, acceptance checks, priority, labels, status, attempts, comments, and event history.

1. Create or inspect a card. This records work but does not start an attempt. Expected result: the card appears in its project.
2. Move the card only through an action that the controller allows. The available actions depend on its current state and policy. Expected result: the controller records an accepted move in card history.
3. Move eligible work to `ready`. When dispatched, the card gets an attempt and the controller starts the card owner's agent.
4. Review the card's current state and its attempt history separately. A card can move after an attempt ends. Expected result: the board shows its current state, while history shows earlier work.

The controller defines these card statuses: `draft`, `ready`, `running`, `plan_ready`, `paused`, `blocked`, `review`, `done`, `canceled`, `triage`, `todo`, and `archived`. Not every status can move to every other status. The controller checks each requested move.

To discard an idle Draft, Triage, or Todo card, select **Cancel card** or **Archive card** in **Workflow**, then confirm. Do not move the card to Ready first. If the card is a delegated child with no deliverable, open its parent to manage the delegation instead. If automatic triage split the work, you cannot close an early-phase child while the tracker waits for the split to finish. A handoff from an earlier attempt does not close a requeued child. The split tracker must reach Done before it can be archived. The CLI has `cancel-card --dir <state-dir> --card <id>` and `archive-card --dir <state-dir> --card <id>`.

A dependency can prevent a card from becoming eligible. A `done` or `archived` parent satisfies a dependency. The board history records changes and comments. A missing required check remains `not_run`; it does not count as passed.

## Automatic triage and review

Automatic triage is on by default. An existing saved off setting stays
off. An administrator can configure one project in **Control Center >
Publication policy**.

1. In **Adversarial reviewer**, select an active specialist with a named
   agent and save it. Use a reviewer different from the implementation
   agent. Configure a model or route for the reviewer.
2. In **Automatic triage**, clear **Enable automatic triage** and save to
   opt out. When enabled, the planner can specify one Todo, create linked
   Todos, or request clarification. It does not edit files.
3. Open the card's **Overview** to see the triage result and any linked
   cards. Open **Workflow** to see the review record and follow-up work.

Auto-dispatch starts Ready cards without a reviewer; a finished card then goes
to Review for you. A triaged card runs the reviewer flow only when the project
has an approved reviewer. Automatic workers must follow project policy. If the reviewer profile or its agent changes, an administrator must
confirm the reviewer again. Sign-off does not replace required publication
checks. If automatic review cannot finish, inspect the card and use the
manual review controls.

In a patch-only project, a prerequisite can reach Done before its patch
lands. A dependent child waits until Entropy can verify the prerequisite
change in the Git base for that child. Entropy does not apply the patch
for you.

The web panel loads card identifiers from the controller. It does not ask you to type an ID. For the workflow details, see [the kanban guide](https://github.com/Quat3rnion/entropy/blob/main/docs/kanban-workflow.md) and [ADR 0003](https://github.com/Quat3rnion/entropy/blob/main/docs/adr/0003-controller-owns-route-roles-and-card-moves.md).
