# Concepts: Cards and the Board

A card is Entropy's unit of work. The board stores the goal, acceptance checks, priority, labels, status, attempts, comments, and event history.

1. Create or inspect a card. This records work but does not start an attempt. Expected result: the card appears in its project.
2. Move the card only through an action that the controller allows. The available actions depend on its current state and policy. Expected result: the controller records an accepted move in card history.
3. Move eligible work to `ready`. When dispatched, the card gets an attempt and the controller starts the card owner's agent.
4. Review the card's current state and its attempt history separately. A card can move after an attempt ends. Expected result: the board shows its current state, while history shows earlier work.

The controller defines these card statuses: `draft`, `ready`, `running`, `plan_ready`, `paused`, `blocked`, `review`, `done`, `canceled`, `triage`, `todo`, and `archived`. Not every status can move to every other status. The controller checks each requested move.

To discard an idle Draft, Triage, or Todo card, select **Cancel card** or **Archive card** in **Workflow**, then confirm. Do not move the card to Ready first. If the card is a delegated child with no deliverable, open its parent to manage the delegation instead. If automatic triage split the work, you cannot close an early-phase child while the tracker waits for the split to finish. A handoff from an earlier attempt does not close a requeued child. The split tracker must reach Done before it can be archived. The CLI has `cancel-card --dir <state-dir> --card <id>` and `archive-card --dir <state-dir> --card <id>`.

A dependency can prevent a card from becoming eligible. A `done` or `archived` parent satisfies a dependency. The board history records changes and comments. A missing required check remains `not_run`; it does not count as passed.

## Reading the board

Opening the board reads cards and planned decisions from one snapshot. It changes nothing. It does not promote cards, start attempts, or write events. If a read fails, the panel reports that the board is unavailable. It never shows an empty board for a failed read.

Promotion happens only on explicit dispatch paths. A scheduler or an auto-dispatch run promotes eligible cards and starts attempts.

## Automatic triage and review

Auto-dispatch includes automatic triage. To change these settings for
the open project, go to **Control Center > Project workflow**.

1. In **Adversarial reviewer**, select an active specialist with a named
   agent and save it. Use a reviewer different from the implementation
   agent. Configure a model or route for the reviewer.
2. To stop automatic triage, first turn off **Auto-dispatch**. Then clear
   **Enable automatic triage** and save. When enabled, the planner can specify one Todo, create linked
   Todos, or request clarification. It does not edit files.
3. Open the card's **Overview** to see the triage result and any linked
   cards. Open **Workflow** to see the review record and follow-up work.

Auto-dispatch starts Ready cards without a reviewer; a finished card then goes
to Review for you. A triaged card runs the reviewer flow only when the project
has an approved reviewer. Automatic workers must follow project policy. If the reviewer profile or its agent changes, an administrator must
confirm the reviewer again. Sign-off does not replace required publication
checks. If automatic review cannot finish, inspect the card and use the
manual review controls.

For a card already in **Review**, open **Workflow**. Expand **Candidate
diff** to inspect the patch or add inline comments. Collapse it to reach
the decision controls. To ask the configured reviewer to check the current
verified candidate, select **Run review** and confirm. This does not start
a new implementation attempt.

The controller applies the reviewer's decision. Approval can complete the
card or request publication, including auto-merge if the project permits it.
When the reviewer requests changes, Entropy returns the card to **Ready**.
The next worker brief includes the rationale and all findings. With automatic
dispatch, the worker starts from the verified candidate when a slot is free.
If rework fails with a transient block, correct the cause and select
**Unblock**. When the card returns to **Ready**, automatic dispatch can start
one new attempt from the same verified candidate with the original feedback.
The failed-attempt limit still applies.
If a rework cannot start, the card becomes **Blocked** with the reason, and
you receive a notification.
Correct the cause and select **Unblock**. A rework that did not start does
not count toward the automatic rework limit.
Open review comments or the automatic rework limit can require an operator
instead. Check
**Adversarial review records** for the result before you take further action.

If the reviewer finishes without a verdict, check **Previous review** for
the reason. To send a new request for the same candidate, select **Retry
review**, then **Confirm and apply verdict**. The provider can charge for
both requests. Entropy keeps both records. You must confirm any credential
exception again. You cannot retry a review that is still running or has a
verdict.

If the patch contains text that looks like a credential, the controller
can stop the review before it sends the patch. Inspect the listed files
and diff lines in **Candidate diff**. If every match is fake test data,
check the provider and model, select the acknowledgment, and select
**Review once**. This sends the full patch without redaction, even to a
hosted provider, and applies the verdict. The controller records who
approved the exception. It does not change future reviews.

Only an operator or higher can confirm. If any match could be a real
credential, cancel. The exception does not apply to known secrets,
reviewer instructions, or automatic runs.

In a patch-only project, a prerequisite can reach Done before its patch
lands. A dependent child waits until Entropy can verify the prerequisite
change in the Git base for that child. Entropy does not apply the patch
for you.

## Automatic retry of blocked cards

A project can retry some failed cards without you. The setting is
`auto_retry` in the project settings API. It is off by default, and it works
only while **Auto-dispatch** is on. It applies to failures that occur after
you turn it on.

Entropy retries a card only when a check ran to the end and failed, or when
the worker reached the project model turn limit. It waits 2 minutes after the
first failure and 10 minutes after the second. Later waits are 30 minutes.
The new attempt receives the error and the check output of the earlier ones.

The attempt limit of the card (3 by default) stops the series. With the
default limit, a card gets at most two automatic retries. You get one
notification, **Automatic retry**, when a series starts. If all attempts
fail, you get the **Circuit breaker** notification and the card stays
**Blocked**.

Entropy never retries a request or tool effect whose result is unknown. It
also leaves provider errors, denied writes, permission errors, spending
pauses, rework, your own blocks, cards on hold and stopped sessions for you.

Entropy also leaves a card for you when its check failed and the disk was
almost full.

## A failed run that stays Running

A run without the Required sandbox can leave a background process. If such a
run fails while a process still works in its directory, the card stays
**Running**. You receive the notification **Running card needs a release**.
End the process, then release the card.

## Routing cards to specialists

Every card has one owner profile. New cards get the General profile. A
specialist profile can take ownership of matching cards instead. This opt-in
is per profile. It is off by default.

To set it up, open **Control Center > Profiles** and edit the specialist:

1. Select a named default agent. Do not select the orchestrator.
2. Describe the tasks this specialist handles. The controller uses this
   description when rules do not give one clear match.
3. Turn on **Assign cards automatically**.
4. Add rules for work with clear markers. Rules are optional.

Enter one rule per line. You can add up to 32 rules, and each rule can be up
to 120 bytes.

- A plain rule matches a whole phrase in the card title, body, spec, or
  acceptance checks. Entropy ignores case.
- `label:support` requires that exact label on the card.
- `project:Loom` requires that exact project name.
- `path:web/src/` matches a path prefix in the card text.

One matching rule is enough. Entropy joins rules with OR.

To require a specialist, check **Require a specialist for matching cards**
for that profile. A card that matches a required rule must go to that
specialist. If the controller cannot run the specialist, it holds the card.

When the controller dispatches a card, it selects an owner in this order:

1. Exactly one required rule matches: the card goes to that specialist.
2. Exactly one optional rule matches: the card goes to that specialist.
3. Otherwise, the configured triage model reads the card and the profile
   descriptions. It selects one specialist. If the choice is unclear, the
   card goes to General.

Routing never overrides an explicit owner selection, even for General. The
project's automatic reviewer never receives cards through routing.

For example, in the Loom project an operator configures two specialists:

- Frontend has a named frontend agent and the optional rule UI.
- Accelerator has a named kernel agent and the required rule loom kernel.

Then:

- A card titled "Improve the UI layout" matches one optional rule. It goes
  to the frontend specialist.
- A card titled "Build the Loom kernel" matches one required rule. It goes
  to the kernel specialist and never falls back to General.
- A card titled "Fix the UI" also matches the UI rule. But the operator set
  its owner to General by hand. Routing leaves the card with General.

Routing gives one card to one specialist. Automatic triage splits work only
into independent specialties. Coupled steps stay on one card.

## Two plan workflows

The product has two kinds of plans. They store different data.

- **Knowledge plans** (Intelligence > Knowledge, Plans tab) are handwritten documents. You write the Markdown, propose it for review, and decide each revision. The controller records every review decision. A Knowledge plan never creates cards.
- **Work plans** (Work > Plans) are plan artifacts that a planner agent drafts from your source prompt. You review each revision. When the plan is approved, you can preview its card graph and then generate it. Generation writes one Draft card per step. Moving a generated card from Draft to Ready stays an explicit move you make.

In Knowledge, select **Write a plan**, then **Create plan** to save your Markdown. In Work, select **Draft a plan with agents**, then **Create and draft** to start an agent run.

The web panel loads card identifiers from the controller. It does not ask you to type an ID. For the workflow details, see [the kanban guide](https://github.com/Quat3rnion/entropy/blob/main/docs/kanban-workflow.md) and [ADR 0003](https://github.com/Quat3rnion/entropy/blob/main/docs/adr/0003-controller-owns-route-roles-and-card-moves.md).
