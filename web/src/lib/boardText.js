// Plain text for the board, Inspector, Queue and Activity views.
import {shortId, redactText, BLOCK_KINDS} from './format.js';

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
export function moveRefusalText(title, from, to, err) {
  let reason = typeof err?.detail?.error === 'string' ? err.detail.error : String(err?.message ?? '');
  reason = reason.replace(/^\/\S*:\s*/, '').replace(/\s*\(\d{3}\)$/, '').trim().replace(/\.$/, '');
  return `The controller refused to move "${title}" from ${from} to ${to}${reason ? `: ${reason}` : ''}.`;
}

const CARD_ID = /\bcard-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/g;
const named = (id, titleOf) => { const t = titleOf?.(id); return t ? `"${t}"` : `card ${shortId(id)}`; };
const parse = text => { try { return JSON.parse(text); } catch { return undefined; } };
const blockLabel = kind => BLOCK_KINDS.find(k => k.id === kind)?.label ?? String(kind ?? 'Blocked');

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

// Automatic runs are offered until the card is finished. A running card already has a run, so the form would do nothing.
const NO_AUTORUN = new Set(['done', 'canceled', 'archived', 'plan_ready', 'running']);
export const autoRunOffered = status => !NO_AUTORUN.has(status);
