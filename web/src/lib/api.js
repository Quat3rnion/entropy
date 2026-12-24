const enc = encodeURIComponent;
export {enc};

// M7.30: a 401 from any route except sign-in itself means the session expired or was revoked. The store listens and shows the sign-in screen.
// Requests are same-origin, so fetch sends the HttpOnly entropy_session cookie by default (credentials 'same-origin'); nothing here strips it.
const unauthorized = new Set();
export const onUnauthorized = fn => { unauthorized.add(fn); return () => unauthorized.delete(fn); };
export function noteStatus(path, status) {
  if (status === 401 && !/^\/auth\/(login|setup)(\?|$)/.test(path)) unauthorized.forEach(fn => { try { fn(path); } catch { /* a listener must not break the request */ } });
}

// Error text for people. err.message is the controller's reason only: no request path, no project or card ID from the URL, and no HTTP status.
// The path and the status stay on the error (err.path, err.status) and in err.technical ("PATH answered HTTP 400"), for a Details disclosure.
// Exception, for compatibility: 401, 404 and 409 keep a " (401)", " (404)" or " (409)" suffix, because views store err.message as text and
// test it for these codes (an absent endpoint, an expired session, a conflict). A view that reads err.status does not need the suffix.
const KEEP_CODE = new Set([401, 404, 409]);

// Many views keep only err.message (a string). errorDetail() finds the technical detail for such a string again: the last messages are kept here.
const recent = new Map();
function remember(message, technical) {
  if (!message || !technical) return;
  recent.delete(message); recent.set(message, technical);
  if (recent.size > 50) recent.delete(recent.keys().next().value);
}

/** Keep the technical detail of an error under its (possibly reworded) message, so errorDetail(message) finds it later. */
export function keepDetail(error) { if (error && typeof error === 'object') remember(String(error.message ?? ''), errorDetail(error)); }

/** The technical detail (request path and HTTP status, or the browser's network error) for an error or for its message text. */
export function errorDetail(error) {
  if (!error) return '';
  if (typeof error === 'object' && typeof error.technical === 'string') return error.technical;
  // A caller that rewords an api() error keeps the original as `cause` (new Error(text, {cause}) or Object.assign).
  if (typeof error === 'object' && error.cause && error.cause !== error) { const t = errorDetail(error.cause); if (t) return t; }
  const text = String(error?.message ?? error);
  const newest = [...recent].reverse();
  for (const [msg, tech] of newest) if (text === msg) return tech;
  for (const [msg, tech] of newest) if (text.endsWith(msg)) return tech; // a view put its own words before the message
  return '';
}

// A write that got no answer from the controller can still be in progress or complete there. Such an error has err.unknown = true and this
// sentence in its message, so no view reports it as a refusal and nothing sends the write again.
const UNKNOWN_OUTCOME = 'The controller can still be working on it. Check the current state before you do it again.';
/** True when the outcome of a request is not known: an api() error, or the message text that a view kept. */
export const outcomeUnknown = error => (error?.unknown === true || String(error?.message ?? error ?? '').includes(UNKNOWN_OUTCOME));

function failure(message, {path, status = 0, body = {}, technical, name, unknown = false}) {
  const err = new Error(message);
  err.unknown = unknown;
  if (name) err.name = name;
  err.status = status; err.path = path; err.detail = body; err.technical = technical;
  remember(message, technical);
  return err;
}

/** The plain message for an HTTP failure. Exported for tests. */
export function httpMessage(status, body, statusText = '') {
  const reason = String(body?.error || body?.message || '').trim()
    || (status === 404 ? 'not found' : status >= 500 ? 'the controller had an internal error' : String(statusText || '').trim().toLowerCase() || 'the controller refused the request');
  return KEEP_CODE.has(status) ? `${reason} (${status})` : reason;
}

/** The API root for a panel bundle served from moduleUrl (<base>/assets/index-*.js): <base>/api, so a controller under a path prefix
 * works. Without a usable bundle URL (unit tests, the Vite dev server) it is the same-origin '/api', as before. */
export function apiBase(moduleUrl) {
  try {
    const url = new URL('../api', moduleUrl);
    return /^https?:$/.test(url.protocol) ? url.href : '/api';
  } catch { return '/api'; }
}
// In a production build every chunk is in <base>/assets/, so import.meta.url gives the panel base. The dev server serves modules from
// /src/..., so it keeps '/api' (its proxy). Callers that need a raw fetch (streams, downloads, credential routes) build their URL with
// apiUrl(), which shares this base, so no request escapes the panel's path prefix.
const API = typeof import.meta.env === 'object' && import.meta.env.PROD ? apiBase(import.meta.url) : '/api';

/** The prefix-correct URL for an API path (5.16): the same base api() uses, for the calls that bypass api() and need raw fetch. */
const linkBase = API === `${globalThis.location?.origin}/api` ? '/api' : API;
export const apiUrl = path => linkBase + path;

/** The controller path of a URL under the panel's API base ('/attachments/<id>', '/screenshots/<id>', ...), or '' when the URL is not
 * one. Accepts the canonical prefixed base apiUrl() builds and the same-origin root '/api' form; without a production bundle base
 * (unit tests, the dev server) only the root form matches, exactly as before. */
export function apiPathOf(url) {
  const s = String(url ?? '');
  if (API !== '/api' && s.startsWith(API + '/')) return s.slice(API.length);
  return s.startsWith('/api/') ? s.slice(4) : '';
}

// Signs of an overloaded or absent controller, for the timer polls: the number of reads without a usable answer, and the time before which
// the controller asked not to be read again (Retry-After of a 503). A 503 without Retry-After is the error of one feature, not of the whole
// controller. Nothing here sends a request again.
export const readLoad = {failures: 0, retryAt: 0};
function noteRead(status, retryAfter = null) {
  if (status === 503 ? !retryAfter : ![0, 502, 504].includes(status)) return;
  readLoad.failures++;
  if (status !== 503) return;
  const seconds = Number(retryAfter), at = Number.isFinite(seconds) ? Date.now() + seconds * 1000 : Date.parse(retryAfter);
  // One hour at most: a timer cannot hold a very long wait and would fire at once.
  if (at > readLoad.retryAt) readLoad.retryAt = Math.min(at, Date.now() + 3600000);
}

/** How far the clock of the controller is ahead of `now`, from the Date header of an answer. 0 without a usable header. */
export function clockOffset(header, now = Date.now()) {
  const at = Date.parse(header ?? '');
  return Number.isFinite(at) ? at - now : 0;
}

// options.onresponse gets the Response of a successful request, for a caller that needs a header.
export async function api(path, options = {}) {
  const timeout = options.timeout ?? 12000, write = (options.method ?? 'GET') !== 'GET';
  let res;
  try {
    res = await fetch(API + path, {
      ...options,
      headers: typeof options.body === 'string' ? {'Content-Type': 'application/json'} : {},
      signal: options.signal ?? AbortSignal.timeout(timeout)
    });
  } catch (e) {
    // A caller that aborts its own request gets the AbortError back unchanged.
    if (e?.name === 'AbortError' && options.signal?.aborted) throw e;
    if (!write) noteRead(0);
    const timedOut = e?.name === 'TimeoutError';
    const late = `The controller did not answer within ${Math.round(timeout / 1000)} seconds.`;
    const message = write ? `${timedOut ? late : 'The connection to the controller ended without an answer.'} ${UNKNOWN_OUTCOME}`
      : timedOut ? late : 'The controller could not be reached. Check the connection and try again.';
    throw failure(message, {path, technical: `${path}: ${e?.message || e}`, name: timedOut ? 'TimeoutError' : undefined, unknown: write});
  }
  if (!res.ok) {
    const body = await res.json().catch(() => ({}));
    noteStatus(path, res.status);
    if (!write) noteRead(res.status, res.headers.get('Retry-After'));
    const technical = `${path} answered HTTP ${res.status}`;
    // A proxy gave up on the controller. An error of the controller itself has a reason in its body.
    if (write && [502, 504, 524].includes(res.status) && !body?.error && !body?.message)
      throw failure(`A proxy answered before the controller did. ${UNKNOWN_OUTCOME}`, {path, status: res.status, body, technical, unknown: true});
    throw failure(httpMessage(res.status, body, res.statusText), {path, status: res.status, body, technical});
  }
  options.onresponse?.(res);
  return res.json();
}

export const post = (path, payload, timeout) => api(path, {method: 'POST', body: JSON.stringify(payload ?? {}), timeout});
export const del = path => api(path, {method: 'DELETE'});
export const put = (path, payload) => api(path, {method: 'PUT', body: JSON.stringify(payload ?? {})});

// Keep partial results. A failed evidence request must not look like an empty list.
export async function readAll(paths) {
  const result = {}, errors = [];
  await Promise.all(Object.entries(paths).map(async ([key, path]) => {
    try { result[key] = await api(path); }
    catch (err) { result[key] = null; errors.push(`${key}: ${err.message}`); }
  }));
  return {...result, errors};
}

// Probe an endpoint that may not exist. Returns {ok, status, data, error}.
export async function probe(path) {
  try {
    const res = await fetch(API + path, {signal: AbortSignal.timeout(8000)});
    if (!res.ok) { noteStatus(path, res.status); noteRead(res.status, res.headers.get('Retry-After')); }
    if (!res.ok) return {ok: false, status: res.status, data: null, error: httpMessage(res.status, await res.json().catch(() => ({})), res.statusText)};
    return {ok: true, status: res.status, data: await res.json().catch(() => null), error: ''};
  } catch (err) {
    return {ok: false, status: 0, data: null, error: 'The controller could not be reached.'};
  }
}
