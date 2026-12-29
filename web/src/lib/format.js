// Pure helpers. Nothing here touches the network or the DOM.

import {fmtUSD} from './stats.js';

export const STATUSES = ['triage', 'todo', 'draft', 'ready', 'running', 'plan_ready', 'paused', 'blocked', 'review', 'done', 'canceled', 'archived'];
export const statusLabel = status => status === 'plan_ready' ? 'Plan ready' : status;

export const STATUS_HELP = {
  triage: 'Triage: a raw idea or a card sent back after repeated blocks. Specify it to promote it to todo.',
  todo: 'Todo: specified, but waiting on an open parent card or for the dispatcher to promote it to ready.',
  archived: 'Archived: closed and kept for the record. It satisfies dependencies and takes no further action.',
  draft: 'Draft: the card is not yet released for dispatch.',
  ready: 'Ready: eligible for dispatch when its dependencies are done and capacity allows.',
  running: 'Running: the controller reserved an attempt for this card. Only a run with a recent heartbeat shows that a worker reports on it.',
  plan_ready: 'Plan ready: the card waits for an operator to approve the plan.',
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

// Every filter except owner. The owner of a card comes from the board metadata summary (3.01), which can be unavailable.
function passesOtherFilters(c, f, q) {
  // Archived cards are reachable (toggle or an explicit status filter) but not in the default view.
  if (c.status === 'archived' && !f.showArchived && !f.status?.includes('archived')) return false;
  if (f.status?.length && !f.status.includes(c.status)) return false;
  if (f.priority === 'high' && !(c.priority > 0)) return false;
  if (f.priority === 'normal' && c.priority !== 0) return false;
  if (f.priority === 'low' && !(c.priority < 0)) return false;
  if (q && !(`${c.title} ${c.id} ${c.body ?? ''}`.toLowerCase().includes(q))) return false;
  return true;
}
const ownerFilter = f => !!f.owner && f.owner !== 'all';

// A card whose owner is not known cannot match an owner filter. ownerUnknown counts those cards, so the view can say so.
export function filterCards(cards, f, meta = {}) {
  const q = (f.search || '').trim().toLowerCase();
  return cards.filter(c => {
    if (!passesOtherFilters(c, f, q)) return false;
    if (ownerFilter(f)) {
      const owner = meta[c.id]?.owner;
      if (owner === undefined) return false;
      if ((owner || 'unclaimed') !== f.owner) return false;
    }
    return true;
  });
}

/** Cards that match every other filter but are hidden only because their owner is not known. Zero without an owner filter. */
export function ownerUnknown(cards, f, meta = {}) {
  if (!ownerFilter(f)) return 0;
  const q = (f.search || '').trim().toLowerCase();
  return cards.filter(c => passesOtherFilters(c, f, q) && meta[c.id]?.owner === undefined).length;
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

// Output tokens per second. The controller sends `output_tokens_per_second` (null when timing or tokens are unknown). If a controller does not send the
// field at all, the same ratio the controller uses (output tokens / summed latency) is derived and marked as derived; nothing else is ever filled in.
export function outputSpeed(u) {
  if (!u) return {state: 'loading', value: null, source: 'none', text: 'loading', why: 'Usage is loading.'};
  const has = Object.prototype.hasOwnProperty.call(u, 'output_tokens_per_second');
  if (has && typeof u.output_tokens_per_second === 'number' && Number.isFinite(u.output_tokens_per_second)) return {state: 'known', value: u.output_tokens_per_second, source: 'controller', text: speedText(u.output_tokens_per_second), why: 'Reported by the controller: output tokens / summed latency.'};
  if (has) return {state: 'unknown', value: null, source: 'controller', text: 'unknown', why: u.records ? 'The controller reports no timing for these records.' : 'No usage has been recorded yet.'};
  if (u.records > 0 && u.latency_ms > 0 && typeof u.output_tokens === 'number') { const v = u.output_tokens / (u.latency_ms / 1000); return {state: 'known', value: v, source: 'derived', text: speedText(v), why: 'Derived in this page: output tokens / summed latency. This controller does not report the figure.'}; }
  return {state: 'unknown', value: null, source: 'none', text: 'unknown', why: u.records ? 'No timing is recorded.' : 'No usage has been recorded yet.'};
}
export const speedText = v => (v >= 1000 ? Math.round(v).toLocaleString('en-US') : v >= 100 ? v.toFixed(0) : v.toFixed(1));

// The cells of a usage strip, in reading order. Missing values stay "unknown" or "not reported"; none is estimated.
export function usageTiles(u) {
  if (!u) return [];
  const sp = outputSpeed(u), n = v => (typeof v === 'number' ? v.toLocaleString('en-US') : 'unknown');
  return [
    {key: 'speed', label: 'Output speed', value: sp.state === 'known' ? speedText(sp.value) : 'unknown', unit: sp.state === 'known' ? 'tok/s' : '', tone: sp.state === 'known' ? 'ok' : 'unknown', note: sp.why, source: sp.source},
    {key: 'output', label: 'Output tokens', value: n(u.output_tokens), unit: '', tone: 'info'},
    {key: 'input', label: 'Input tokens', value: n(u.input_tokens), unit: '', tone: 'info'},
    {key: 'cache', label: 'Cache read / write', value: `${n(u.cache_read_tokens)} / ${n(u.cache_write_tokens)}`, unit: '', tone: 'info'},
    {key: 'cost', label: 'Cost', value: typeof u.cost === 'number' ? fmtUSD(u.cost) : 'not reported', unit: '', tone: 'info'},
    {key: 'latency', label: 'Latency (sum)', value: typeof u.latency_ms === 'number' ? u.latency_ms.toLocaleString('en-US') : 'unknown', unit: typeof u.latency_ms === 'number' ? 'ms' : '', tone: 'info'}
  ];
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

export const PHASE_LABEL = {card: 'Card state', attempt: 'Attempts', dependency: 'Dependencies', check: 'Checks', tool: 'Tools', publish: 'Publication',
  auto_triage: 'Triage', auto_review: 'Review', auto_retry: 'Automatic retry', completion: 'Completion', block: 'Blocks'};
// dependency_wait is a dependency event with an underscore name; keep it in the Dependencies phase.
const PHASE_ALIAS = {dependency_wait: 'dependency'};
export const phaseOf = kind => { const p = String(kind ?? 'event').split('.')[0] || 'event'; return PHASE_ALIAS[p] ?? p; };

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
  {id: 'env-assignment', label: 'prefixed variable assignments such as API_TOKEN=, MY_SECRET= or DB_PASSWORD=', pattern: /\b([A-Z][A-Z0-9]*(?:_[A-Z0-9]+)*_(?:API_?KEY|ACCESS_?KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|COOKIE)S?\s*[:=]\s*)(?:Bearer\s+)?(?:"[^"]*"|'[^']*'|[^\s,;&]+)/g, replace: '$1[redacted]'},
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
  return `${s.title ?? ''} ${s.goal ?? ''} ${s.agent ?? ''} ${s.id ?? ''} ${s.status ?? ''} ${s.project ?? ''}`.toLowerCase().includes(needle);
}

// filter: all | live | pinned | archived. Pins and archive marks are browser preferences.
export function sessionRows(list, {q = '', filter = 'all', pinned = [], archived = [], also = []} = {}) {
  const pin = new Set(pinned), arch = new Set(archived), extra = new Set(also);
  const rows = (list ?? []).filter(s => sessionMatches(s, q) || extra.has(s.id)).filter(s => {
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
  const rows = list ?? [];
  return {pending: rows.filter(r => r.state === 'pending'),
    settled: rows.filter(r => r.state !== 'pending').sort((a, b) => String(b.delivered_at || b.created_at).localeCompare(String(a.delivered_at || a.created_at)))};
}

// ---- Active jobs for the strip. Only real controller state. ----
// A running card with no open run is `orphan`: the controller reserved an attempt, but no worker reports on it, so it is not shown as live
// work. With the run list not loaded (`runs` null) that is unknown (`orphan: null`), never guessed.
export function activeJobs({cards = [], sessions = [], runs = []} = {}) {
  const runsKnown = Array.isArray(runs);
  runs = runs ?? [];
  const byCard = new Map();
  // A run that is still open on a card that is no longer running (done, archived, canceled, back in ready or review) is stale, not an active job.
  for (const r of runs) {
    if (!r || r.state === 'terminated' || r.terminal) continue;
    const owner = cards.find(c => c.id === r.card_id);
    if (owner && owner.status !== 'running') continue;
    byCard.set(r.card_id, r);
  }
  const jobs = [];
  const running = cards.filter(c => c.status === 'running');
  for (const c of running) {
    const run = byCard.get(c.id);
    const orphan = run ? false : runsKnown ? true : null;
    jobs.push({key: 'card-' + c.id, kind: 'card', id: c.id, label: c.title, sub: run ? `worker ${run.worker}` : runsKnown ? 'no run record: no worker reports' : 'run record not loaded', heartbeat: run?.last_heartbeat ?? null, orphan, live: !!run});
    byCard.delete(c.id);
  }
  // An open run whose card is not loaded (no project open, or a card of another project) is not listed: this page cannot tell whether
  // its card still runs, and the chip could open only a card outside the open project (SH-1, SH-2).
  for (const s of sessions.filter(liveSession)) jobs.push({key: 'ses-' + s.id, kind: 'session', id: s.id, label: sessionLabel(s), sub: `${s.agent} ${s.status}`, heartbeat: null, orphan: false, live: true});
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

// ---- Project setup. Client checks are hints; the controller validates again. ----
export const PROJECT_ACCESS_HINT = 'Check that the controller account can read, write and enter the folder. For containers, check the host folder owner, the container UID and GID, and that the mount is read-write.';
export const projectSetupError = message => /permission denied|read-only file system|EACCES|EROFS|os error 13/i.test(message) && !/UID.*GID/i.test(message)
  ? `${message} ${PROJECT_ACCESS_HINT}` : message;

export function newProjectFolder(root, raw) {
  const name = raw.trim();
  if (!name) return {};
  if (['.', '..', '.git'].includes(name.toLowerCase()) || /[\/\\\p{Cc}]/u.test(name)) {
    return {problem: 'Use one folder name without slashes or control characters. Do not use ".", ".." or ".git".'};
  }
  if (new TextEncoder().encode(name).length > 255) return {problem: 'Shorten the folder name to 255 bytes or less.'};
  if (!root?.can_create || !root.path) return {};
  return {path: `${root.path.replace(/\/+$/, '')}/${name}`};
}

const URL_FORBIDDEN = new Set([' ', '\t', '\n', '\r', ';', '|', '&', '$', '`', "'", '"', '\\']);

// Mirrors crates/harness/src/git_projects.rs validate_ssh_url. Returns '' when the URL
// passes the same rules, or a short reason. An empty field returns '' (nothing to say yet).
export function sshUrlProblem(raw) {
  const url = String(raw ?? '').trim();
  if (!url) return '';
  if (/^https?:\/\//i.test(url)) return 'HTTP and HTTPS URLs are not accepted. Use git@host:path or ssh://host/path.';
  if (/^(git|ftp|file):\/\//i.test(url)) return 'Only git@host:path or ssh://host/path are accepted.';
  const scp = url.startsWith('git@') && url.includes(':');
  const scheme = url.startsWith('ssh://') && url.length > 'ssh://'.length;
  if (!scp && !scheme) return 'Expected git@host:path or ssh://host/path.';
  if ([...url].some(c => URL_FORBIDDEN.has(c))) return 'Contains whitespace or shell metacharacters.';
  const at = url.indexOf('@');
  if (at >= 0) {
    const before = url.slice(0, at), userinfo = before.slice(before.lastIndexOf('//') + (before.includes('//') ? 2 : 0));
    if (userinfo.includes(':')) return 'Passwords and tokens in the URL are not allowed. SSH supplies the credentials.';
  }
  return '';
}

// A checkout path must be absolute: the controller resolves it on its own host.
export function directoryProblem(raw) {
  const dir = String(raw ?? '').trim();
  if (!dir) return '';
  if (/[\0\n\r]/.test(dir)) return 'Contains a control character.';
  if (!dir.startsWith('/')) return 'Use an absolute path on the controller host, starting with /.';
  return '';
}

// Short form for tight places. Keeps the tail, which is the part that tells paths apart.
export function shortPath(path, max = 30) {
  const p = String(path ?? '');
  if (p.length <= max) return p;
  const parts = p.split('/').filter(Boolean);
  let tail = parts.pop() ?? '';
  while (parts.length && `.../${parts[parts.length - 1]}/${tail}`.length <= max) tail = `${parts.pop()}/${tail}`;
  const out = `.../${tail}`;
  return out.length <= max ? out : `.../${tail.slice(0, Math.max(1, max - 8))}...`;
}

// Middle ellipsis for remotes: the host at the start and the repository name at the end both matter.
export function shortMiddle(text, max = 28) {
  const t = String(text ?? '');
  if (t.length <= max) return t;
  const head = Math.ceil((max - 3) * 0.55), tail = max - 3 - head;
  return t.slice(0, head) + '...' + t.slice(t.length - tail);
}

// Remote for display. The server refuses passwords, but strip any userinfo secret anyway.
export function remoteLabel(url) {
  return redactText(String(url ?? '')).replace(/^(ssh:\/\/[^:@/]+):[^@/]*@/, '$1@');
}

// The state of a project's location, from the API record only.
export function locationOf(p) {
  const directory = p?.ssh_location?.directory ?? p?.directory ?? null, remote = p?.git_url ?? null, branch = p?.default_branch ?? null;
  return {directory, remote, branch, enrolled: !!directory, cloned: !!remote};
}

// ---- Searchable selects. Options are built only from controller list responses. ----
// An option is {value, label, sub, keywords}. `value` is the controller id.
export function filterOptions(options, query) {
  const tokens = String(query ?? '').toLowerCase().split(/\s+/).filter(Boolean);
  if (!tokens.length) return options;
  return options.filter(o => {
    const hay = `${o.label} ${o.sub ?? ''} ${o.value} ${o.keywords ?? ''}`.toLowerCase();
    return tokens.every(t => hay.includes(t));
  });
}

export const projectOptions = rows => (rows ?? []).map(p => {
  const {directory} = locationOf(p);
  return {value: p.id, label: p.name || shortId(p.id), sub: `${shortId(p.id)} | ${p.ssh_location ? 'SSH ' : ''}${directory ? shortPath(directory, 34) : 'no directory'}`, keywords: `${directory ?? ''} ${p.git_url ?? ''}`};
});
export const cardOptions = cards => (cards ?? []).map(c => ({value: c.id, label: c.title, sub: `${shortId(c.id)} | ${c.status}`, keywords: c.status}));
export const sessionLabel = s => s.title || s.goal || s.agent || shortId(s.id);
export const sessionOptions = list => (list ?? []).map(s => ({value: s.id, label: sessionLabel(s), sub: `${s.agent} | ${s.status} | ${shortId(s.id)}`, keywords: `${s.goal ?? ''} ${s.agent} ${s.status}`}));
export function runOptions(runs, cards = []) {
  const title = id => cards.find(c => c.id === id)?.title;
  return (runs ?? []).map(r => ({value: r.id, label: title(r.card_id) ?? `card ${shortId(r.card_id)}`, sub: `worker ${r.worker} | ${r.terminal ? r.state + ', ' + r.terminal : r.state} | ${shortId(r.id)}`, keywords: `${r.worker} ${r.state} ${r.terminal ?? ''}`}));
}
export function agentOptions(agents, global = null) {
  const list = [...(agents ?? [])];
  if (global?.name && !list.some(a => a.name === global.name)) list.unshift({...global, _default: true});
  return list.map(a => ({value: a.name, label: a.name, sub: `${a._default ? 'default orchestrator | ' : ''}model ${a.model || 'caller decides'} | tools ${a.tool_allow?.length ?? 0}`}));
}
export const planOptions = plans => (plans ?? []).map(p => ({value: p.id, label: p.title, sub: `${shortId(p.id)} | ${p.status}`, keywords: p.status}));
export const noteOptions = notes => (notes ?? []).map(n => ({value: n.id, label: n.title, sub: shortId(n.id)}));
export const todoOptions = todos => (todos ?? []).map(t => ({value: t.id, label: t.text, sub: `${shortId(t.id)} | ${t.done ? 'done' : 'open'}`}));

// Broadcast recipients are agent names. Known names come from the agent registry, the
// workers of known runs and the agents of known sessions. The controller has no endpoint
// that lists addresses seen in messaging, so nothing else can be offered.
export function recipientOptions({agents = [], global = null, runs = [], sessions = []} = {}) {
  const seen = new Map();
  const add = (name, why) => { if (name && typeof name === 'string') seen.set(name, [...(seen.get(name) ?? []), why]); };
  if (global?.name) add(global.name, 'default orchestrator');
  for (const a of agents) add(a.name, 'defined agent');
  for (const r of runs) add(r.worker, 'run worker');
  for (const s of sessions) add(s.agent, 'session agent');
  return [...seen.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([name, why]) => ({value: name, label: name, sub: [...new Set(why)].join(', ')}));
}


// ---- Kanban workflow (Hermes style). Everything here is derived from API responses. ----
// A parent satisfies a dependency only when it is done or archived. A missing parent is open, as in the controller.
export const closesDependency = status => status === 'done' || status === 'archived';

// The controller supplies the action hints for this card.
export const statusActions = card => card?.allowed_actions ?? [];

const parseJson = text => { try { const v = JSON.parse(text); return v && typeof v === 'object' ? v : null; } catch { return null; } };
const BLOCK_EVENTS = new Set(['card.blocked', 'dependency_wait', 'block.recurrence_triage']);
const CLEARING = new Set(['card.unblocked', 'card.promoted', 'card.resumed', 'card.done', 'card.archived']);
const bySeq = events => [...(events ?? [])].sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0));

// Block records are not served by a read endpoint. The controller writes the full record into the
// event detail (kind, reason, count, source_phase), so the history is read from the card events.
export function blockHistory(events) {
  const out = [];
  for (const e of bySeq(events)) {
    if (e.kind === 'card.done') { out.length = 0; continue; } // completion resets the recurrence counter
    if (!BLOCK_EVENTS.has(e.kind)) continue;
    const p = parseJson(e.detail);
    if (!p || typeof p.kind !== 'string' || typeof p.reason !== 'string') continue; // link waits carry a plain parent id
    out.push({seq: e.seq, at: e.at, event: e.kind, kind: p.kind, reason: p.reason, count: Number(p.count) || 0, sourcePhase: p.source_phase ?? null, toTriage: e.kind === 'block.recurrence_triage'});
  }
  return out;
}

// The block that is in force now, or null. A block that sent the card to triage is not active.
export function activeBlock(events, status) {
  if (status !== 'blocked' && status !== 'todo') return null;
  let last = null;
  for (const e of bySeq(events)) {
    if (CLEARING.has(e.kind)) last = null;
    else if (BLOCK_EVENTS.has(e.kind)) {
      const p = parseJson(e.detail);
      last = p && typeof p.kind === 'string' && typeof p.reason === 'string' && e.kind !== 'block.recurrence_triage'
        ? {seq: e.seq, at: e.at, event: e.kind, kind: p.kind, reason: p.reason, count: Number(p.count) || 0, sourcePhase: p.source_phase ?? null} : null;
    }
  }
  return last;
}

export const BLOCK_RECURRENCE_LIMIT = 2;
// The count a new block would get: same kind and reason as an earlier block adds one. At the limit the card returns to triage.
export function nextBlock(kind, reason, history) {
  const prior = [...history].reverse().find(h => h.kind === kind && h.reason === reason);
  const count = (prior?.count ?? 0) + 1;
  return {count, toTriage: count >= BLOCK_RECURRENCE_LIMIT};
}

// Phase an unblock restores: review for review-origin work, todo while a parent is open, otherwise ready.
export const unblockTarget = (sourcePhase, openParentCount) => (sourcePhase === 'review' ? 'review' : openParentCount > 0 ? 'todo' : 'ready');

export const BLOCK_KINDS = [
  {id: 'needs_input', label: 'Needs input', help: 'A person has to answer or decide. The card moves to blocked.'},
  {id: 'capability', label: 'Capability', help: 'The agent lacks a tool, permission or access. The card moves to blocked.'},
  {id: 'transient', label: 'Transient', help: 'A temporary fault such as an outage or a rate limit. The card moves to blocked.'},
  {id: 'dependency', label: 'Dependency', help: 'Waits for another card. With an open parent the card waits in todo and resumes when the parent completes; without one it is stored as needs_input.'}
];

// Completion contract: the required check names come from the latest completion.contract_set event.
export function contractFrom(events) {
  let found = null;
  for (const e of bySeq(events)) {
    if (e.kind !== 'completion.contract_set') continue;
    const v = (() => { try { return JSON.parse(e.detail); } catch { return null; } })();
    if (Array.isArray(v) && v.every(x => typeof x === 'string')) found = {checks: v, at: e.at, seq: e.seq};
  }
  return found;
}

// One row per required check. A check that is not recorded is not_run, never passed.
export function contractRows(required, checks, checkState) {
  const rows = (checks ?? []);
  const named = n => [...rows].reverse().find(r => r.name === n);
  const req = (required ?? []).map(name => { const r = named(name); return {name, state: r ? checkState(r) : 'not_run', recorded: !!r, row: r ?? null}; });
  const extra = rows.filter(r => !(required ?? []).includes(r.name)).map(r => ({name: r.name, state: checkState(r), recorded: true, row: r}));
  return {required: req, extra};
}

// Edges. `cards` is the loaded GET /api/projects/:id/cards list.
export const parentsOf = (card, cards) => (card?.dependencies ?? []).map(id => cards.find(c => c.id === id) ?? {id, missing: true, title: '', status: 'unknown'});
export const childrenOf = (card, cards) => (card ? cards.filter(c => c.dependencies?.includes(card.id)) : []);
export const openParentsOf = (card, cards) => parentsOf(card, cards).filter(p => p.missing || !closesDependency(p.status));
function walk(startIds, next) { const seen = new Set(), todo = [...startIds]; while (todo.length) { const id = todo.pop(); if (seen.has(id)) continue; seen.add(id); todo.push(...next(id)); } return seen; }
export const descendantsOf = (id, cards) => walk(cards.filter(c => c.dependencies?.includes(id)).map(c => c.id), x => cards.filter(c => c.dependencies?.includes(x)).map(c => c.id));
export const ancestorsOf = (id, cards) => walk(cards.find(c => c.id === id)?.dependencies ?? [], x => cards.find(c => c.id === x)?.dependencies ?? []);
// Cards that can become a parent of `card` without a cycle. A running child cannot take a new edge.
export function parentChoices(card, cards) {
  if (!card || card.status === 'running') return [];
  const skip = new Set([card.id, ...(card.dependencies ?? []), ...descendantsOf(card.id, cards)]);
  return cards.filter(c => !skip.has(c.id));
}
// Cards that can become a child of `card`. Running cards cannot be linked and ancestors would close a cycle.
export function childChoices(card, cards) {
  if (!card) return [];
  const skip = new Set([card.id, ...childrenOf(card, cards).map(c => c.id), ...ancestorsOf(card.id, cards)]);
  return cards.filter(c => !skip.has(c.id) && c.status !== 'running');
}

// Completion metadata as the controller reads it. `checks_passed` is the only key it enforces.
export function completionMetadata({changedFiles = '', verification = '', residualRisk = '', retryNotes = '', checksPassed = []} = {}) {
  const m = {};
  const files = String(changedFiles).split('\n').map(x => x.trim()).filter(Boolean);
  if (files.length) m.changed_files = files;
  if (String(verification).trim()) m.verification = String(verification).trim();
  if (String(residualRisk).trim()) m.residual_risk = String(residualRisk).trim();
  if (String(retryNotes).trim()) m.retry_notes = String(retryNotes).trim();
  m.checks_passed = [...checksPassed];
  return m;
}
export const missingChecks = (required, passed) => (required ?? []).filter(c => !(passed ?? []).includes(c));


// ---- Kanban sections and moves ----
// Default lanes, one per status, used when the project has no saved sections. They are not stored.
export const DEFAULT_SECTIONS = STATUSES.map((status, i) => ({id: 'default-' + status, name: status === 'plan_ready' ? statusLabel(status) : status[0].toUpperCase() + status.slice(1), status, position: i, virtual: true}));

// Columns of the kanban board. A card sits in the first column whose status equals the card's status.
// A card whose status has no column goes to `unmapped` (shown in its own read-only column), so no card is hidden.
// Without saved sections the archived lane exists only while archived cards are being shown.
export function buildColumns(sections, cards, {showArchived = false} = {}) {
  const saved = [...(sections ?? [])].sort((a, b) => a.position - b.position || a.name.localeCompare(b.name));
  const usingDefaults = saved.length === 0;
  const defs = usingDefaults ? DEFAULT_SECTIONS.filter(s => showArchived || s.status !== 'archived' || cards.some(c => c.status === 'archived')) : saved;
  const first = new Map();
  for (const s of defs) if (!first.has(s.status)) first.set(s.status, s.id);
  const columns = defs.map(section => ({section, cards: [], shares: first.get(section.status) !== section.id ? defs.find(d => d.id === first.get(section.status)) : null}));
  const byId = new Map(columns.map(c => [c.section.id, c]));
  const unmapped = [];
  for (const card of cards) {
    const target = first.get(card.status);
    if (target) byId.get(target).cards.push(card); else unmapped.push(card);
  }
  for (const col of columns) col.cards.sort((a, b) => b.priority - a.priority || String(a.created_at).localeCompare(String(b.created_at)));
  return {columns, unmapped, usingDefaults};
}

export const nextSectionPosition = sections => (sections ?? []).reduce((m, s) => Math.max(m, s.position), -1) + 1;
export const sectionOptions = columns => columns.map(c => ({value: c.section.id, label: c.section.name, sub: `status ${c.section.status}${c.shares ? ` (cards show in ${c.shares.name})` : ''}`}));

// ---- Dependency graph ----
export const NODE = {w: 210, h: 58, gapX: 90, gapY: 22, pad: 24};
const clip = (text, n) => (text.length > n ? text.slice(0, n - 1) + '\u2026' : text);
// Layered left-to-right layout. Edges run parent -> child (a card's `dependencies` are its parents).
// Cycles are cut at the edge that closes them: those edges are returned flagged and drawn dashed. A dependency
// that is not among `cards` becomes a labelled placeholder node. `hiddenEdges` counts edges whose card is filtered out.
export function graphLayout(cards, allCards = cards, opts = {}) {
  const {w, h, gapX, gapY, pad} = {...NODE, ...opts};
  const shown = new Map(cards.map(c => [c.id, c])), known = new Set(allCards.map(c => c.id));
  const missing = new Set(), edges = []; let hiddenEdges = 0;
  for (const c of cards) for (const p of c.dependencies ?? []) {
    if (shown.has(p)) edges.push({from: p, to: c.id, cycle: false});
    else if (known.has(p)) hiddenEdges++;
    else { missing.add(p); edges.push({from: p, to: c.id, cycle: false, missing: true}); }
  }
  const ids = [...cards.map(c => c.id), ...missing];
  const out = new Map(ids.map(id => [id, []]));
  for (const e of edges) out.get(e.from).push(e);
  const state = new Map(), cycleIds = new Set();
  const visit = id => { state.set(id, 1); for (const e of out.get(id)) { const s = state.get(e.to); if (s === 1) { e.cycle = true; cycleIds.add(e.from); cycleIds.add(e.to); } else if (!s) visit(e.to); } state.set(id, 2); };
  for (const id of ids) if (!state.get(id)) visit(id);
  const rank = new Map(ids.map(id => [id, 0]));
  const live = edges.filter(e => !e.cycle);
  for (let pass = 0; pass < ids.length; pass++) { let moved = false; for (const e of live) { const r = rank.get(e.from) + 1; if (r > rank.get(e.to)) { rank.set(e.to, r); moved = true; } } if (!moved) break; }
  const layers = new Map();
  for (const id of ids) { const r = rank.get(id); if (!layers.has(r)) layers.set(r, []); layers.get(r).push(id); }
  const order = id => { const c = shown.get(id); return c ? [-c.priority, String(c.created_at)] : [1e9, id]; };
  const nodes = [];
  let height = 0;
  for (const [r, list] of [...layers.entries()].sort((a, b) => a[0] - b[0])) {
    list.sort((a, b) => { const x = order(a), y = order(b); return x[0] - y[0] || String(x[1]).localeCompare(String(y[1])); });
    list.forEach((id, i) => { const card = shown.get(id) ?? null; nodes.push({id, card, missing: !card, x: pad + r * (w + gapX), y: pad + i * (h + gapY), w, h, title: card ? clip(card.title, 26) : clip(shortId(id) || id, 26)}); });
    height = Math.max(height, pad * 2 + list.length * (h + gapY) - gapY);
  }
  const width = pad * 2 + (layers.size ? (Math.max(...layers.keys()) + 1) * (w + gapX) - gapX : 0);
  const at = new Map(nodes.map(n => [n.id, n]));
  for (const e of edges) {
    const a = at.get(e.from), b = at.get(e.to), x1 = a.x + w, y1 = a.y + h / 2, x2 = b.x, y2 = b.y + h / 2;
    if (e.cycle || x2 <= x1) { const lift = Math.min(a.y, b.y) - 14; e.d = `M${x1},${y1} C${x1 + 50},${lift} ${x2 - 50},${lift} ${x2},${y2}`; }
    else { const k = Math.max(30, (x2 - x1) / 2); e.d = `M${x1},${y1} C${x1 + k},${y1} ${x2 - k},${y2} ${x2},${y2}`; }
  }
  return {nodes, edges, width: Math.max(width, 2 * pad + w), height: Math.max(height, 2 * pad + h), cycleIds: [...cycleIds], missing: [...missing], hiddenEdges};
}
export const fitScale = (box, view, max = 1) => Math.max(0.05, Math.min(max, view.width / box.width, view.height / box.height));

// ---- File explorer and path picker ----
// The controller reads the query string without percent-decoding, so slashes stay literal and only the characters that
// would end or alter the query are escaped. Names with those characters cannot be read through the API.
export const encPath = p => String(p ?? '').replace(/[%&#+?=\s]/g, c => '%' + c.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0'));
export const unsafePath = p => /[%&#+?=\s]/.test(String(p ?? ''));
export const joinPath = (dir, name) => (dir ? `${dir.replace(/\/$/, '')}/${name}` : name);
export const parentPath = p => { const i = String(p ?? '').lastIndexOf('/'); return i < 0 ? '' : p.slice(0, i); };
export function humanSize(n) { if (typeof n !== 'number') return 'unknown'; if (n < 1024) return `${n} B`; if (n < 1048576) return `${(n / 1024).toFixed(1)} KiB`; return `${(n / 1048576).toFixed(1)} MiB`; }
// Flatten the loaded directories into the visible tree rows. `dirs` maps a relative path to {entries, loading, error}.
export function treeRows(dirs, expanded, rel = '', depth = 0, out = []) {
  const d = dirs[rel]; if (!d) return out;
  for (const e of d.entries ?? []) {
    const open = e.kind === 'directory' && expanded.has(e.path);
    out.push({entry: e, depth, open, state: e.kind === 'directory' ? dirs[e.path] ?? null : null});
    if (open) { const sub = dirs[e.path]; if (sub?.loading || sub?.error || (sub && !(sub.entries ?? []).length)) out.push({placeholder: sub.loading ? 'loading' : sub.error ? 'error' : 'empty', message: sub.error ?? '', depth: depth + 1, parent: e.path}); else treeRows(dirs, expanded, e.path, depth + 1, out); }
  }
  return out;
}
export const crumbsOf = rel => { const parts = String(rel ?? '').split('/').filter(Boolean); return parts.map((name, i) => ({name, path: parts.slice(0, i + 1).join('/')})); };
// Picker breadcrumbs: the matching root is the first crumb (its full path is the title), then each folder below it.
export function pickerCrumbs(roots, path) {
  const root = [...(roots ?? [])].sort((a, b) => b.length - a.length).find(r => path === r || path.startsWith(r + '/'));
  if (!root) return [];
  const rest = path.slice(root.length).split('/').filter(Boolean);
  return [{name: root.split('/').filter(Boolean).pop() || root, path: root, root: true}, ...rest.map((name, i) => ({name, path: root + '/' + rest.slice(0, i + 1).join('/')}))];
}
export const looksBinary = text => /[\u0000\uFFFD]/.test(String(text ?? '').slice(0, 4096));
export const maskedCount = text => (String(text ?? '').match(/\[redacted[^\]]*\]/gi) ?? []).length;

// Left-rail project search: every word must appear in the name, id, directory or remote (case-insensitive).
export function filterProjects(rows, query) {
  const words = String(query ?? '').toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return rows ?? [];
  return (rows ?? []).filter(r => { const hay = [r.name, r.id, shortId(r.id), locationOf(r).directory, r.git_url].filter(Boolean).join('\n').toLowerCase(); return words.every(w => hay.includes(w)); });
}

// Whether a worker reports on a running card (M7.25). `live`: an open run exists for the card. `orphan`: no open run, so nothing
// works on it although the controller still counts it as running. `unknown`: the run list is not loaded. null: the card is not running.
export function runPresence(card, runs, attempts) {
  if (card?.status !== 'running') return {state: null, attempt: null};
  const attempt = (attempts ?? []).find(a => !a.finished_at) ?? null;
  if (!Array.isArray(runs)) return {state: 'unknown', attempt};
  const open = runs.some(r => r?.card_id === card.id && r.state !== 'terminated' && !r.terminal);
  return {state: open ? 'live' : 'orphan', attempt};
}

// Stalled running cards (GET /api/projects/:id/stalled, M7.25): the controller lists running cards whose open attempt has no recent
// heartbeat, with `reason` and `last_seen`. A row with `stopped: true` is a paused, canceled or blocked card whose attempt is still open,
// because the controller cannot prove that its worker ended. null when the list is not loaded or the card is not listed.
export function stallOf(cardId, rows) {
  return Array.isArray(rows) ? rows.find(r => r?.card_id === cardId) ?? null : null;
}

// Put the card the controller returned (for example from POST /cards/:id/release) into a board payload, without mutating it.
export function applyCard(board, card) {
  if (!board || !card?.id) return board;
  return {...board, cards: (board.cards ?? []).map(c => (c.id === card.id ? {...c, ...card} : c))};
}
