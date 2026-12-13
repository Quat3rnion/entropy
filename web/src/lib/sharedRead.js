// 3.09: coalesce identical GET reads that start together, for example two panels of one section that read
// GET /api/providers when they mount. Only a read that is still in flight is shared, and only for a short time
// after it started, so a later read always asks the controller again. Nothing is cached after the answer.
//
// The account is part of the key: a read that started for one principal, role or sign-in mode is never given
// to a caller of another account. `fresh` skips the join; use it after a write and for an explicit Refresh.
// Every caller gets its own copy of the answer, so one panel cannot change what another panel shows.
import {api} from './api.js';

export const JOIN_MS = 1000;
const inflight = new Map();

/** The account part of the key: principal ID, role and whether sign-in is required. */
export const accountKey = auth => JSON.stringify([auth?.principal?.id ?? null, auth?.principal?.role ?? null, !!auth?.required]);

/**
 * GET `path` once for every caller that asks within JOIN_MS while the first read is in flight.
 * @param {string} path API path, as for api()
 * @param {{account?: string, fresh?: boolean, now?: () => number, read?: (path: string) => Promise<any>}} [options]
 */
export function sharedRead(path, {account = '', fresh = false, now = Date.now, read = api} = {}) {
  const key = `${account}\n${path}`;
  const at = now();
  const open = inflight.get(key);
  if (!fresh && open && at - open.at <= JOIN_MS) return open.promise.then(copy);
  const promise = Promise.resolve().then(() => read(path));
  const entry = {at, promise};
  inflight.set(key, entry);
  const done = () => { if (inflight.get(key) === entry) inflight.delete(key); };
  promise.then(done, done);
  return promise.then(copy);
}

const copy = value => (value === undefined ? value : structuredClone(value));

/** Reads in flight, for tests. */
export const inflightCount = () => inflight.size;
