# Concepts: Cards and the Board

A card is Entropy's unit of work. The board stores the goal, acceptance checks, priority, labels, status, attempts, comments, and event history.

1. Create or inspect a card. This records work but does not start an attempt. Expected result: the card appears in its project.
2. Move the card only through an action that the controller allows. The available actions depend on its current state and policy. Expected result: the controller records an accepted move in card history.
3. Move eligible work to `ready`. When dispatched, the card gets an attempt and the controller starts the card owner's agent.
4. Review the card's current state and its attempt history separately. A card can move after an attempt ends. Expected result: the board shows its current state, while history shows earlier work.

The controller defines these card statuses: `draft`, `ready`, `running`, `plan_ready`, `paused`, `blocked`, `review`, `done`, `canceled`, `triage`, `todo`, and `archived`. Not every status can move to every other status. The controller checks each requested move.

To discard an idle Draft, Triage, or Todo card, select **Cancel card** or **Archive card** in **Workflow**, then confirm. Do not move the card to Ready first. If the card is a delegated child with no deliverable, open its parent to manage the delegation instead. If automatic triage split the work, you cannot close an early-phase child while the tracker waits for the split to finish. A handoff from an earlier attempt does not close a requeued child. The split tracker must reach Done before it can be archived. The CLI has `cancel-card --dir <state-dir> --card <id>` and `archive-card --dir <state-dir> --card <id>`.

A dependency can prevent a card from becoming eligible. A `done` or `archived` parent satisfies a dependency. The board history records changes and comments. A missing required check remains `not_run`; it does not count as passed.

## Experiment cards

An experiment tests one hypothesis on an existing card. Each contributor edits a separate variant. A new edit adds a snapshot. It does not change past measurements. A valid result of no improvement does not pass a speedup check.

Experiments are off by default. For the local CLI, set `ENTROPY_TOKEN` to your session token. Keep the token out of command arguments, chat and project files.

1. As an Owner, run `entropy experiment enable --dir <state-dir> --project <project>`.
2. Run `entropy experiment request --dir <state-dir> --project <project>` with one JSON object on standard input. For example: `{"op":"create","card":"<card>","hypothesis":"Remove single-row address calculations"}`.
3. Run `entropy experiment inspect --dir <state-dir> --project <project> --card <card>`. Check the hypothesis and the variant revisions. A missing measurement is not a pass.

To check historical results, use `entropy experiment import --dir <state-dir> --project <project> --card <card> --bundle <proof-dir>`. Supply the extracted directory that contains `SHA256SUMS`, not an archive file. Use the returned proof ID with `entropy experiment replay --dir <state-dir> --project <project> --card <card> --id <proof-id>`.

Replay checks the stored files and recomputes the results without executing the imported job. Archived results remain available for replay. An imported result cannot authorize publication.

To remove a hypothesis from a card, the project owner uses `{"op":"detach","card":"<card>"}`. A card with a winner or a run in progress cannot be detached. When a project turns experiments off, its records stay, but they do not block the approval or publication of a card. They apply again when the project turns experiments on.

The controller limits each record: 4 KiB for a hypothesis, comment or summary, 200 comments, 16 variants, 32 revisions for each variant, 256 KiB for a patch and 4 MiB for the whole record. A patch can change only files that exist. A variant name has at most 64 letters, digits, dots, underscores or hyphens. Comments and variants stop at 3 MiB, so that the owner can still approve and finish. To add a comment, you need the Operator role and a contributor or owner grant. The controller Owner needs no grant.

### Close an attempt that has no result

An attempt can end with an unknown outcome, for example after a controller restart or a lost connection. Entropy does not run it again. While it has no result, the card, its worker and the project stay locked.

- If the run was never sent to the worker, `{"op":"cancel","card":"<card>","id":"<attempt>"}` closes it.
- If the run was sent, the controller does not know whether the verifier still runs. Stop it on the worker or confirm that it ended. Then a controller Owner sends `{"op":"attempt_reconcile","card":"<card>","id":"<attempt>","evidence":"<what you checked>","verifier_stopped":true}`. The attempt is cancelled, its GPU time stays charged and its result cannot win.

A verifier can leave at most 256 files. Each name has at most 200 bytes, `report.json` at most 1 MiB, and each file and the total have the fleet limits. Symbolic links are not artifacts. An output over a limit ends the attempt as failed.

### Worker trust

The verifier is a program that you install and register by its SHA-256. It builds and runs the code of a variant. Treat that code as not trusted. The verifier is the only boundary around it: Entropy does not put the verifier in a sandbox.

- A local worker runs on the controller host, as the controller user. The verifier and the code that it measures can read the controller's state, which includes secrets. The controller Owner must accept this at registration with `"unconfined_local": true`. A local worker that was registered without this value does not start until the Owner registers it again. Put its verifiers in `<state-dir>/experiments/scratch/verifiers`. Create these directories with `install -d -m 700`: a worker refuses a root directory that other users can enter or write. The same applies to the directory of an SSH or outbound worker. A verifier must be a file inside the verifiers directory, not a link to another directory.
- An SSH worker runs as the SSH user of the pinned host. The code can read what that user can read. Use an account that has no access to the controller. Its default directory is `.local/state/entropy-fleet` in the home of that user. Set `"scratch"` in the worker record to use a different absolute path.
- An outbound worker runs as the user who starts it. Start it under an account that has no access to the controller. Give it the registered token in its environment, not as an argument. The worker help of the fleet command names the variable. The endpoint value in the registration and list output is the value for `--endpoint`. It is `unix:<state-dir>/experiments/fleet/inbound.sock`, and a long state directory path needs no other setting. A TCP endpoint is for a trusted network only.

The controller does not pass its environment to a worker, a help program or an SSH client.

#### Lease queue

A measurement needs a GPU that nothing else uses, and a host where no build runs. A `resource-queue` program can give these as two exclusive leases. Each worker needs a choice, or its registration is refused. Set `"queue"` in the worker record:

- an absolute path: the program on the worker host. It must work, or the attempt fails.
- `"search"`: find `resource-queue` on PATH or in `~/.local/bin` of the worker user.
- `"none"`: measure without external leases. The controller still runs only one measurement at a time on one registered worker. It does not stop other programs, or a second worker record for the same machine, from using the GPU.

Without `"queue"`, the worker uses the queue program of the fleet settings. For an SSH worker, that value is a path on the worker host. The fleet command accepts it only if the file also exists on the controller, so use `"queue"` for a path that exists only on the worker host. Start an outbound worker with `--queue` and the same choice. `entropy experiment fleet` shows the choice with `{"op":"list"}`.

### Offline AMD handbook

Use `experiment request` with `{"op":"handbook","target":"gfx1151","query":"LDS"}` to search without network access. Each result gives the source, revision and type of information. Add `"snapshot":"<snapshot>"` to search the version in an attempt's contract. Agents use `handbook_search` in projects that have experiments enabled.

The controller owner can run `entropy experiment handbook --dir <state-dir> --project <project>` with one JSON object on standard input. Use `{"op":"setup","kit":"/path/to/.opencode/skills","sdk_bin":"/path/to/.venv/bin"}` to import the Loom skills. Select a trusted SDK directory. Entropy reads the CLI help from that directory. It does not run scripts from the skills kit.

Use `experiment request` with `{"op":"check_command","argv":["loom-compile","--help"]}` to check CLI compatibility. This check does not authorize execution. Use the owner command with `{"op":"history"}` to list snapshots or `{"op":"rollback","snapshot":"<snapshot>"}` to restore a version and stop automatic updates.

### Agent tasks

Use `experiment request` for these operations. Set the provider policy before you approve a task. The controller does not select a different provider if the selected one fails.

1. Use `{"op":"providers","allowed":["<provider>"]}` to allow a configured provider. Use `{"op":"providers_view"}` to check the policy and credential status. Removing a provider cancels unused approvals for that provider.
2. For an authenticated provider, the controller must start with the external key `ENTROPY_SECRET_KEY`. Use `"op":"credential"` with the provider, scope and value on protected standard input. Do not put a credential in a command argument, log or card. Choose `"scope":"personal"` for your own credential or `"scope":"project"` for a shared credential. A null value removes it. Use `"scope":"none"` for providers that do not need authentication.
3. Approve the measurement contract with `"tools":["measure","agent","handbook"]` to permit agent runs and offline reference queries. Use `{"op":"agent_approve","card":"<card>","variant":"<variant>","revision":"<revision>","limits":{"provider":"<provider>","scope":"personal","turns":3,"micros":50000,"deadline":<unix-seconds>}}` with the deadline replaced by a Unix timestamp. The model budget is in millionths of a US dollar. The task deadline cannot exceed the contract deadline.
4. The variant author starts the task with `{"op":"agent_start","card":"<card>","id":"<task>"}`. Inspect the card to see the selected provider, task state and budget. To request cancellation, change the operation to `"op":"agent_cancel"`.

An unknown outcome keeps the reservation. Do not repeat the request. After an independent check, the controller owner can use `{"op":"agent_reconcile","card":"<card>","id":"<task>","evidence":"<reason>"}`. This closes the task as failed and retains its full cost against the card budget. If the process of the task is gone, the Owner can do this at once.

Open internet access can bypass the provider policy. It requires the project network permission, both `"shell"` and `"internet"` in the contract, and `"acknowledge_open_egress":true` in the task limits. It does not grant host access.

When the contract tools include `"analysis"`, the agent can read committed evidence. It receives an index of the card's imports and attempts first. It selects one run and one dispatch from that index. The controller returns only that selection. It does not pair trials or infer missing counters. Humans and agents consume the same evidence. Entropy marks this data untrusted.

### Codex and Antigravity accounts

Use a separate login for each personal or project account. Store it with the credential operation and `"purpose":"bridge"`. The controller keeps bridge credentials separate from direct inference credentials. It does not copy a login from the operator's home directory.

Use the provider view to select the account reference under `"credentials_info"`. Include the scope and the bridge in the task limits. For example:

```json
{
  "provider": "<provider>",
  "scope": "personal",
  "turns": 3,
  "micros": 50000,
  "deadline": 1800000000,
  "bridge": {
    "protocol": "codex",
    "account": "<account reference>",
    "policy": "flat_rate_no_overage"
  }
}
```

Use `"protocol":"acp"` for Antigravity. Use `"scope":"project"` for a shared login. A change to the selected credential invalidates the approval. Entropy never switches to another login.

The controller needs a trusted local gateway at `bridge.sock` in its private state directory. The operator supplies the gateway. Do not use a socket that project members can replace. The gateway receives the selected credential and must confirm the account, provider, model, task, deadline and billing policy before the first protocol message of each turn.

- `"flat_rate_no_overage"` requires confirmation that the account cannot incur extra charges.
- `"hard_cap"` requires the provider or gateway to enforce the spending limit for the whole task, not a new limit on each turn. Entropy keeps that amount against the shared budget when the actual cost is unavailable.

If the gateway cannot confirm the safeguard, the task cannot proceed. An unavailable cost is not a measured zero. The offline registration mode does not use the gateway or a login. It requires an explicitly free model.

### Comparison workspace

When a card has an experiment, its Experiment section shows **Open comparison**. That button opens the experiment workspace for the card.

The workspace has five sections: Evidence, Variants, Agent history and shell, Handbook and Decision.

In **Evidence**, select one attempt or one import. The selector lists every run and every replay-only import. An import is replay only. Its measurements cannot qualify a patch for publication.

The analysis panel is read only. It shows a **Read only** badge. Imported evidence also shows a **Replay only** badge.

Three selectors choose the evidence: **Run**, **Workload / shape** and **Dispatch**. The panel shows the baseline, variant and revision of the selected run. It names the evidence behind the selected dispatch.

Four views present the evidence: **Timing**, **Correctness**, **GPU timeline** and **Compiler & ISA**. Tables scroll inside the panel. On a narrow screen they keep their column headers visible.

The panel distinguishes measurements from estimates. It shows **Unavailable** for missing data. The RMSNorm proof includes host latency and bitwise checks. It does not include logits, device times or GPU counters.

A profile dispatch is marked **Profile · nonqualifying**. Its latency is instrumented. A profile run never confirms a winner.

### Winner and refresh

A variant wins only with two independent confirmations. A confirmation is one completed native session. It compares the approved baseline with one variant revision.

The session must match the approved contract, the current worker pin and the current variant snapshot. Replayed, reconciled and cancelled results never confirm. Control runs, profile runs and failed sessions never confirm.

Entropy ranks confirmed variants by the weaker session of each: the smallest improvement across its confirmations. Then the lower guard regression ranks first. The variant name breaks a tie only.

Only the winner enters the publication path. Other confirmed variants are contenders. Unconfirmed variants stay pending. The board lists every pending variant with its honest confirmation count.

The target branch can move while the search runs. A refresh moves the approved baseline to a newer commit of that branch.

The owner approves a refresh inside the measurement contract approval. The approval must name the project default branch. The controller rejects any other branch. Without a default branch, no refresh can be approved.

A refresh never runs automatically. After the branch advances, the owner selects **Refresh baseline** and confirms. The check is read-only and local. It never fetches. It never writes the checkout.

The check requires all of these:

- The approved baseline still exists in the local checkout.
- The branch tip is a fast-forward of the approved baseline. A force move or a diverged branch stops for review.
- The approved baseline has advanced.
- Every variant patch still applies to the new base. A conflicting patch stops the refresh.

The refresh keeps the original budget. It fails unless the original attempt limit, GPU budget and deadline still fit two confirmations per variant.

Approval and refresh cancel unused agent approvals. Neither starts a run.

After a refresh, measure each variant on the new baseline. A valid comparison that misses the speedup threshold counts as a recheck, but not as a confirmation. A failed job does not count.

### Finish and publication

The **Decision** panel names the leading variant and its attempts. Rank alone does not grant publication approval.

**Preview publication** re-reads the local target and the controller's policy. The preview fails when the project settings, the policy or the worker changed since the approval. Then a new approval is required.

The preview also fails when a variant needs a recheck, when an attempt is not reconciled, when no permitted destination is enrolled, or when the target moved.

A passing preview shows the winner, the tested patch, the destination and the policy. It carries a pin. It never carries a publication approval. A later change to the project or the ranking produces a new pin.

Select **Finish search** and confirm the winner. The request must carry the current pin. The controller rejects an old pin.

Finishing records the winner and stops the search. It does not publish the patch or pass the project checks. If the target advances before publication, a previously approved refresh can clear the winner and reopen the search. The controller keeps the previous decision in the audit history.

Publication still needs the board's normal verification of the winning commit. The verification must use the project's current command. Its base revision must match the approved baseline. Its regression check must pass. Use **Preview publication** again to check the Git commit. The controller compares the changed files with the tested patch and rejects extra changes.

The controller re-reads the project publication policy at preview and again at publication. An experiment approves one destination. The controller refuses a secondary destination for the card.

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
checks. After a temporary problem, such as a paused provider, a spending limit
or a reviewer that is not reachable, automatic review waits, tells you, and
tries again. **Run review** stays available. If automatic review cannot finish,
inspect the card and use the manual review controls.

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
- **Work plans** (Work > Plans) are plan artifacts that a planner agent drafts from your source prompt. You review each revision. When the plan is approved, you can preview its card graph and then generate it. Generation writes one Draft card per step. Moving a generated card from Draft to Ready stays an explicit move you make. The built-in planner roles use the permission rules of the worker agent. An extra role uses the rules of its own agent. If a rule says to ask, the request appears on the Permissions page while the draft runs. A request that nobody answers is denied.

In Knowledge, select **Write a plan**, then **Create plan** to save your Markdown. In Work, select **Draft a plan with agents**, then **Create and draft** to start an agent run.

The web panel loads card identifiers from the controller. It does not ask you to type an ID. For the workflow details, see [the kanban guide](https://github.com/Quat3rnion/entropy/blob/main/docs/kanban-workflow.md) and [ADR 0003](https://github.com/Quat3rnion/entropy/blob/main/docs/adr/0003-controller-owns-route-roles-and-card-moves.md).
