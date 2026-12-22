# Concepts: Card Run Lifecycle

A card status describes current work. A run attempt records one effort to complete that work. The controller records intent before it starts an external effect.

1. The controller reserves an eligible Ready card for its owner's agent and records the attempt. **Dispatch** starts eligible cards in the project. **Run automatically** targets only the selected card. With auto-dispatch on (the default), a background sweep also starts Ready cards while capacity allows. Triaged work with an approved reviewer has a separate dispatcher that runs the reviewer flow.
2. The controller records a prepared effect and its stable key. It then records that the effect started before it calls the adapter. Expected result: a restart can distinguish an effect that did not start from one with an unknown result.
3. The worker runs and sends heartbeats. It must finish with one terminal handoff: complete, request review, or block. Expected result: the controller records a final outcome or reports the attempt as stalled.
4. The controller stores the terminal status before it closes the attempt. Expected result: card history and run history can be reconciled after an interruption.
5. The operator reviews uncertain work before dispatch resumes. Expected result: an unknown effect is not repeated automatically.

If the controller stops after it records that an effect started, the effect may have happened. The controller cannot infer the result from a missing record. It reports a run that stops sending heartbeats as stalled. Do not assume that it is safe to retry. Inspect the target system and reconcile the card before you release or retry it.

## Work that stopped without a result

The controller does not send the request or repeat the effect. It records what it knows and names the next action.

- A card run that stopped with the controller, or a card worker that failed with an error or a panic, becomes **Blocked** and frees its slot. This includes manual and automatic runs and resumed model phases. Inspect the kept edits, then select **Unblock** to start a new attempt.
- A card stays **Running** when the controller cannot prove that the worker ended, for example for an external worker. You receive a notification with the reason. Make sure that the worker ended, then release the card.
- A run whose project sandbox mode was not Required at some time during the attempt needs a second proof after a restart. The controller must run as a systemd service on Linux. Each controller and CLI process that used the state directory since the last recovery must have run in that service. No other process can be in the service or work in the directories of the card. If a CLI command from a terminal used the state directory, release the cards that stay **Running**.
- A background sweep that panics runs again at its next interval. You receive one "Background sweep failed" notification for that sweep.
- An automatic triage that stopped leaves the card in **Triage**. Specify it manually.
- A review that stopped leaves the card in **Review**. Review it yourself, or select **Retry review**. The provider can charge for both requests.

Publication is a separate operation. Review approval queues publication, but successful verification is not approval. Some dispatch paths still use older recovery rules; see [Known Gaps](Known-Gaps).

For the full design and its scope, see [ADR 0004](https://github.com/Quat3rnion/entropy/blob/main/docs/adr/0004-card-run-lifecycle.md) and [the recovery checklist](https://github.com/Quat3rnion/entropy/blob/main/docs/evidence/M8.2-reconcile.md).
