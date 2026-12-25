// Where a turn ends in a recorded transcript. The controller can add rows inside a turn, so an assistant row does not always end it.
import {CORRECTION_PREFIX, FAILED_PREFIX} from './openui.js';

export const INPUTS = ['user', 'steer', 'queued', 'forge_event'];
const REPLIES = ['assistant', 'assistant_interrupted'];
const system = (e, prefix) => e?.role === 'system' && String(e.text ?? '').startsWith(prefix);

/** A row after which the controller asks the model again in the same turn. Add each new kind of such row here. */
export const continuesTurn = e => system(e, CORRECTION_PREFIX);

/** True when the row at i closes its turn: a reply that no such row follows, or the controller's report that it stopped asking. */
export const endsTurn = (entries, i) => system(entries[i], FAILED_PREFIX) || (REPLIES.includes(entries[i]?.role) && !continuesTurn(entries[i + 1]));

/** True when the last turn of the record has no closing reply yet. */
export function unansweredRows(entries) {
  const list = entries ?? [];
  for (let i = list.length - 1; i >= 0; i--) {
    if (list[i]?.reverted) continue;
    if (endsTurn(list, i)) return false;
    if (INPUTS.includes(list[i]?.role) || continuesTurn(list[i])) return true;
  }
  return false;
}
