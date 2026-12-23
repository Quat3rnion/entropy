// The reclaim endpoint refuses a threshold that is not a whole number from 1 to its bound, so the form
// says the same thing before the request goes out. Returns the combined complaint, or '' when valid.
export const RECLAIM_MAX_SECS = 86400;
export const RECLAIM_MAX_LIMIT = 100;
// The controller calls a card stalled after 10 minutes without a heartbeat. A shorter time can match a run that still works.
export const RECLAIM_DEFAULT_SECS = 600;
/** The runs that Reclaim marks as failed now: active, no terminal handoff, last heartbeat older than the limit. */
export function reclaimTargets(runs, secs, now) {
  const cutoff = now - Number(secs) * 1000;
  return (runs ?? []).filter(r => r.state === 'active' && !r.terminal && Date.parse(r.last_heartbeat) < cutoff);
}
// GET /api/runs?finished=N holds every open run and the N newest closed runs.
export const RUNS_PAGE = 200;
/** True when the list holds as many closed runs as the page asked for, so older closed runs can be missing. */
export const runsCut = (runs, finished) => (runs ?? []).filter(r => r.terminal || !['active', 'stale'].includes(r.state)).length === finished;
export function reclaimFormError(secs, limit) {
  const check = (name, value, max) => {
    const n = typeof value === 'string' && value.trim() !== '' ? Number(value) : value;
    return Number.isInteger(n) && n >= 1 && n <= max ? '' : `${name} must be a whole number from 1 to ${max}.`;
  };
  return check('Stale after (seconds)', secs, RECLAIM_MAX_SECS) + check('Failure limit', limit, RECLAIM_MAX_LIMIT);
}

// Sessions view helpers (M7.24): transcript search, the unknown state and reconciliation.

// Internal reviewer sessions carry their purpose in the controller-issued ID,
// not in a user-editable goal, agent name or selected profile.
export const isReviewerSession = id => typeof id === 'string' &&
  /^ses-review-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(id);

// The controller percent-decodes the query, so any text can be sent encoded.
// Inside the match `%` is a wildcard for any run of characters and `_` for exactly one;
// the search hint says so. Only text and a project reach the controller.
export const searchSafe = v => /^[A-Za-z0-9._~/@:+-]+$/.test(String(v ?? ''));

// Page size for controller search results. A full page offers an explicit
// continuation built from the last row's updated_at|id; a short page ends the search.
export const SESSION_SEARCH_PAGE = 50;

// The cursor that continues a search page exclusively: the last row's
// `updated_at|id`, or null when the page holds no row.
export const searchCursor = page => {
  const last = page?.[page.length - 1];
  return last ? `${last.updated_at}|${last.id}` : null;
};

// GET path for the project-scoped search of goals and transcripts, or null when
// there is no project or no text to search.
export function sessionSearchPath(project, text) {
  const needle = String(text ?? '').trim();
  if (!project || !needle) return null;
  return `/sessions/search?project=${encodeURIComponent(project)}&q=${encodeURIComponent(needle)}&limit=${SESSION_SEARCH_PAGE}`;
}

// Why the controller search is not used for this text, or '' when it is.
export function searchProblem(project, text) {
  const needle = String(text ?? '').trim();
  if (!needle) return '';
  if (!project) return 'Transcript search needs a project. Choose scope "This project"; until then only goal, agent, id and status are matched here.';
  return '';
}

// The only outcomes the controller accepts for an unknown session. It maps any other value to "completed",
// so the UI never sends anything else.
export const RECONCILE_OUTCOMES = ['completed', 'failed', 'stopped'];
export const canReconcile = s => s?.status === 'unknown';
export const UNKNOWN_HINT = 'The run ended without a trustworthy outcome; reconcile to resolve.';

// The reconcile response carries the status as the controller's enum name ("Completed"). Return the session
// status it confirms, or null when the response does not name one of the three outcomes.
export function reconciledStatus(resp) {
  const s = String(resp?.status ?? '').toLowerCase();
  return RECONCILE_OUTCOMES.includes(s) ? s : null;
}

// Replace the status of one session in a list, keeping every other row unchanged.
export const withStatus = (list, id, status) => list ? list.map(s => (s.id === id ? {...s, status} : s)) : list;

// ---- M7.36: grouping by project and subagent nesting ----
// Rows are sessionRows() output ({s, pinned, archived}). A subagent session (s.parent_id, M73) follows its parent with depth + 1; a child whose
// parent is not in the list stays at the top level, still marked as a subagent. Order otherwise stays as given.
export function nestSessions(rows) {
  const list = rows ?? [], ids = new Set(list.map(r => r.s.id)), kids = new Map();
  for (const r of list) {
    const p = r.s.parent_id;
    if (p && ids.has(p) && p !== r.s.id) { if (!kids.has(p)) kids.set(p, []); kids.get(p).push(r); }
  }
  const out = [], seen = new Set();
  const walk = (r, depth) => {
    if (seen.has(r.s.id)) return; seen.add(r.s.id);
    const children = kids.get(r.s.id) ?? [];
    out.push({...r, depth, subagent: !!r.s.parent_id, children: children.length});
    for (const c of children) walk(c, depth + 1);
  };
  for (const r of list) if (!(r.s.parent_id && ids.has(r.s.parent_id) && r.s.parent_id !== r.s.id)) walk(r, 0);
  for (const r of list) walk(r, 0); // a parent cycle: anything not reached yet stays at the top level
  return out;
}

export const sessionCounts = rows => ({
  running: rows.filter(r => r.s.status === 'running').length,
  unknown: rows.filter(r => r.s.status === 'unknown').length,
  total: rows.length
});

// Groups by project: [{project, name, rows (nested), counts}]. Groups with a running session come first, then the most recently updated.
// `nameOf(id)` gives a display name or ''. Sessions with no project form one group with project ''.
export function groupSessions(rows, nameOf = () => '') {
  const by = new Map();
  for (const r of rows ?? []) { const p = r.s.project || ''; if (!by.has(p)) by.set(p, []); by.get(p).push(r); }
  const latest = list => list.reduce((m, r) => (String(r.s.updated_at ?? '') > m ? String(r.s.updated_at ?? '') : m), '');
  return [...by.entries()].map(([project, list]) => ({project, name: project ? nameOf(project) : '', rows: nestSessions(list), counts: sessionCounts(list), latest: latest(list)}))
    .sort((a, b) => ((b.counts.running > 0) - (a.counts.running > 0)) || b.latest.localeCompare(a.latest) || a.project.localeCompare(b.project));
}

// Project filter choices for the Sessions view: every project the controller lists plus any project a session names.
export function projectFilterOptions(projects, sessions, nameOf = () => '') {
  const seen = new Map();
  for (const p of projects ?? []) if (p?.id) seen.set(p.id, p.name || '');
  for (const s of sessions ?? []) if (s?.project && !seen.has(s.project)) seen.set(s.project, nameOf(s.project));
  const n = id => (sessions ?? []).filter(s => s.project === id).length;
  return [...seen.entries()].map(([id, name]) => ({value: id, label: name || id, sub: `${id} · ${n(id)} ${n(id) === 1 ? 'session' : 'sessions'}`, keywords: id}))
    .sort((a, b) => a.label.localeCompare(b.label));
}

// The result of POST /api/runs/reclaim. `reclaimed` lists the cards of failed runs that keep their status; `blocked` (newer controllers) lists the
// cards that reached the failure limit and were blocked instead; `failed_runs` counts the stale runs marked failed. An older controller sends no blocked list, so nothing is said about it.
export function reclaimText(r) {
  if (!r || typeof r !== 'object') return '';
  const n = Array.isArray(r.reclaimed) ? r.reclaimed.length : 0, b = Array.isArray(r.blocked) ? r.blocked.length : 0;
  const cards = k => `${k} ${k === 1 ? 'card' : 'cards'}`;
  const f = Number.isInteger(r.failed_runs) && r.failed_runs >= 0 ? `Marked ${r.failed_runs} stale ${r.failed_runs === 1 ? 'run' : 'runs'} as failed. ` : '';
  if (!n && !b) return f.trim() || 'No run was marked as failed.';
  return `${f}${n ? `${cards(n)} ${n === 1 ? 'keeps its' : 'keep their'} status until you release ${n === 1 ? 'it' : 'them'}.` : ''}${b ? ` Blocked ${cards(b)} at the failure limit.` : ''}`.trim();
}
