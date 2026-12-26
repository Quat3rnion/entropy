# Run a Card

Use one card for one unit of work. Write a goal and checks that the operator can inspect.

1. Create a card in the correct project. Add a clear goal and acceptance checks. Expected result: the card appears on that project's board.
2. Review the agent, model route, tool policy, project network rules, and worker sandbox. Expected result: the run has the required tools and a usable model, without broader authority than needed.
3. Move the card to Ready when it is safe to dispatch. If auto-dispatch is on (the default), the controller starts the card by itself. You can also select **Dispatch** to start eligible cards in the project, or **Run automatically** to start only this card.
4. Watch the run and wait for its terminal handoff. Expected result: the attempt completes, requests review, or blocks with a reason.
5. Open the card activity and inspect the result, files, and checks. Expected result: each check has evidence or shows `not_run`.
6. Reconcile any uncertain external effect before you resume or retry work. Expected result: no unknown effect is repeated on assumption.

Creating or viewing a card does not start it. The controller runs dispatched work with the card owner's configured agent. A Ready card can still wait for capacity, dependencies, provider availability, or a worker sandbox. A healthy controller listener does not prove that worker isolation is ready.

In **Execution**, the live run, thinking blocks, and transcript scroll to the latest output. Scroll up in a section to read earlier text. Scroll back to the bottom to follow new output again.

Do not treat a missing check as success. Inspect the transcript and patch, then use [Review and Publish](Review-and-Publish) if the attempt is ready for review.

Open **Review → Checks → Build logs** to inspect verification output. Select
the attempt and phase. The preview shows the end of the log. Select **Show
full output** to read the complete redacted log, then **Collapse output** to
return to the preview. Older attempts can have no saved log.

For implementation requests and reviewer rework, a proposed edit is not an
applied edit. If the worker only describes a change, Entropy asks it once to
apply the change in the same run. If the worker still makes no edits, the
card moves to **Blocked**. If no editing tool is available, check the agent
and project permissions. Rework uses `attributed_edit` without shell access.
The controller runs the checks.

If the requested behavior already exists, the worker can cite a source line
it read and explain why no change is necessary. The card goes to **Review**
for a person to check. Entropy does not mark tests as passed or create a
patch for automatic approval.

A worker that did the request with commands and changed no file, for example
server administration, can report what it ran after that one request. The
card goes to **Review** in the same way.

## When the worker waits for you

The worker asks a question, or ends with `BLOCKED:` and the action that you
must do. The card moves to **Blocked** with that text, and you get one
notification. No check runs. Do the action, then answer the question. The
card returns to **Ready**, and the next run gets your answer.

While a card runs its check, the board and the card show **Checking** and the
command.

## Turn auto-dispatch off

Auto-dispatch is on by default for every project, also for projects that existed before it. The controller checks Ready cards in the background. It starts each card that can run, manual or triaged, while capacity allows. It starts cards with a higher priority first, and then older cards first. A card still waits for its dependencies, a free checkout, spending limits, provider policy, and a free model slot. The controller does not start a card that has an open question, a recipe, an active best-of run, or a review that is not finished. It stops at the retry limit of the card (3 failed runs by default).

You do not need an approved reviewer. Without one, a finished card goes to Review for you. With one, the reviewer flow runs for triaged cards.

To start cards only by hand, open **Settings**, then **Project workflow**, then **Auto-dispatch**. Clear **Start Ready cards automatically** and save. When sign-in is on, you need the Admin or Owner role. A card with the older per-card **auto run** override still starts when auto-dispatch is off.

A Todo card becomes Ready when its dependencies are done, and auto-dispatch then starts it. Auto-dispatch skips an offline project, because an offline project does not run models, and a local-only project that has no enabled local provider; it shows a notification that says why. If you release a running card, or approve a plan with **Approve plan only**, the card is on hold. The card shows "On hold: start it with Run", and auto-dispatch does not start it until you run it.

## Set a run budget

Each project has a run budget for card runs. Open **Settings**, then **Project workflow**, then **Run budget**. When sign-in is on, you need the Admin or Owner role to change it.

Select **Unlimited card runs** and save to remove the turn, time and cost limits for each new card run. The controller keeps your saved limits. Clear the checkbox to use them again.

To change one card, open **Overview > Advanced options > Card run budget**. Select **Inherit project**, **Unlimited** or **Use saved limits**. Then select **Save card run budget**. You can still stop an unlimited run. Separate spending limits and the failed-attempt limit still apply.

- **Model turns**: the most model turns that one card run can use. The default is 200.
- **Minutes**: the most time that one card run can take. Leave it blank to not use it.
- **Cost (USD)**: the most recorded spend that one card run can reach. Leave it blank to not use it.

A card run stops when it reaches the first limit that you set. The block reason names the limit and its value, for example `stopped after 200 model turns (project limit)`, `stopped after 45 minutes (project time limit)`, or `stopped at $5.00 (project cost limit)`. The time limit also stops a long tool call or model wait. Planner and editor phases share the turn limit of the run.

The output limit for one reply is separate from the run budget. For a model
with a known context window, Entropy requests one eighth of the window
for a reply, with a minimum of 4,096 and a maximum of 16,384 tokens. If the
window is unknown, Entropy requests 4,096 tokens. The provider can set a lower
limit.

If the provider reports that it cut off a reply at the output limit, the
worker continues in the same run. Entropy does not execute tool calls from
the cut-off reply. Each continuation counts as a model turn. After three
consecutive cutoffs, the worker stops and reports the output limit.

The cost limit uses the recorded spend of the attempt. If a model has no price, its cost is unknown. The controller does not count that cost as zero. It stops a run that has a cost limit and says that the model has no price. Add a price for the model, or remove the cost limit.

The card budget also applies to recipe cards. Subagents share the turn count and deadline of the card run. Scheduled prompts still use the saved limits. Chat has no turn, time, or cost limit; use **Stop** to end a chat turn. Subagents that a chat starts have no limit. Goals keep their own heartbeat limit. The project spending limits are a separate control and still apply to chat and card runs.

## Approve a sandbox tool

On Linux, an agent that has `request_install` can ask for an exact version
of a missing tool. Check the project, workstation, source, version and reason
before you approve. A child agent can share the parent workstation. The
workstation in the request is the destination.

Approve only a tool you trust. A public package can have dependencies.
An installed program can read files that the agent can read when it runs.
Approval covers one request. It does not give the agent network access or
install software on the host. A denial or an expired request installs nothing.

The agent waits for your decision without reserving a build slot for the
install. After approval, the controller checks the request again. If the
install succeeds, the agent receives the path in its persistent home. It
must use that path in its sandbox commands. The project checkout and the
host `PATH` do not change.

For example, if a browser test needs Chromium, request `"source": "playwright"`,
name `chromium-headless-shell`, and the revision in the project's pinned
`playwright-core/browsers.json`. Use `PLAYWRIGHT_BROWSERS_PATH="$install_root"`
with the returned install root for the browser test. An approved install is not a
test result. Run the test again.

## Workstation limits

A workstation overlay holds at most 100,000 entries, and the agent gets a warning at 80,000. The controller does not keep the installs of a run that takes the overlay over the limit. If the overlay is already over the limit, an Admin or Owner must reset it on the **Workstations** page.

## Restore a workstation

On a Linux controller, open **Workstations** in the project. Use **Take snapshot** to save the agent's home and overlay. Use **View snapshots** to see the snapshot IDs, dates, sizes, and scope. When sign-in is on, these actions require Admin or Owner.

Select **Restore snapshot** on the correct row. Confirm only if you want to replace the current home and overlay. The restore does not change the project checkout or saved terminal state. If the workstation is in use, wait for its runs and commands to finish. If the controller reports an unfinished restore, ask the controller host administrator to inspect it before you try again.

API clients can list metadata at `GET /api/workstations/{project}/{agent}/snapshots`. To restore, send `POST /api/workstations/{project}/{agent}/snapshots/restore` with the snapshot ID and a request UUID:

```json
{"id":"ws-92e84450-f4ce-432f-8bdb-c5f4c3380e98","request_id":"39abd123-1281-43a3-9c18-88d7ac71045a"}
```

Use one UUID per confirmed restore. The controller does not run a recorded request again. Snapshots from before this feature have no workstation record and do not appear in the list.

See [Cards and the Board](Concepts-Cards-and-the-Board), [Card Run Lifecycle](Concepts-Card-Run-Lifecycle), and the [kanban workflow guide](https://github.com/Quat3rnion/entropy/blob/main/docs/kanban-workflow.md).

## When the agent needs root

The agent asks with a root request. The card shows **Waiting for you: root on** and the machine name, and you get one notification.

1. Turn on sign-in and sign in as Admin or Owner. Without sign-in an agent cannot ask for root. Expected result: the actions on the request are available.
2. Read the machine, the script, the reason, the undo text and the files. Expected result: you know what runs as root.
3. Enter the sudo password if the view asks for it, scroll the script to its end, then select **Run as root**. Or select **Decline**, write a note to the agent and select **Send decline**. Expected result: the script runs one time, or nothing runs.
4. If the run waited, the card returns to Ready. Start it. Expected result: the agent gets the exit code and the output, or your note.

Entropy takes a password only on the computer that runs it, or over HTTPS.

Type a password only if you trust the login account of the target. Software that runs as that account can catch it.

For a machine that agents use often, use a key-only root login instead. Each run still needs your approval. On the machine:

    # /etc/ssh/sshd_config.d/root-key.conf
    PermitRootLogin prohibit-password

Add the public key to /root/.ssh/authorized_keys and ask for the target root@host with that identity file.

For one fixed task without approval, a narrow sudo rule is possible. The script and its directory must belong to root:

    # /etc/sudoers.d/deploy (edit with visudo -f)
    deploy ALL=(root) NOPASSWD: /usr/local/sbin/restart-app ""

With the sandbox off, agents run as the same user as Entropy. This protects against mistakes, not against software that attacks your account. See [Controller and Trust](Concepts-Controller-and-Trust).
