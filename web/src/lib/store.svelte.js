import {api, post, readAll, enc} from './api.js';
import * as prefs from './prefs.js';
import {shortId, makeReceipt, pushReceipt, toggleIn} from './format.js';

const storage = typeof localStorage !== 'undefined' ? localStorage : null;
const initial = prefs.load(storage);
const urlProject = typeof location !== 'undefined' ? new URLSearchParams(location.search).get('project') : '';
if (urlProject) initial.project = urlProject.trim();

export const ui = $state({
  ...initial,
  rail: false, palette: false,
  selected: '', tab: 'overview',
  board: null, settings: null, boardErrors: [], meta: {}, detail: null, loadedAt: 0,
  sessions: null, sessionsError: '', session: '',
  projects: null, projectsError: '',
  health: null, usage: null, usageError: '', runs: null, now: Date.now(),
  receipts: [], lastTick: null,
  busy: false, notice: '', failure: ''
});

if (typeof document !== 'undefined') {
  $effect.root(() => {
    $effect(() => {
      document.documentElement.dataset.theme = ui.theme;
      document.documentElement.dataset.density = ui.density;
    });
    $effect(() => {
      prefs.save(storage, $state.snapshot({
        project: ui.project, view: ui.view, theme: ui.theme, density: ui.density,
        grouped: ui.grouped, recents: ui.recents, pinned: ui.pinned, archived: ui.archived, filters: ui.filters
      }));
    });
  });
}

let boardToken = 0, detailToken = 0;
const ACTIVE = new Set(['ready', 'running', 'paused', 'blocked', 'review']);
const META_CAP = 60;

export const cards = () => ui.board?.cards ?? [];
export const projectRows = () => prefs.projectList(ui.projects, ui.recents);
export const projectLabel = id => prefs.projectName(id, ui.projects, ui.recents) || shortId(id);

// Keep the last good list when a refresh fails, and record the error beside it.
// The rail falls back to browser-remembered projects only while no read has
// succeeded.
export async function refreshProjects() {
  try {
    ui.projects = await api('/projects'); ui.projectsError = '';
    const hit = ui.projects.find(p => p.id === ui.project);
    if (hit?.name) ui.recents = prefs.remember(ui.recents, hit.id, hit.name);
  } catch (e) { ui.projectsError = e.message; }
}

export async function refreshBoard() {
  const project = ui.project;
  if (!project) return;
  const token = ++boardToken;
  const next = await readAll({board: `/board?project=${enc(project)}`, settings: `/projects/${enc(project)}/settings`});
  if (token !== boardToken || project !== ui.project) return;
  ui.board = next.board; ui.settings = next.settings; ui.boardErrors = next.errors; ui.loadedAt = Date.now();
  refreshMeta(project);
}

// Owner and attempt counts are not in the board payload. Read them per card,
// bounded, and show "loading" or "unknown" until they arrive.
async function refreshMeta(project) {
  const list = cards().slice(0, META_CAP);
  await Promise.all(list.map(async card => {
    const known = ui.meta[card.id];
    if (known && !ACTIVE.has(card.status) && known.status === card.status) return;
    const [ws, at] = await Promise.allSettled([api(`/cards/${enc(card.id)}/workspace`), api(`/cards/${enc(card.id)}/attempts`)]);
    if (project !== ui.project) return;
    ui.meta[card.id] = {
      status: card.status,
      owner: ws.status === 'fulfilled' ? (ws.value.file_owner ?? '') : undefined,
      mode: ws.status === 'fulfilled' ? ws.value.mode : undefined,
      attempts: at.status === 'fulfilled' ? at.value.length : undefined
    };
  }));
}

export async function refreshDetail() {
  const id = ui.selected;
  if (!id) return;
  const token = ++detailToken, path = `/cards/${enc(id)}`;
  const next = await readAll({
    card: path, checks: `/checks/${enc(id)}`, attempts: path + '/attempts', events: path + '/events',
    workspace: path + '/workspace', budget: path + '/budget', patch: path + '/patch'
  });
  if (token === detailToken && id === ui.selected) ui.detail = next;
}

export function selectCard(id, tab) {
  ui.selected = id; ui.detail = null; if (tab) ui.tab = tab; else if (!id) ui.tab = 'overview';
  detailToken++;
  if (id) refreshDetail();
}

function rememberUrl() {
  const url = new URL(location.href);
  if (ui.project) url.searchParams.set('project', ui.project); else url.searchParams.delete('project');
  history.replaceState(null, '', url);
}

export function openProject(id, name = '') {
  id = String(id).trim();
  if (!id) return;
  const changed = id !== ui.project;
  ui.project = id; ui.recents = prefs.remember(ui.recents, id, name);
  if (changed) {
    boardToken++; ui.board = null; ui.settings = null; ui.meta = {}; ui.boardErrors = [];
    selectCard(''); ui.sessions = null; ui.session = '';
    refreshSessions();
    ui.notice = ui.failure = '';
  }
  rememberUrl(); ui.rail = false;
  refreshBoard();
}

export function closeProject() {
  ui.project = ''; ui.board = null; ui.settings = null; ui.meta = {}; selectCard(''); rememberUrl();
}

export async function submit(fn, okMessage = '', target = '') {
  if (ui.busy) return false;
  ui.busy = true; ui.failure = ''; ui.notice = '';
  try {
    const r = await fn();
    ui.notice = typeof okMessage === 'function' ? okMessage(r) : okMessage;
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(true, ui.notice, target));
    return true;
  } catch (e) {
    ui.failure = e.message;
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(false, e.message, target));
    return false;
  } finally { ui.busy = false; }
}

export const createProject = name => submit(async () => {
  const p = await post('/projects', {name: name.trim()});
  openProject(p.id, p.name);
  await refreshProjects();
}, 'Project created.');

export const createCard = fields => submit(async () => {
  const r = await post(`/projects/${enc(ui.project)}/cards`, {
    title: fields.title.trim(), body: fields.body, priority: fields.priority,
    dependencies: fields.dependencies
  });
  await refreshBoard(); selectCard(r.id);
}, 'Card created.');

export const cardAction = action => submit(async () => {
  await post(`/cards/${enc(ui.selected)}/${action}`);
  await Promise.all([refreshBoard(), refreshDetail()]);
}, `Card ${action} requested.`, ui.detail?.card?.title ?? cards().find(c => c.id === ui.selected)?.title ?? shortId(ui.selected));

export const dispatchTick = () => submit(async () => {
  const r = await post('/tick', {project_id: ui.project});
  ui.lastTick = {at: new Date().toISOString(), reserved: Array.isArray(r?.reserved) ? r.reserved : []};
  await Promise.all([refreshBoard(), refreshDetail()]);
  return r;
}, r => `Dispatch tick complete. Reserved: ${r?.reserved?.length ?? 0}.`, ui.project ? projectLabel(ui.project) : '');

export async function refreshSessions() {
  try {
    const q = ui.project ? `?project=${enc(ui.project)}` : '';
    ui.sessions = await api('/sessions' + q); ui.sessionsError = '';
  } catch (e) { ui.sessionsError = e.message; }
}

// Controller health, measured by the browser: round-trip time of GET /api/health.
export async function refreshHealth() {
  const t0 = performance.now();
  try {
    const h = await api('/health');
    ui.health = {status: String(h?.status ?? 'unknown'), ms: Math.round(performance.now() - t0), at: Date.now(), error: ''};
  } catch (e) { ui.health = {status: 'unreachable', ms: null, at: Date.now(), error: e.message}; }
}

export async function refreshUsage() {
  try { ui.usage = await api('/usage'); ui.usageError = ''; } catch (e) { ui.usageError = e.message; }
}

export async function refreshRuns() {
  try { ui.runs = await api('/runs'); } catch { /* keep the last list; the Runs tab shows its own error */ }
}

let timer, clockTimer;
export function startPolling() {
  stopPolling();
  const loop = async () => {
    if (!document.hidden && !ui.busy) await Promise.all([refreshHealth(), refreshBoard(), refreshDetail(), refreshSessions(), refreshProjects(), refreshUsage(), refreshRuns()]);
    timer = setTimeout(loop, 5000);
  };
  timer = setTimeout(loop, 5000);
  clockTimer = setInterval(() => { ui.now = Date.now(); }, 2000);
  if (ui.project) refreshBoard();
  refreshHealth(); refreshSessions(); refreshProjects(); refreshUsage(); refreshRuns();
  return stopPolling;
}
export function stopPolling() { clearTimeout(timer); clearInterval(clockTimer); }

export function togglePin(id) { ui.pinned = toggleIn(ui.pinned, id); }
export function toggleArchive(id) {
  const on = !ui.archived.includes(id);
  ui.archived = toggleIn(ui.archived, id);
  if (on) ui.pinned = ui.pinned.filter(x => x !== id);
}
