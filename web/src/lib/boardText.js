// Plain text for the board, Inspector, Queue and Activity views.
import {outcomeUnknown} from './api.js';
import {shortId, redactText, BLOCK_KINDS, STATUSES} from './format.js';

// Operator moves are not the lifecycle transitions advertised in allowed_moves.
export function moveTarget(card, status) {
  if (card.status === status) return {action: 'same', hint: `Already in ${status}.`};
  if (status === 'plan_ready') {
    if (card.plan?.state === 'ready' && card.plan.draft != null) return {action: 'move', hint: 'Return the proposed plan for approval.'};
    return {action: 'blocked', hint: 'Plan ready requires a proposed plan. Run the card with plan mode on.'};
  }
  if (status === 'running') {
    if (card.status === 'plan_ready') return {action: 'blocked', hint: 'Approve the plan in Overview before starting a run.'};
    return {action: 'run', hint: 'Start a run for this card.'};
  }
  if (status === 'done') return {action: 'workflow', hint: 'Open the completion handoff, checks and any required review.'};
  if (status === 'review') {
    if (card.status !== 'running') return {action: 'blocked', hint: 'Review requires a running attempt. Run the card first.'};
    return {action: 'review', hint: 'Request review for the current run.'};
  }
  return {action: 'move', hint: `Move to ${status}.`};
}

// GET /api/runs/{run_id} takes the run id. An attempt row has only the attempt id, so find its run in the run list.
export const runForAttempt = (runs, attemptId) => (attemptId && Array.isArray(runs) ? runs.find(r => r?.attempt_id === attemptId) ?? null : null);

// A refused board move, in status names. The controller reason comes from the error body; the API path and the HTTP code are left out.
// A move without an answer is not a refusal: its message keeps the words that outcomeUnknown() finds.
export function moveRefusalText(title, from, to, err) {
  if (outcomeUnknown(err)) return `The result of the move of "${title}" from ${from} to ${to} is not known. ${err.message}`;
  let reason = typeof err?.detail?.error === 'string' ? err.detail.error : String(err?.message ?? '');
  reason = reason.replace(/^\/\S*:\s*/, '').replace(/\s*\(\d{3}\)$/, '').trim().replace(/\.$/, '');
  return `The controller refused to move "${title}" from ${from} to ${to}${reason ? `: ${reason}` : ''}.`;
}

const CARD_ID = /\bcard-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/g;
const named = (id, titleOf) => { const t = titleOf?.(id); return t ? `"${t}"` : `card ${shortId(id)}`; };
const parse = text => { try { return JSON.parse(text); } catch { return undefined; } };
const blockLabel = kind => BLOCK_KINDS.find(k => k.id === kind)?.label ?? String(kind ?? 'Blocked');

// What the controller did on its own, in words. Undefined when the detail does not have the expected shape, so the
// generic summary shows what was recorded and nothing is invented.
const RETRY_CAUSE = {checks_failed: 'checks failed', turn_limit: 'turn limit'};
const LOCAL_BRANCH = {fast_forwarded: 'Local branch moved to the merged commit', already_current: 'Local branch was already at the merged commit'};
const BASE_REASON = {'publish.base_kept': 'Local branch left as it was', 'publish.base_fetch_failed': 'Merged branch could not be fetched'};
const REASON_MAX = 240;
// Redact first: a cut token would no longer match the redaction rules.
function shortReason(value) {
  const reason = redactText(value).replace(/\s+/g, ' ').trim();
  return reason.length > REASON_MAX ? `${reason.slice(0, REASON_MAX - 1)}…` : reason;
}
const own = (map, key) => (typeof key === 'string' && Object.hasOwn(map, key) ? map[key] : undefined);
function controllerEvent(kind, v) {
  if (!v || typeof v !== 'object') return undefined;
  if (kind === 'auto_retry.unblocked') {
    const cause = own(RETRY_CAUSE, v.retry_class), count = n => Number.isInteger(n) && n > 0;
    return cause && count(v.retry) && count(v.limit) ? `Automatic retry ${v.retry} (attempt limit ${v.limit}): ${cause}` : undefined;
  }
  if (kind === 'publish.base_updated') return own(LOCAL_BRANCH, v.local_branch);
  const why = typeof v.reason === 'string' && v.reason.trim() ? shortReason(v.reason) : '';
  if (kind === 'auto_review.unsent') return v.attempt_id ? `Automatic review request not sent${why ? `: ${why}` : ''}` : undefined;
  const label = own(BASE_REASON, kind);
  return label && why ? `${label}: ${why}` : undefined;
}

/** The plain label of a controller event, or undefined. The card history shows a label in full and cuts other summaries. */
export const eventLabel = e => controllerEvent(String(e?.kind ?? ''), parse(e?.detail));

// One-line summary of a card event. Known shapes get words; card ids become titles; secrets stay redacted.
export function eventSummary(e, titleOf) {
  const raw = e?.detail;
  if (raw === null || raw === undefined || raw === '') return '';
  const text = String(raw).trim();
  const kind = String(e?.kind ?? '');
  if (/^card-[0-9a-f-]{36}$/.test(text)) {
    if (kind === 'dependency_wait') return `Waits for ${named(text, titleOf)}`;
    if (kind.startsWith('dependency')) return `Depends on ${named(text, titleOf)}`;
  }
  if (/^attempt-[0-9a-f-]+$/.test(text)) return `Attempt ${shortId(text)}`;
  if (text.startsWith('[') || text.startsWith('{')) {
    const v = parse(text);
    if (Array.isArray(v)) return v.length ? redactText(v.map(x => (typeof x === 'string' ? x : JSON.stringify(x))).join(', ')) : 'none';
    if (v && typeof v === 'object') {
      const label = eventLabel(e);
      if (label) return label;
      if (v.reason || v.kind) return redactText([v.kind ? blockLabel(v.kind) : '', v.reason ?? ''].filter(Boolean).join(': '));
      if (v.summary) return redactText(String(v.summary));
    }
  }
  return redactText(text.replace(CARD_ID, id => named(id, titleOf)));
}

// Queue badge. A card that is not ready cannot be reserved until its status changes, so it is not "waiting".
export function queueDecision(row) {
  if (row?.next) return {label: 'next', tone: 'ok'};
  const kind = row?.wait?.kind;
  if (kind === 'dependencies' || kind === 'capacity' || kind === 'other') return {label: 'waiting', tone: 'warn'};
  return {label: 'not eligible', tone: ''};
}

// Quick action labels match the Workflow tab, so "review" does not read as "open the review".
const QUICK_LABEL = {ready: 'Mark ready', review: 'Request review', pause: 'Pause', resume: 'Resume'};
export const quickLabel = a => QUICK_LABEL[a] ?? (a ? a[0].toUpperCase() + a.slice(1) : '');

// Review acts on the verified candidate instead of starting another implementation run.
const NO_AUTORUN = new Set(['done', 'canceled', 'archived', 'plan_ready', 'running', 'review']);
export const autoRunOffered = status => !NO_AUTORUN.has(status);

// 2.06: the open dependencies of a card, in words. Three names at most, so a long list stays readable.
export function blockerText(names) {
  const n = names?.length ?? 0;
  if (!n) return '';
  const shown = names.slice(0, 3).join(', ');
  return `waits on ${n} open ${n === 1 ? 'dependency' : 'dependencies'}: ${shown}${n > 3 ? ` and ${n - 3} more` : ''}`;
}

// The owner part of an accessible card name. `owner` is a metaCell value (3.01); while the summary loads, nothing is said.
function ownerPhrase(owner) {
  if (!owner || owner === 'loading' || owner === 'not read yet') return '';
  if (owner === 'unassigned') return 'no owner';
  if (owner === 'unavailable' || owner === 'unknown') return 'owner unknown';
  return `owner ${owner}`;
}

// 2.06: the accessible name of a kanban card. Hold, owner and blockers are words, so the state does not depend on color.
export function cardStateText(card, {owner = '', blockers = [], stalled = false, stopped = false, unread = 0, moving = false} = {}) {
  const parts = [card.title, `status ${card.status}`];
  if (stalled) parts.push(stopped ? 'release needed' : 'stalled');
  parts.push(`priority ${card.priority}`);
  if (card.auto_dispatch_hold && card.status === 'ready') parts.push('on hold: automatic dispatch skips it');
  const who = ownerPhrase(owner);
  if (who) parts.push(who);
  const wait = blockerText(blockers);
  if (wait) parts.push(wait);
  if (unread) parts.push(`${unread} unread forge events`);
  if (moving) parts.push('moving');
  return parts.join(', ');
}

// 2.06: status counts of the rows a view shows (all board cards, or only the queue rows). `all` leaves archived cards out unless shown.
export function statusCounts(pool, showArchived) {
  const by = Object.fromEntries(STATUSES.map(s => [s, 0]));
  for (const c of pool ?? []) by[c.status] = (by[c.status] ?? 0) + 1;
  const archived = by.archived ?? 0;
  return {all: (pool?.length ?? 0) - (showArchived ? 0 : archived), archived, by};
}

// 2.06: the filters after Clear. The board also hides archived cards again; the queue keeps that choice.
export const clearedFilters = (f, resetArchived) => ({status: [], owner: 'all', priority: 'all', search: '', showArchived: resetArchived ? false : !!f?.showArchived});
