// Pure helpers. Nothing here touches the network or the DOM.

export const STATUSES = ['draft', 'ready', 'running', 'paused', 'blocked', 'review', 'done', 'canceled'];

export const STATUS_HELP = {
  draft: 'Draft: the card is not yet released for dispatch.',
  ready: 'Ready: eligible for dispatch when its dependencies are done and capacity allows.',
  running: 'Running: a worker attempt holds this card.',
  paused: 'Paused: an operator paused the card. Resume to continue.',
  blocked: 'Blocked: work stopped and needs an operator decision.',
  review: 'Review: work is submitted and waits for an operator to mark it done.',
  done: 'Done: the card is finished.',
  canceled: 'Canceled: the card was dropped and will not run.'
};

// Controller IDs carry a kind prefix such as `card-`. Drop it, then keep eight characters.
export const shortId = id => (id ? String(id).replace(/^(prj|card|ses|attempt|run|inj)-/, '').slice(0, 8) : '');

export function relTime(iso, now = Date.now()) {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return 'unknown';
  const s = Math.round((now - t) / 1000);
  if (s < -5) return 'in the future';
  if (s < 10) return 'just now';
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

export function clock(iso) {
  const t = new Date(iso);
  return Number.isNaN(t.getTime()) ? 'unknown' : t.toISOString().replace('T', ' ').slice(0, 19) + 'Z';
}

// The controller reports wait reasons as Rust Debug text, for example
// `UnfinishedDependencies(["id"])` or `CapacityFull { active: 2, capacity: 2 }`.
export function parseWait(reason) {
  const raw = String(reason ?? '');
  let m;
  if ((m = raw.match(/^NotReady\((\w+)\)/))) {
    return {kind: 'not_ready', text: `Not ready: card is ${m[1].toLowerCase()}`, ids: []};
  }
  if (raw.startsWith('UnfinishedDependencies')) {
    const ids = [...raw.matchAll(/"([^"]+)"/g)].map(x => x[1]);
    return {kind: 'dependencies', text: `Waiting on ${ids.length} unfinished ${ids.length === 1 ? 'dependency' : 'dependencies'}`, ids};
  }
  if (raw === 'AlreadyRunning') return {kind: 'running', text: 'Already running', ids: []};
  if ((m = raw.match(/^CapacityFull\s*\{\s*active:\s*(\d+),\s*capacity:\s*(\d+)/))) {
    return {kind: 'capacity', text: `Dispatch capacity full (${m[1]} of ${m[2]} in use)`, ids: []};
  }
  return {kind: 'other', text: raw || 'No reason reported', ids: []};
}

// Queue rows in controller order. Position is the controller's plan order,
// not something the client computes.
export function queueRows(board) {
  const cards = new Map((board?.cards ?? []).map(c => [c.id, c]));
  return (board?.decisions ?? []).map((d, i) => ({
    position: i + 1,
    cardId: d.card_id,
    card: cards.get(d.card_id) ?? null,
    next: d.decision === 'reserved',
    wait: d.decision === 'waiting' ? parseWait(d.reason) : null
  }));
}

export const PRIORITY_FILTERS = [
  {id: 'all', label: 'Any priority'},
  {id: 'high', label: 'High (> 0)'},
  {id: 'normal', label: 'Normal (0)'},
  {id: 'low', label: 'Low (< 0)'}
];

export function filterCards(cards, f, meta = {}) {
  const q = (f.search || '').trim().toLowerCase();
  return cards.filter(c => {
    if (f.status?.length && !f.status.includes(c.status)) return false;
    if (f.priority === 'high' && !(c.priority > 0)) return false;
    if (f.priority === 'normal' && c.priority !== 0) return false;
    if (f.priority === 'low' && !(c.priority < 0)) return false;
    if (f.owner && f.owner !== 'all') {
      const owner = meta[c.id]?.owner;
      if (owner === undefined) return false;
      if ((owner || 'unclaimed') !== f.owner) return false;
    }
    if (q && !(`${c.title} ${c.id} ${c.body ?? ''}`.toLowerCase().includes(q))) return false;
    return true;
  });
}

export function activeFilterCount(f) {
  return (f.status?.length ? 1 : 0) + (f.owner && f.owner !== 'all' ? 1 : 0)
    + (f.priority && f.priority !== 'all' ? 1 : 0) + (f.search?.trim() ? 1 : 0);
}

// Plan progress comes only from the `## Steps` section, as in OpenChamber.
export function planChecklist(markdown) {
  const lines = String(markdown ?? '').split('\n');
  const items = [];
  let inSteps = false;
  for (const line of lines) {
    const h = line.match(/^(#{1,6})\s+(.*?)\s*$/);
    if (h) { inSteps = h[1].length === 2 && h[2].toLowerCase() === 'steps'; continue; }
    if (!inSteps) continue;
    const m = line.match(/^\s*[-*]\s+\[([ xX])\]\s+(.*)$/);
    if (m) items.push({done: m[1] !== ' ', text: m[2].trim()});
  }
  return {items, done: items.filter(i => i.done).length, total: items.length};
}

// A todo is ready when it is open and every dependency is a known, done todo.
export function todoState(todo, all) {
  if (todo.done) return {state: 'done', waiting: []};
  const byId = new Map(all.map(t => [t.id, t]));
  const waiting = [];
  for (const dep of todo.dependencies ?? []) {
    const d = byId.get(dep);
    if (!d) waiting.push({id: dep, why: 'unknown todo'});
    else if (!d.done) waiting.push({id: dep, why: 'not done', text: d.text});
  }
  return waiting.length ? {state: 'blocked', waiting} : {state: 'ready', waiting: []};
}

export const PLAN_STATUS = {
  draft: 'Draft', proposed: 'Proposed', changes_requested: 'Changes requested',
  approved: 'Approved', in_progress: 'In progress', verified: 'Verified'
};

// Next transitions the controller accepts, mirroring knowledge.rs.
export const PLAN_NEXT = {
  draft: ['proposed'],
  changes_requested: ['proposed'],
  proposed: ['changes_requested', 'approved'],
  approved: ['in_progress'],
  in_progress: ['verified'],
  verified: []
};

// An approval is only valid for the revision that was reviewed.
export function reviewState(plan) {
  if (!plan.reviewed_revision) return {reviewed: false, stale: false};
  return {reviewed: true, stale: plan.reviewed_revision !== plan.revision};
}

export function usageStats(u) {
  if (!u) return null;
  const inputSide = u.input_tokens + u.cache_read_tokens + u.cache_write_tokens;
  return {
    total: u.input_tokens + u.output_tokens,
    cacheShare: inputSide > 0 ? u.cache_read_tokens / inputSide : null,
    cost: typeof u.cost === 'number' ? u.cost : null
  };
}

export const pct = v => (v === null || v === undefined ? 'n/a' : `${(v * 100).toFixed(1)}%`);
export const num = v => (typeof v === 'number' ? v.toLocaleString('en-US') : 'n/a');

const SECRET_KEY = /(key|token|secret|passw|authorization|credential|cookie)/i;
const SECRET_VALUE = /^(sk-|ghp_|glpat-|xox[bap]-|eyJ)[\w.-]{8,}/;

// Redact before display. A name that looks secret hides its value, and so does
// a value that has the shape of a well-known token.
export function redact(value, key = '') {
  if (value === null || value === undefined) return value;
  if (Array.isArray(value)) return value.map(v => redact(v, key));
  if (typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, redact(v, k)]));
  if (SECRET_KEY.test(key) || (typeof value === 'string' && SECRET_VALUE.test(value))) return '[redacted]';
  return value;
}

export const PHASE_LABEL = {card: 'Card state', attempt: 'Attempts', dependency: 'Dependencies', check: 'Checks', tool: 'Tools', publish: 'Publication'};
export const phaseOf = kind => String(kind ?? 'event').split('.')[0] || 'event';

// Group consecutive events of the same phase. Oldest first inside a group.
export function groupEvents(events) {
  const sorted = [...(events ?? [])].sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0));
  const groups = [];
  for (const e of sorted) {
    const phase = phaseOf(e.kind), last = groups[groups.length - 1];
    if (last && last.phase === phase) last.events.push(e);
    else groups.push({phase, label: PHASE_LABEL[phase] ?? phase, events: [e]});
  }
  return groups;
}
