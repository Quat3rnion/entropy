// Timing of the reads that a view repeats on a timer.
import {readLoad} from './api.js';

export const POLL_MS = 5000;
export const POLL_MAX_MS = 60000;

/** The wait before the next board poll: three times the last duration, at least POLL_MS, and doubled after each failed poll. */
export function pollDelay(last, duration, failed) {
  const wait = Math.max(POLL_MS, 3 * duration);
  return Math.min(POLL_MAX_MS, failed ? Math.max(wait, 2 * last) : wait);
}

/** Wraps a read. `tick()` starts it only when no earlier call still runs and the controller did not ask for a longer wait; a direct call
 * always starts it, so an action of the operator refreshes at once. */
export function polledRead(read) {
  let open = 0;
  const run = async (...args) => { open++; try { return await read(...args); } finally { open--; } };
  run.tick = (...args) => { if (!open && Date.now() >= readLoad.retryAt) run(...args); };
  return run;
}
