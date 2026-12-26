// Projects page (M7.36). Pure helpers: map GET /api/projects/summary rows, the 7-day cost per project from GET /api/stats, search, sort
// and the archived filter. No fetch, no DOM.
// Contract: GET /api/projects/summary (crates/harness, M7.36) answers one row per project. A count the controller could not read is null
// and is shown as unknown, never as 0. The controller has no project archive: "archived" is a mark saved in this browser only.
import {STATUSES} from './format.js';
import {costText} from './stats.js';

const isNum = v => typeof v === 'number' && Number.isFinite(v);
const count = v => (isNum(v) && v >= 0 ? Math.round(v) : null);
const str = v => (typeof v === 'string' && v ? v : null);

export const SORTS = [['activity', 'Last activity'], ['name', 'Name'], ['cost', '7-day cost']];
export const SHOW = [['active', 'Active'], ['archived', 'Archived'], ['all', 'All']];

/** One summary row as the page uses it. `fallback` rows (from GET /api/projects, older controllers) carry only the name and folder. */
export function summaryRow(raw, {fallback = false} = {}) {
  const r = raw && typeof raw === 'object' ? raw : {};
  const by = r.cards && typeof r.cards === 'object' && r.cards.by_status && typeof r.cards.by_status === 'object' ? r.cards.by_status : null;
  const counts = by
    ? Object.entries(by).map(([status, n]) => ({status, n: count(n)})).filter(c => c.n !== null && c.n > 0)
      .sort((a, b) => rank(a.status) - rank(b.status) || a.status.localeCompare(b.status))
    : null;
  const repo = r.repo && typeof r.repo === 'object'
    ? {branch: str(r.repo.branch), dirty: typeof r.repo.dirty === 'boolean' ? r.repo.dirty : null, changed: count(r.repo.changed_files)}
    : null;
  const sb = r.sandbox && typeof r.sandbox === 'object' ? r.sandbox : null;
  const errors = r.errors && typeof r.errors === 'object' ? Object.fromEntries(Object.entries(r.errors).filter(([, v]) => typeof v === 'string')) : {};
  return {
    id: String(r.id ?? ''), name: typeof r.name === 'string' ? r.name : '', directory: str(r.directory), gitUrl: str(r.git_url ?? r.gitUrl),
    fallback,
    repo, repoError: errors.repo ?? null,
    counts, total: counts ? counts.reduce((s, c) => s + c.n, 0) : null,
    running: count(r.running), stalled: count(r.stalled),
    sessionsActive: count(r.sessions_active), interactionsPending: count(r.interactions_pending),
    lastActivity: str(r.last_activity_at),
    sandbox: sb ? {mode: str(sb.mode), network: str(sb.network), offline: sb.offline === true, localOnly: sb.local_only === true} : null,
    errors
  };
}

const rank = s => { const i = STATUSES.indexOf(s); return i < 0 ? STATUSES.length : i; };

/** Rows from the summary endpoint, or from the plain project list when the summary is absent (every count unknown). */
export function summaryRows(summary, projects) {
  if (Array.isArray(summary)) return summary.filter(r => r && typeof r.id === 'string' && r.id).map(r => summaryRow(r));
  if (Array.isArray(projects)) return projects.filter(p => p && typeof p.id === 'string' && p.id).map(p => summaryRow({id: p.id, name: p.name, directory: p.directory, git_url: p.git_url}, {fallback: true}));
  return [];
}

/** The 7-day window start for GET /api/stats as a UTC date (YYYY-MM-DD). */
export function weekStart(now) {
  const d = new Date(now - 6 * 86400000);
  return d.toISOString().slice(0, 10);
}
export const costPath = (id, now, enc = encodeURIComponent) => `/stats?project=${enc(id)}&from=${weekStart(now)}`;

// GET /api/stats answers totals.cost as an object (crates/harness/src/stats.rs Cost) whose `total` is null when nothing was priced.
// Older controllers answered a number; both read the same. Any other shape is unknown, never 0.
const totalCost = c => (isNum(c) ? c : c && typeof c === 'object' && isNum(c.total) ? c.total : null);

/** Cost state from one stats answer: {state: 'ok'|'error'|'loading', cost, unpriced, requests, text}. */
export function costOf(entry) {
  if (!entry) return {state: 'loading', cost: null, unpriced: null, requests: null, text: 'loading'};
  if (entry.error) return {state: 'error', cost: null, unpriced: null, requests: null, text: 'unavailable', error: entry.error};
  const t = entry.stats?.totals ?? {};
  const cost = totalCost(t.cost), unpriced = count(t.unpriced_requests), requests = count(t.requests);
  if (requests === 0) return {state: 'ok', cost: 0, unpriced: 0, requests: 0, text: 'no requests'};
  return {state: 'ok', cost, unpriced, requests, text: costText(cost, unpriced ?? 0)};
}

/**
 * Lazy 7-day cost reads. A row asks when it is on screen (show) and stops asking when it leaves (hide); `limit` reads run together and
 * each row is read once. refresh() starts a new generation: every row still on screen is read again, an answer from before is dropped,
 * and the last value stays shown until the new one arrives. A row that is off screen at Refresh is read when it comes back.
 * fetch(id) returns a promise of the stats answer; set(id, {stats} | {error}) receives the result.
 */
export function costLoader({fetch, set, limit = 3}) {
  const visible = new Set(), done = new Set(), running = new Map();
  let queue = [], gen = 0;
  const waiting = id => queue.includes(id) || running.get(id) === gen;
  function pump() {
    while (running.size < limit) {
      const i = queue.findIndex(id => !running.has(id));
      if (i < 0) return;
      const [id] = queue.splice(i, 1), g = gen;
      running.set(id, g);
      Promise.resolve().then(() => fetch(id))
        .then(stats => ({stats}), e => ({error: e?.message ?? String(e)}))
        .then(v => { if (g === gen) { done.add(id); set(id, v); } })
        .finally(() => { if (running.get(id) === g) running.delete(id); pump(); });
    }
  }
  return {
    show(id) { visible.add(id); if (!done.has(id) && !waiting(id)) { queue.push(id); pump(); } },
    hide(id) { visible.delete(id); queue = queue.filter(x => x !== id); },
    refresh() { gen++; done.clear(); queue = [...visible]; pump(); },
    stop() { gen++; visible.clear(); queue = []; }
  };
}

const textOf = r => `${r.name} ${r.id} ${r.directory ?? ''} ${r.gitUrl ?? ''} ${r.repo?.branch ?? ''}`.toLowerCase();

/** Search, archived filter and sort. Unknown values sort last in every order. */
export function viewRows(rows, {q = '', sort = 'activity', show = 'active', archived = [], costs = {}} = {}) {
  const arch = new Set(archived), needle = String(q ?? '').trim().toLowerCase();
  const out = rows.filter(r => (show === 'all' || (show === 'archived') === arch.has(r.id)) && (!needle || textOf(r).includes(needle)))
    .map(r => ({...r, archived: arch.has(r.id)}));
  const byName = (a, b) => (a.name || a.id).localeCompare(b.name || b.id);
  const last = (a, b, f) => { const x = f(a), y = f(b); if (x === null && y === null) return 0; if (x === null) return 1; if (y === null) return -1; return 0; };
  if (sort === 'name') out.sort(byName);
  else if (sort === 'cost') {
    const c = r => { const v = costOf(costs[r.id]); return v.state === 'ok' && isNum(v.cost) ? v.cost : null; };
    out.sort((a, b) => last(a, b, c) || ((c(b) ?? 0) - (c(a) ?? 0)) || byName(a, b));
  } else {
    const t = r => r.lastActivity;
    out.sort((a, b) => last(a, b, t) || String(t(b) ?? '').localeCompare(String(t(a) ?? '')) || byName(a, b));
  }
  return out;
}

// Worker sandbox posture (crates/harness/src/sandbox.rs: Mode and Network). One list feeds both the
// read-only display (sandboxText, Projects page) and the control (ProjectSandbox.svelte, Control
// Center), so the words cannot drift apart. The values are the controller's snake_case API values;
// the settings PATCH sends them unchanged. The order follows the controller's Mode enum.
export const SANDBOX_MODES = [
  {value: 'required', label: 'Required', detail: 'No unconfined fallback.'},
  {value: 'best_effort', label: 'Best effort', detail: 'If the sandbox is unavailable, the controller may allow an unconfined run.'},
  {value: 'off', label: 'Off (trusted local)', detail: 'If the controller allows an unconfined run, it has no filesystem isolation.'},
];
export const SANDBOX_NETWORKS = [
  {value: 'none', label: 'None', detail: 'The worker has no network; host loopback is not reachable.'},
  {value: 'host', label: 'Host', detail: 'The worker may use the host network.'},
];

/** The saved posture from one project settings answer: {mode, network}, or null when the controller did not report a usable one. A half-reported posture is unknown. */
export function sandboxPosture(settings) {
  const sb = settings && typeof settings === 'object' ? settings.sandbox : null;
  const mode = sb && SANDBOX_MODES.some(m => m.value === sb.mode) ? sb.mode : null;
  const network = sb && SANDBOX_NETWORKS.some(n => n.value === sb.network) ? sb.network : null;
  return mode !== null && network !== null ? {mode, network} : null;
}

// The sandbox that commands get now: effective_sandbox of the project settings (crates/harness/src/sandbox.rs, Sandbox::effective).
// The controller decides; this only puts its answer into words.
const NOW = {
  required: {none: 'Commands run in the sandbox without network.', host: 'Commands run in the sandbox with the host network.'},
  best_effort: {none: 'Commands run in the sandbox without network. If the sandbox is not available, they can run without it.',
    host: 'Commands run in the sandbox with the host network. If the sandbox is not available, they can run without it.'},
};
const HOST_NOW = 'Commands run on the host, without a sandbox and with network access.';
const PROFILES = {label: 'Open Profiles', view: 'settings', cc: 'profiles'};
const LIMITS = {label: 'About the offline and local-only settings', href: 'https://github.com/Quat3rnion/entropy/wiki/Configuration-Reference#effective-project-sandbox'};
const limitsFix = name => `An admin can change the ${name} setting with the project settings API, not in this panel.`;
const REASONS = {
  specialists: {why: 'This project has specialist profiles, so the saved setting does not apply.',
    fix: 'Do work that needs the host or the network in a project without specialist profiles.', link: PROFILES},
  unverified: {why: 'The controller cannot check the specialist profiles of this project, so the saved setting does not apply.',
    fix: 'Check that the controller account can read and write its profile store.', link: PROFILES},
  offline: {why: 'This project is offline, so commands get no network and do not run without the sandbox.', fix: limitsFix('offline'), link: LIMITS},
  local_only: {why: 'This project is local-only, so commands get no network and do not run without the sandbox.', fix: limitsFix('local-only'), link: LIMITS},
  ssh_keys: {why: 'The controller holds SSH keys, so commands do not run without the sandbox.',
    fix: 'You do not have to change anything while the sandbox is available.',
    refusedFix: 'To run them without the sandbox, remove the key files from ssh-keys/ in the controller state directory; the hosts that use them then stop working.', link: {label: 'Open Hosts', view: 'hosts'}},
  unconfined: {why: 'Network None has no effect while the sandbox is off.', fix: '', link: null},
};
const REFUSING = ['offline', 'local_only', 'ssh_keys'];

/** What commands get now: {kind: 'saved'|'host'|'overruled'|'refused', text, why, fix, link}, or null when the controller did not report it. */
export function effectiveSandbox(settings) {
  const now = sandboxPosture({sandbox: settings?.effective_sandbox});
  if (!now) return null;
  const {reason, note} = settings.effective_sandbox, off = now.mode === 'off';
  const r = REASONS[reason] ?? {why: reason ? str(note) ?? 'The controller does not apply the saved setting.' : '', fix: '', link: null};
  const refused = off && REFUSING.includes(reason), host = off && (!reason || reason === 'unconfined');
  return {
    kind: refused ? 'refused' : host ? 'host' : reason ? 'overruled' : 'saved',
    text: refused ? 'Commands are refused.' : host ? HOST_NOW : off ? 'The controller does not apply the saved setting as it is.' : NOW[now.mode][now.network],
    why: r.why,
    fix: refused ? `Set the sandbox mode to Required to run commands in the sandbox. ${r.refusedFix ?? r.fix}` : r.fix,
    link: r.link,
  };
}

/** Plain words for the sandbox settings, or null when unknown. */
export function sandboxText(sb) {
  if (!sb) return null;
  const net = sb.offline ? 'offline' : sb.localOnly ? 'local only' : sb.network ? `network setting: ${sb.network}` : 'network unknown';
  const mode = SANDBOX_MODES.find(m => m.value === sb.mode);
  return mode ? {mode: mode.label, net, detail: mode.detail} : {mode: sb.mode ?? 'unknown', net, detail: null};
}

export const toggleArchived = (list, id) => (list.includes(id) ? list.filter(x => x !== id) : [...list, id].slice(-200));
