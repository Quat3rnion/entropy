# Concepts: Cards and the Board

A card is Entropy's unit of work. The board stores the goal, acceptance checks, priority, labels, status, attempts, comments, and event history.

1. Create or inspect a card. This records work but does not start an attempt. Expected result: the card appears in its project.
2. Move the card only through an action that the controller allows. The available actions depend on its current state and policy. Expected result: the controller records an accepted move in card history.
3. Move eligible work to `ready`. The dispatcher can then reserve the card and assign a worker. Expected result: a later run records an attempt.
4. Review the card's current state and its attempt history separately. A card can move after an attempt ends. Expected result: the board shows its current state, while history shows earlier work.

The controller defines these card statuses: `draft`, `ready`, `running`, `plan_ready`, `paused`, `blocked`, `review`, `done`, `canceled`, `triage`, `todo`, and `archived`. Not every status can move to every other status. The controller checks each requested move.

A dependency can prevent a card from becoming eligible. A `done` or `archived` parent satisfies a dependency. The board history records changes and comments. A missing required check remains `not_run`; it does not count as passed.

The web panel loads card identifiers from the controller. It does not ask you to type an ID. For the workflow details, see [the kanban guide](https://github.com/Quat3rnion/entropy/blob/main/docs/kanban-workflow.md) and [ADR 0003](https://github.com/Quat3rnion/entropy/blob/main/docs/adr/0003-controller-owns-route-roles-and-card-moves.md).
