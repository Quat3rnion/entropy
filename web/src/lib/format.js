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

// ---- Redaction of free text (log lines, event details, transcripts) ----
// `redact` above handles structured values. Log text needs substring rules.
export const REDACTION_RULES = [
  {id: 'token-prefix', label: 'Known token shapes (sk-, ghp_, glpat-, xoxb-, JWT)', pattern: /\b(?:sk-|ghp_|glpat-|xox[bap]-)[\w.-]{8,}|\beyJ[\w-]{8,}\.[\w-]{4,}\.[\w-]{4,}/g, replace: '[redacted]'},
  {id: 'bearer', label: 'Bearer credentials', pattern: /\bBearer\s+[\w.~+/-]{8,}=*/gi, replace: 'Bearer [redacted]'},
  {id: 'assignment', label: 'key, token, secret, password or authorization assignments', pattern: /\b((?:api[_-]?key|access[_-]?key|token|secret|passw(?:or)?d|authorization|credential|cookie)\w*\s*[:=]\s*)(?:Bearer\s+)?(?:"[^"]*"|'[^']*'|[^\s,;&]+)/gi, replace: '$1[redacted]'}
];

export function redactText(text) {
  let out = String(text ?? '');
  for (const r of REDACTION_RULES) out = out.replace(r.pattern, r.replace);
  return out;
}

// Redact structured data, then string leaves too, before showing raw JSON.
export function redactDeep(value) {
  const first = redact(value);
  const walk = v => (typeof v === 'string' ? redactText(v) : Array.isArray(v) ? v.map(walk) : v && typeof v === 'object' ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, walk(x)])) : v);
  return walk(first);
}

// ---- Health thresholds. Green, amber, red are UI thresholds, not controller policy. ----
export const THRESHOLDS = {latencyMs: [400, 1500], boardAgeS: [12, 30]};
export function level(value, [amber, red]) {
  if (value === null || value === undefined || Number.isNaN(value)) return 'unknown';
  return value >= red ? 'bad' : value >= amber ? 'warn' : 'ok';
}
const RANK = {ok: 0, unknown: 1, warn: 2, bad: 3};
export const worst = levels => levels.reduce((a, b) => (RANK[b] > RANK[a] ? b : a), 'ok');

// Connection text for the header. Derived only from what the browser measured.
export function connection(health, now = Date.now()) {
  if (!health || !health.at) return {tone: 'unknown', text: 'Checking controller'};
  if (health.error) return {tone: 'bad', text: 'Controller unreachable'};
  const ms = health.ms, lv = level(ms, THRESHOLDS.latencyMs);
  const age = (now - health.at) / 1000;
  if (age > 20) return {tone: 'warn', text: 'Controller check is stale'};
  return {tone: lv === 'unknown' ? 'ok' : lv, text: health.status === 'ok' ? 'Controller connected' : `Controller reports ${health.status}`};
}

// ---- Sessions ----
export const liveSession = s => s?.status === 'running' || s?.status === 'waiting';

export function sessionMatches(s, q) {
  const needle = String(q ?? '').trim().toLowerCase();
  if (!needle) return true;
  return `${s.goal ?? ''} ${s.agent ?? ''} ${s.id ?? ''} ${s.status ?? ''} ${s.project ?? ''}`.toLowerCase().includes(needle);
}

// filter: all | live | pinned | archived. Pins and archive marks are browser preferences.
export function sessionRows(list, {q = '', filter = 'all', pinned = [], archived = []} = {}) {
  const pin = new Set(pinned), arch = new Set(archived);
  const rows = (list ?? []).filter(s => sessionMatches(s, q)).filter(s => {
    if (filter === 'archived') return arch.has(s.id);
    if (arch.has(s.id)) return false;
    if (filter === 'live') return liveSession(s);
    if (filter === 'pinned') return pin.has(s.id);
    return true;
  });
  return rows.map(s => ({s, pinned: pin.has(s.id), archived: arch.has(s.id)}))
    .sort((a, b) => (b.pinned - a.pinned) || String(b.s.updated_at).localeCompare(String(a.s.updated_at)));
}

export function toggleIn(list, id) {
  return list.includes(id) ? list.filter(x => x !== id) : [...list, id].slice(-200);
}

export function splitInjections(list) {
  const rows = [...(list ?? [])].sort((a, b) => String(a.created_at).localeCompare(String(b.created_at)));
  return {pending: rows.filter(r => r.state === 'pending'), settled: rows.filter(r => r.state !== 'pending').reverse()};
}

// ---- Active jobs for the strip. Only real controller state. ----
export function activeJobs({cards = [], sessions = [], runs = []} = {}) {
  const byCard = new Map();
  for (const r of runs) if (r && r.state !== 'terminated' && !r.terminal) byCard.set(r.card_id, r);
  const jobs = [];
  const running = cards.filter(c => c.status === 'running');
  for (const c of running) {
    const run = byCard.get(c.id);
    jobs.push({key: 'card-' + c.id, kind: 'card', id: c.id, label: c.title, sub: run ? `worker ${run.worker}` : 'no run record', heartbeat: run?.last_heartbeat ?? null});
    byCard.delete(c.id);
  }
  for (const r of byCard.values()) jobs.push({key: 'run-' + r.id, kind: 'run', id: r.card_id, label: cards.find(c => c.id === r.card_id)?.title ?? 'run ' + shortId(r.id), sub: `worker ${r.worker}`, heartbeat: r.last_heartbeat});
  for (const s of sessions.filter(liveSession)) jobs.push({key: 'ses-' + s.id, kind: 'session', id: s.id, label: s.goal || s.agent, sub: `${s.agent} ${s.status}`, heartbeat: null});
  return jobs;
}

// ---- Activity feed. Flatten events from many cards, newest first. ----
export function feedRows(rows, phase = 'all') {
  const out = [];
  for (const r of rows ?? []) for (const e of r.events ?? []) {
    if (phase !== 'all' && phaseOf(e.kind) !== phase) continue;
    out.push({key: `${r.card.id}:${e.seq}`, card: r.card, e});
  }
  return out.sort((a, b) => String(b.e.at).localeCompare(String(a.e.at)) || (b.e.seq ?? 0) - (a.e.seq ?? 0));
}

// ---- Action receipts. Kept in memory for this tab only. ----
export function makeReceipt(ok, text, target = '', at = new Date().toISOString()) {
  return {at, ok: !!ok, text: String(text ?? ''), target: String(target ?? '')};
}
export const pushReceipt = (list, r, cap = 50) => [r, ...list].slice(0, cap);
