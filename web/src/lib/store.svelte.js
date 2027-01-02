import {api, post, put, del, readAll, enc, onUnauthorized, keepDetail, readLoad, outcomeUnknown} from './api.js';
import {initialAuth, authReduce, roleOf, needOf, credentials} from './auth.js';
import {clearPush} from './webPush.js';
import {sectionFromSearch, INBOX_SECTION} from './pushInbox.js';
import * as prefs from './prefs.js';
import {shortId, makeReceipt, pushReceipt, toggleIn, applyCard, projectSetupError} from './format.js';
import {moveRefusalText, moveTarget} from './boardText.js';
import {attemptsPayload, autoRunView, DEFAULT_ATTEMPTS} from './autorun.js';
import {readinessTarget} from './catalog.js';
import {cardContexts, cardCompactions} from './context.js';
import * as themes from './themes.js';
import {doneWatcher} from './celebrate.js';
import {metaCards} from './boardMeta.js';
import {leaveDrafts} from './unsaved.js';
import {forgetUnrecorded} from './chatDraft.js';
import * as detailNeeds from './cardDetail.js';
import {pollDelay, POLL_MS} from './poll.js';

const storage = typeof localStorage !== 'undefined' ? localStorage : null;
const initial = prefs.load(storage);
// 2.14: this tab's sync state for the shared preferences and custom themes (see prefs.sync and prefs.syncRecords).
const prefTab = prefs.createTab(storage), themeTab = prefs.createRecordTab(themes.loadCustom(storage));
const THEME_STAMPS = 'entropy.themes.custom.stamps.v1';
// The "Get started" card in the rail can be dismissed in this browser. It comes back when a required step becomes undone again.
const READY_KEY = 'entropy.readiness.dismissed';
const readDismissed = () => { try { return storage?.getItem(READY_KEY) ?? ''; } catch { return ''; } };
const urlProject = typeof location !== 'undefined' ? new URLSearchParams(location.search).get('project') : '';
if (urlProject) initial.project = urlProject.trim();
// The view is part of the address, so the browser Back button returns to the previous view (a new history entry per view change).
const urlView = typeof location !== 'undefined' ? new URLSearchParams(location.search).get('view') : '';
if (urlView && prefs.VIEWS.includes(urlView)) initial.view = urlView;
const urlCard = typeof location !== 'undefined' ? new URLSearchParams(location.search).get('card') : '';
const overviewLink = urlCard && new URLSearchParams(location.search).get('tab') === 'overview';
const urlCC = urlView === 'settings' && sectionFromSearch(location.search);

const systemQuery = typeof matchMedia === 'function' ? matchMedia('(prefers-color-scheme: dark)') : null;
// Navigation is also bound directly by tabs, the palette and keyboard shortcuts.
const navigation = $state({view: initial.view, tab: urlProject && urlCard && !overviewLink ? 'publish' : 'overview', session: ''});
const blankFilter = () => ({status: [], owner: 'all', priority: 'all', search: '', showArchived: false});
const viewFilters = $state({board: {...initial.filters, status: [...initial.filters.status]}, queue: blankFilter(), activity: blankFilter()});
const filterScope = () => (['board', 'queue', 'activity'].includes(navigation.view) ? navigation.view : 'board');
export const ui = $state({
  ...initial,
  get filters() { return viewFilters[filterScope()]; },
  set filters(value) { viewFilters[filterScope()] = value; },
  get view() { return navigation.view; },
  set view(value) { if (value !== navigation.view && leaveDrafts()) navigation.view = value; },
  get tab() { return navigation.tab; },
  set tab(value) { if (value !== navigation.tab && leaveDrafts('card')) navigation.tab = value; },
  customThemes: themes.loadCustom(storage), systemDark: systemQuery ? systemQuery.matches : true,
  rail: false, projectSwitcher: false, palette: false, cc: urlCC || 'health', ccFocus: null,
  selected: urlProject && urlCard ? urlCard : '',
  board: null, settings: null, boardErrors: [], meta: {}, metaState: {state: 'idle', project: '', error: ''}, detail: null, loadedAt: 0,
  sessions: null, sessionsError: '',
  get session() { return navigation.session; },
  set session(value) { if (value !== navigation.session && leaveDrafts('session')) navigation.session = value; },
  projects: null, projectsError: '',
  sections: null, sectionsError: '', moving: {}, workflowTarget: '', chat: {}, chatHistory: {}, chatModel: {},
  cardList: null, cardsError: '', forgeLinks: null, forgeLinksError: '', agents: null, agentsGlobal: null, agentsError: '',
  health: null, usage: null, usageError: '', runs: null, now: Date.now(),
  stalled: null, stalledError: '', stalledAbsent: false, cardCtx: null, cardCtxError: '', cardCompactions: null, transcriptRev: 0, convoFocus: null,
  cardSpending: null,
  interactions: null, interactionsError: '', interactionsAbsent: false, interactionsRev: 0, chatOpenSession: '',
  receipts: [], lastTick: null, readiness: null, readinessError: '', readyDismissed: readDismissed(), createOpen: false,
  busy: false, pending: {}, notice: '', failure: '', celebration: null,
  auth: initialAuth()
});

if (typeof document !== 'undefined') {
  if (urlCC) {
    const url = new URL(location.href);
    url.searchParams.delete('cc');
    history.replaceState(history.state, '', url);
  }
  globalThis.navigator?.serviceWorker?.addEventListener('message', event => {
    if (event.origin !== location.origin || event.data?.kind !== 'open-inbox') return;
    if (ui.view === 'settings' && ui.cc !== INBOX_SECTION && !leaveDrafts()) return;
    ui.view = 'settings';
    if (ui.view !== 'settings') return;
    ui.cc = INBOX_SECTION;
    ui.rail = false;
  });
  $effect.root(() => {
    // M7.35: apply the active theme's tokens on :root, and cache the pair for public/theme-init.js (first paint without a flash).
    $effect(() => {
      const root = document.documentElement, t = activeTheme();
      root.dataset.theme = t.mode; root.dataset.themeId = t.id; root.style.colorScheme = t.mode;
      for (const k of themes.TOKENS) root.style.setProperty(`--${k}`, t.tokens[k]);
      root.dataset.density = ui.density;
      try { storage?.setItem(themes.CACHE_KEY, JSON.stringify(themes.cacheOf(themePrefs(), ui.customThemes))); } catch { /* storage may be unavailable */ }
    });
    $effect(() => { $state.snapshot(ui.customThemes); syncCustomThemes(); });
    systemQuery?.addEventListener?.('change', e => { ui.systemDark = e.matches; });
    let seeded = false;
    $effect(() => {
      const view = ui.view, url = new URL(location.href);
      if (url.searchParams.get('view') === view) { seeded = true; return; }
      url.searchParams.set('view', view);
      if (seeded) history.pushState(null, '', url); else history.replaceState(null, '', url);
      seeded = true;
    });
    window.addEventListener('popstate', () => {
      const v = new URLSearchParams(location.search).get('view');
      if (v && prefs.VIEWS.includes(v) && v !== ui.view) ui.view = v;
      rememberUrl(); // an older entry may carry another project in its address; the open project wins
    });
    $effect(() => { $state.snapshot(prefsOf()); syncPrefs(); });
    // Another tab saved: take its changes to the keys this tab did not change. Its place (project, view, filters, board mode) stays its own.
    window.addEventListener('storage', e => {
      if (e.storageArea !== storage) return;
      if (e.key === prefs.KEY || e.key === null) syncPrefs();
      if (e.key === themes.CUSTOM_KEY || e.key === THEME_STAMPS || e.key === null) syncCustomThemes();
    });
  });
}

function prefsOf() {
  const out = {};
  for (const k of Object.keys(prefs.DEFAULTS)) out[k] = ui[k];
  return out;
}
// Merge this tab's preferences with the stored copy, write the result, and take over what another tab changed. The sync runs
// at once, in the same task as the change, so a reload or a closed tab right after a change keeps it. Reads, merges and writes
// of two tabs can still overlap (separate processes); the stamped merge makes them converge at the next storage event without
// losing either change or showing an older value (prefs.sync). A failed write keeps this tab's stamps, so the change is written
// by the next sync and is never reverted.
function syncPrefs() {
  const {patch} = prefs.sync(storage, prefTab, $state.snapshot(prefsOf()));
  Object.assign(ui, patch);
}
const themeKey = t => JSON.stringify([t.id, t.name, t.mode, t.contrast, t.source, t.tokens]);
function syncCustomThemes() {
  const local = $state.snapshot(ui.customThemes);
  const r = prefs.syncRecords(storage, themeTab, local, {
    stampsKey: THEME_STAMPS, key: themeKey,
    // Storage that cannot be read merges nothing: an empty list would delete the other tabs' themes.
    read: () => { storage?.getItem(themes.CUSTOM_KEY); return themes.loadCustom(storage); },
    write: list => themes.saveCustom(storage, list)
  });
  if (r.value.map(themeKey).join('\n') !== local.map(themeKey).join('\n')) ui.customThemes = r.value;
}

// ---------- themes (M7.35) ----------
const themePrefs = () => ({theme: ui.theme, themeFollow: ui.themeFollow, themeDark: ui.themeDark, themeLight: ui.themeLight});
/** The theme in use now. */
export const activeTheme = () => themes.activeTheme(themePrefs(), ui.customThemes, ui.systemDark);
/** The dark and light theme of the pair. */
export const themePair = () => themes.pairOf(themePrefs(), ui.customThemes);
/** Pin one theme: it becomes its mode's half of the pair and system following stops. */
export function useTheme(t) { Object.assign(ui, themes.chooseFixed(themePrefs(), t)); }
/** The header quick switch: the dark or light theme of the pair, fixed. */
export function useMode(mode) { ui.themeFollow = false; ui.theme = mode === 'light' ? 'light' : 'dark'; }

// The reads that a board refresh starts after the board itself. Only the poll waits for them.
let boardToken = 0, detailToken = 0, boardReads;

// Card options come from GET /api/projects/:id/cards. The board payload is the fallback for display only.
export const cards = () => ui.board?.cards ?? [];
export const cardChoices = () => ui.cardList ?? [];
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
  // A read that failed keeps the last good board beside the error instead of blanking the page:
  // only the first read has nothing to keep. The error banner still says what could not be read.
  if (next.board) { ui.board = next.board; ui.loadedAt = Date.now(); }
  if (next.settings) ui.settings = next.settings;
  ui.boardErrors = next.errors;
  noteDone(project, next.board?.cards);
  boardReads = Promise.all([refreshMeta(project), refreshCardList(), refreshSections(), refreshForgeLinks(), refreshStalled(), refreshCardContext(), refreshInteractions(), refreshCardSpending(project, token)]);
}

// M7.38: cards this browser sees move to done. Only a confirmed controller read counts (an optimistic local move can still be refused), and
// local writes (move, complete, release) all read the board again, so they arrive here too. Components watch ui.celebration.seq.
const doneWatch = doneWatcher();
let celebrationSeq = 0;
function noteDone(project, cards) {
  const done = doneWatch.observe(project, cards, Date.now());
  if (done.length) ui.celebration = {seq: ++celebrationSeq, project, cards: done};
}

// Pending operator interactions of the project (M7.31): the inbox. Read with every board load (the 5s cadence), and after an answer. An older
// controller answers 404; the inbox then says it cannot tell, and shows no count.
let interactionsToken = 0;
export async function refreshInteractions() {
  const project = ui.project, my = ++interactionsToken, live = liveProject();
  if (!project) { ui.interactions = null; ui.interactionsError = ''; ui.interactionsAbsent = false; return; }
  try {
    const rows = await api(`/interactions?project=${enc(project)}&state=pending`);
    if (my !== interactionsToken || !live()) return;
    ui.interactions = Array.isArray(rows) ? rows : []; ui.interactionsError = ''; ui.interactionsAbsent = false;
  } catch (e) {
    if (my !== interactionsToken || !live()) return;
    ui.interactionsAbsent = e.status === 404; ui.interactionsError = ui.interactionsAbsent ? '' : e.message; if (ui.interactionsAbsent) ui.interactions = null;
  }
}
// After the operator answered or declined: the inbox, and the card the interaction belongs to (it is eligible again).
export function interactionResolved(row) {
  ui.interactionsRev++;
  refreshInteractions();
  if (row?.card_id) { refreshBoard(); if (ui.selected === row.card_id) refreshDetail(); ui.transcriptRev = (ui.transcriptRev ?? 0) + 1; }
}
// Open the place an interaction belongs to: its card in the inspector, or its chat session.
export function openInteraction(r) {
  if (r?.card?.id) { ui.view = 'board'; selectCard(r.card.id, 'overview'); }
  else { ui.chatOpenSession = r?.session?.id ?? ''; ui.view = 'chat'; }
  ui.rail = false;
}

// Stalled running cards (M7.25): the controller decides what is stalled (no heartbeat for 10 minutes by default). An older controller
// answers 404; then the list stays null and the page says it cannot tell.
export async function refreshStalled() {
  const project = ui.project, live = liveProject();
  if (!project) { ui.stalled = null; return; }
  try {
    const rows = await api(`/projects/${enc(project)}/stalled`);
    if (live()) { ui.stalled = Array.isArray(rows) ? rows : []; ui.stalledError = ''; ui.stalledAbsent = false; }
  } catch (e) {
    if (!live()) return;
    ui.stalled = null; ui.stalledAbsent = /\(404\)$/.test(e.message); ui.stalledError = ui.stalledAbsent ? '' : e.message;
  }
}

// Context occupancy of the project's cards (M7.27): one read per board refresh, never one per card. Cards never measured are absent.
export async function refreshCardContext() {
  const project = ui.project, live = liveProject();
  if (!project) { ui.cardCtx = ui.cardCompactions = null; ui.cardCtxError = ''; return; }
  try {
    const r = await api(`/projects/${enc(project)}/context`);
    if (live()) { ui.cardCtx = cardContexts(r); ui.cardCompactions = cardCompactions(r); ui.cardCtxError = ''; }
  } catch (e) { if (live()) ui.cardCtxError = e.message; }
}
export const cardContextOf = id => ui.cardCtx?.[id] ?? null;
/** The recorded compactions of a card: {total, runs}, or null when they are not known. */
export const cardCompactionsOf = id => (ui.cardCompactions ? ui.cardCompactions[id] ?? {total: 0, runs: []} : null);
export const cardSpendingOf = id => ui.cardSpending?.[id] ?? null;

async function refreshCardSpending(project, token) {
  try {
    const rows = await api(`/projects/${enc(project)}/spending/cards`);
    if (token === boardToken && project === ui.project) ui.cardSpending = rows;
  } catch (e) {
    // A busy controller (503) says nothing about the spend: keep the last data.
    if (e.status !== 503 && token === boardToken && project === ui.project) ui.cardSpending = null;
  }
}

export async function refreshCardList() {
  const project = ui.project, live = liveProject();
  if (!project) { ui.cardList = null; ui.cardsError = ''; return; }
  try {
    const list = await api(`/projects/${enc(project)}/cards`);
    if (live()) { ui.cardList = list; ui.cardsError = ''; }
  } catch (e) { if (live()) ui.cardsError = e.message; }
}

// GitLab links of the whole project, read once per board refresh (one request, not one per card). The board badges and the inspector read them.
export async function refreshForgeLinks() {
  const project = ui.project, live = liveProject();
  if (!project) { ui.forgeLinks = null; ui.forgeLinksError = ''; return; }
  try {
    const list = await api(`/projects/${enc(project)}/forge/links`);
    if (live()) { ui.forgeLinks = Array.isArray(list) ? list : []; ui.forgeLinksError = ''; }
  } catch (e) { if (live()) ui.forgeLinksError = e.message; }
}
export const forgeLinksOf = id => (ui.forgeLinks ?? []).filter(l => l.card_id === id);

export async function refreshSections() {
  const project = ui.project, live = liveProject();
  if (!project) { ui.sections = null; ui.sectionsError = ''; return; }
  try {
    const list = await api(`/projects/${enc(project)}/sections`);
    if (live()) { ui.sections = list; ui.sectionsError = ''; }
  } catch (e) { if (live()) ui.sectionsError = e.message; }
}

export async function refreshAgents() {
  try { const r = await api('/agents'); ui.agents = r.agents ?? []; ui.agentsGlobal = r.global ?? null; ui.agentsError = ''; }
  catch (e) { ui.agentsError = e.message; }
}

// 3.01: owner and attempt counts are not in the board payload. One project-scoped summary read per board refresh gives them for
// every card, so the number of reads does not depend on the number of cards. There is no per-card fallback: a failed read is
// ui.metaState.state 'unavailable' with its error, and ui.meta is empty, so no view filters or shows an old project's owners.
let metaToken = 0;
const idleMeta = () => ({state: 'idle', project: '', error: ''});
function resetMeta() { metaToken++; ui.meta = {}; ui.metaState = idleMeta(); }
async function refreshMeta(project) {
  const my = ++metaToken, generation = accountGeneration;
  // A poll keeps the current ready or unavailable state until the answer arrives, so cells do not flash to "loading".
  if (ui.metaState.project !== project || ui.metaState.state === 'idle') ui.metaState = {state: 'loading', project, error: ''};
  const current = () => my === metaToken && project === ui.project && generation === accountGeneration;
  try {
    const payload = await api(`/board/meta?project=${enc(project)}`);
    if (!current()) return;
    const meta = metaCards(payload, project);
    if (!meta) throw new Error('The controller answered with metadata for another project or in an unknown format.');
    ui.meta = meta; ui.metaState = {state: 'ready', project, error: ''};
  } catch (e) {
    if (!current()) return;
    ui.meta = {};
    ui.metaState = {state: 'unavailable', project, error: e.status === 404 ? 'This controller has no board metadata summary (GET /api/board/meta answered 404). Update the controller to see owners and attempts.' : e.message};
  }
}

// 3.04: read the card, its attempts, and only the evidence that the open inspector tab shows (see cardDetail.js).
// A read that failed keeps the last good value of its section while the attempt key is the same, so one bad read
// cannot make the drawer flash; the banner lists what failed. When the key changes (another attempt, a new status,
// another account), the evidence of the open tab is read again before the drawer shows the new key, and the other
// cached evidence is dropped, so evidence of an older attempt is never shown as current.
async function readDetail(id, read) {
  const path = `/cards/${enc(id)}`;
  const paths = {card: path, attempts: path + '/attempts', checks: `/checks/${enc(id)}`, events: path + '/events',
    workspace: path + '/workspace', budget: path + '/budget', patch: path + '/patch'};
  const childRead = read.includes('children') ? api(path + '/children').then(children => ({children}), childrenError => ({childrenError})) : null;
  const next = await readAll(Object.fromEntries(Object.entries(paths).filter(([key]) => key === 'card' || key === 'attempts' || read.includes(key))));
  if (childRead) Object.assign(next, await childRead);
  return next;
}

export async function refreshDetail() {
  const id = ui.selected, tab = ui.tab;
  if (!id) return;
  const token = ++detailToken, generation = accountGeneration;
  const current = () => token === detailToken && id === ui.selected && generation === accountGeneration;
  const prev = ui.detail?.card?.id === id ? ui.detail : null;
  const read = detailNeeds.toRead(prev, tab);
  const next = await readDetail(id, read);
  if (!current()) return;
  let merged = detailNeeds.mergeDetail(prev, next, read, generation, Date.now());
  if (prev && merged.key !== prev.key) {
    // The evidence of this round may have been read before the change: read it again under the new key.
    const base = detailNeeds.withoutEvidence(merged), again = detailNeeds.toRead(base, tab);
    const second = await readDetail(id, again);
    if (!current()) return;
    merged = detailNeeds.mergeDetail(base, second, again, generation, Date.now());
  }
  ui.detail = merged;
  // The operator opened another tab while this round was in progress: read what that tab shows now. A failed read is null,
  // not undefined, so this ends after one more round.
  if (detailNeeds.missing(merged, ui.tab)) return refreshDetail();
}
// Opening a tab reads its evidence when it is not loaded or older than one poll.
export function refreshDetailFor(tab) {
  if (ui.selected && detailNeeds.stale(ui.detail?.card?.id === ui.selected ? ui.detail : null, tab, Date.now())) return refreshDetail();
}

export function selectCard(id, tab) {
  // The same card keeps its detail, so the forms around the tabs stay mounted; only another tab removes a form.
  const same = id === ui.selected;
  if (!same && !leaveDrafts('card', 'inspector')) return false;
  if (same && tab && tab !== ui.tab && !leaveDrafts('card')) return false;
  ui.workflowTarget = '';
  // The guard above has already checked the outgoing card. Do not ask
  // again after detaching its detail but before the inspector unmounts.
  if (tab) navigation.tab = tab; else if (!id) navigation.tab = 'overview';
  ui.selected = id; if (!same) ui.detail = null;
  if (typeof location !== 'undefined' && new URL(location.href).searchParams.has('card')) {
    const url = new URL(location.href);
    if (id) url.searchParams.set('card', id); else url.searchParams.delete('card');
    if (id && navigation.tab === 'overview') url.searchParams.set('tab', 'overview');
    else url.searchParams.delete('tab');
    history.replaceState(null, '', url);
  }
  detailToken++;
  if (id) refreshDetail();
}

function rememberUrl() {
  const url = new URL(location.href);
  url.searchParams.set('view', ui.view);
  if (ui.project) url.searchParams.set('project', ui.project); else url.searchParams.delete('project');
  history.replaceState(null, '', url);
}

export function openProject(id, name = '') {
  id = String(id).trim();
  if (!id) return;
  const changed = id !== ui.project;
  if (changed && !leaveDrafts()) return false;
  ui.project = id; ui.recents = prefs.remember(ui.recents, id, name);
  if (changed) {
    clearProjectContext();
    refreshSessions();
  }
  rememberUrl(); ui.rail = false;
  refreshBoard();
}

// 2.14: a project context is one stay in a project. Closing or changing the project starts a new context; a read or a
// scoped action that started in an older one cannot write its data, errors or banners into the new one, even when the
// same project opens again. Called after the draft guard: nothing here asks again.
let projectGeneration = 0;
function liveProject() {
  const project = ui.project, generation = projectGeneration;
  return () => project === ui.project && generation === projectGeneration;
}
function clearProjectContext() {
  projectGeneration++;
  doneWatch.reset(); ui.celebration = null;
  boardToken++; interactionsToken++;
  ui.board = null; ui.settings = null; resetMeta(); ui.boardErrors = []; ui.loadedAt = 0;
  ui.cardList = null; ui.cardsError = ''; ui.forgeLinks = null; ui.forgeLinksError = ''; ui.sections = null; ui.sectionsError = '';
  ui.stalled = null; ui.stalledError = ''; ui.stalledAbsent = false; ui.cardCtx = ui.cardCompactions = null; ui.cardCtxError = ''; ui.cardSpending = null;
  ui.interactions = null; ui.interactionsError = ''; ui.interactionsAbsent = false; ui.lastTick = null;
  selectCard(''); resetSessions();
  ui.notice = ui.failure = '';
}

// The place keyboard focus goes for "projects": the search box when the list exists, otherwise (loading, or no project yet) the rail's
// "All projects" link to the Projects page, which the rail always renders.
export const projectFocusTarget = () => document.getElementById('rail-project-search') ?? document.getElementById('rail-all-projects');

// Move keyboard focus to the project list in the left rail. Below 761px the rail is a slide-over, so open it first.
export function focusProjects() {
  ui.projectSwitcher = true;
}

export function closeProject() {
  if (!leaveDrafts()) return false;
  ui.project = '';
  clearProjectContext(); rememberUrl();
  return true;
}

export const isBusy = key => Object.hasOwn(ui.pending, key);
let accountGeneration = 0;
export async function submit(fn, okMessage = '', target = '', {concurrent = false, key = '', label = ''} = {}) {
  const exclusive = !key && !concurrent;
  if (key ? isBusy(key) : exclusive && ui.busy) return false;
  const project = ui.project, generation = accountGeneration, here = liveProject();
  if (key) ui.pending[key] = {label: label || 'Working', started: Date.now(), project};
  if (exclusive) ui.busy = true;
  ui.failure = '';
  if (!key) ui.notice = '';
  try {
    const r = await fn();
    if (generation !== accountGeneration) return true;
    const message = typeof okMessage === 'function' ? okMessage(r) : okMessage;
    if (here()) ui.notice = message;
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(true, message, target));
    return true;
  } catch (e) {
    if (generation !== accountGeneration) return false;
    keepDetail(e); // a reworded error (for example a board move refusal) keeps its "Request details"
    // The form shows an edit conflict itself, with the newer values. A second message above it would call it a failed request.
    if (here()) ui.failure = e.conflict ? '' : e.message;
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(false, e.message, target));
    return false;
  } finally {
    if (key && generation === accountGeneration) delete ui.pending[key];
    if (exclusive) ui.busy = false;
  }
}

async function projectPost(path, body) {
  try { return await post(path, body); }
  catch (cause) {
    const message = projectSetupError(cause.message);
    if (message === cause.message) throw cause;
    throw new Error(message, {cause});
  }
}

export async function createProject(name, root) {
  const here = liveProject(), account = accountGeneration;
  let created;
  const ok = await submit(async () => {
    created = await projectPost('/projects', {name: name.trim(), root});
    await refreshProjects();
  }, 'Project created.');
  if (ok && here() && account === accountGeneration && openProject(created.id, created.name) !== false) {
    ui.notice = 'Project created.';
  }
  return ok;
}

// Clone runs Git on the controller host and can be slow, so allow a longer timeout.
export async function cloneProject(name, gitUrl) {
  if (ui.busy) return false;
  const known = new Set((ui.projects ?? []).map(p => p.id)), label = name.trim();
  ui.busy = true; ui.failure = ''; ui.notice = '';
  try {
    const p = await post('/projects/clone', {name: label, git_url: gitUrl.trim()}, 180000);
    await refreshProjects(); openProject(p.id, p.name);
    ui.notice = `Cloned ${p.git_url ?? 'remote'} into project ${p.name}.`;
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(true, ui.notice, label));
    return true;
  } catch (e) {
    // The controller creates the project record before it runs Git. Read the list again and
    // say so if an empty record was left behind, so the operator is not surprised later.
    await refreshProjects();
    const left = (ui.projects ?? []).filter(p => !known.has(p.id) && !p.directory);
    const names = left.map(p => `${p.name} (${shortId(p.id)})`).join(', ');
    ui.failure = e.message + (!left.length ? '' : outcomeUnknown(e) ? ` The project list has a record without a directory now: ${names}.`
      : ` The controller kept an empty project record from this attempt: ${names}. It has no directory.`);
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(false, ui.failure, label));
    return false;
  } finally { ui.busy = false; }
}

// Associate an existing checkout with a project the controller already has.
const enrollDirectory = (id, directory, options) => projectPost(`/projects/${enc(id)}/location`, {directory, ...options});
export const locateProject = (id, directory, label = '', options = {}) => submit(async () => {
  const p = await enrollDirectory(id, directory, options);
  await refreshProjects();
  return p;
}, p => `Imported ${p.directory ?? directory.trim()}${p.default_branch ? ` on branch ${p.default_branch}` : ''}.`, label || shortId(id));

// Create a project, then enroll a checkout. Two controller calls; if the second fails the
// project exists without a location and the error says so.
export async function createAndLocate(name, directory, options = {}, onPartial) {
  if (ui.busy) return false;
  ui.busy = true; ui.failure = ''; ui.notice = '';
  let created = null;
  try {
    created = await projectPost('/projects', {name: name.trim()});
    const p = await enrollDirectory(created.id, directory, options);
    await refreshProjects(); openProject(p.id, p.name);
    ui.notice = `Created ${p.name} and imported ${p.directory ?? directory.trim()}${p.default_branch ? ` on branch ${p.default_branch}` : ''}.`;
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(true, ui.notice, name.trim()));
    return true;
  } catch (e) {
    ui.failure = created ? `Project ${created.name} was created, but the ${outcomeUnknown(e) ? 'result of the directory import is not known' : 'directory import failed'}: ${e.message}` : e.message;
    ui.receipts = pushReceipt(ui.receipts, makeReceipt(false, ui.failure, name.trim()));
    if (created) { await refreshProjects(); onPartial?.(created); }
    return false;
  } finally { ui.busy = false; }
}

export const createCard = fields => submit(async () => {
  const r = await post(`/projects/${enc(ui.project)}/cards`, {
    title: fields.title.trim(), body: fields.body, priority: fields.priority,
    dependencies: fields.dependencies
  });
  await refreshBoard(); selectCard(r.id);
}, 'Card created.');

const selectedTitle = () => ui.detail?.card?.title ?? cards().find(c => c.id === ui.selected)?.title ?? shortId(ui.selected);
const reload = () => Promise.all([refreshBoard(), refreshDetail(), refreshCardList()]);

// Release the attempt of a listed card (POST /api/cards/:id/release). A stalled running card goes to ready; a stopped card keeps its status. Only the operator does this; nothing calls it on a timer.
// The controller answers with the card, which replaces the board row at once; the board, detail and stalled list are then read again.
export const releaseCard = (id, title = '') => submit(async () => {
  const card = await post(`/cards/${enc(id)}/release`);
  ui.board = applyCard(ui.board, card);
  if (ui.detail?.card?.id === card?.id) ui.detail = {...ui.detail, card: {...ui.detail.card, ...card}};
  await Promise.all([reload(), refreshStalled(), refreshRuns()]);
  return card;
}, c => `Released "${c?.title ?? title}". Its status is ${c?.status ?? 'unknown'}.`, title, {key: `card:${id}`, label: 'Releasing card'});

export const cardAction = action => submit(async () => {
  const r = await post(`/cards/${enc(ui.selected)}/${action}`);
  await reload();
  return r;
}, r => `Card ${action} accepted. It is now ${r?.status ?? 'updated'}.`, selectedTitle(), {key: `card:${ui.selected}`, label: 'Updating card'});

// Workflow operations on the selected card (specify, block, unblock, changes, reopen-review, archive, complete, contract).
// The notice names the status the controller reports back, not the one the page expected.
export const workflow = (op, payload, message) => submit(async () => {
  const r = await post(`/cards/${enc(ui.selected)}/${op}`, payload);
  await reload();
  return r;
}, r => (typeof message === 'function' ? message(r) : message), selectedTitle(), {key: `card:${ui.selected}`, label: 'Updating workflow'});

// Edge parent -> child. The link and unlink endpoints live on the parent.
export const linkEdge = (parentId, childId, label) => submit(async () => {
  await post(`/cards/${enc(parentId)}/link`, {child_id: childId}); await reload();
}, `Linked: ${label}.`, selectedTitle());
export const unlinkEdge = (parentId, childId, label) => submit(async () => {
  await post(`/cards/${enc(parentId)}/unlink`, {child_id: childId}); await reload();
}, `Unlinked: ${label}.`, selectedTitle());

// ---- Sections and moves ----
export const createSection = (name, status, position) => submit(async () => {
  const r = await post(`/projects/${enc(ui.project)}/sections`, {name: name.trim(), status, position});
  await refreshSections(); return r;
}, r => `Section "${r.name}" created, mapped to ${r.status}.`, name.trim());

export const deleteSection = section => submit(async () => {
  await del(`/sections/${enc(section.id)}`); await refreshSections();
}, `Section "${section.name}" deleted. Cards keep their status.`, section.name);

// Rename has no endpoint: delete and create again with the same status and position. The id changes.
export const renameSection = (section, name) => submit(async () => {
  await del(`/sections/${enc(section.id)}`);
  try { await post(`/projects/${enc(ui.project)}/sections`, {name: name.trim(), status: section.status, position: section.position}); }
  catch (e) { await post(`/projects/${enc(ui.project)}/sections`, {name: section.name, status: section.status, position: section.position}).catch(() => {}); await refreshSections(); throw e; }
  await refreshSections();
}, `Section renamed to "${name.trim()}" (deleted and created again; the id changed).`, section.name);

export const saveDefaultSections = defs => submit(async () => {
  for (const d of defs) await post(`/projects/${enc(ui.project)}/sections`, {name: d.name, status: d.status, position: d.position});
  await refreshSections();
}, `Saved ${defs.length} sections.`);

const patchStatus = (id, status) => {
  for (const list of [ui.board?.cards, ui.cardList]) { const c = list?.find(x => x.id === id); if (c) c.status = status; }
};
// Optimistic move: show the card in the new status at once, call the controller, and roll back with its error when it refuses.
// After success the lists are read again, because the controller may place the card elsewhere (an unblock restores the source phase).
export async function moveCard(card, status) {
  const {id, title, status: before} = card;
  if (ui.moving[id] || ui.busy || isBusy(`card:${id}`)) return false;
  if (!before || before === status) return false;
  const {action, hint} = moveTarget(card, status);
  if (action === 'blocked') { ui.notice = ''; ui.failure = hint; return false; }
  if (action === 'workflow') {
    if (ui.selected !== id || ui.tab !== 'workflow') selectCard(id, 'workflow');
    ui.workflowTarget = status;
    return true;
  }
  const label = title || (ui.board?.cards ?? []).find(c => c.id === id)?.title || shortId(id);
  // A run can take minutes and may finish in Review or Blocked. Never paint an unreserved Running card.
  if (action === 'run') {
    ui.moving[id] = true;
    try {
      return await submit(async () => {
        const outcome = await post(`/cards/${enc(id)}/auto-run`, attemptsPayload(DEFAULT_ATTEMPTS), 600000);
        const view = autoRunView(outcome);
        if (!view || view.role === 'alert') throw new Error(view?.error || view?.text || 'The controller did not report the run outcome.');
        return view;
      }, view => `${label}: ${view.title}. ${view.error || view.text}`, label, {key: `card:${id}`, label: `Running ${label}`});
    } finally {
      delete ui.moving[id];
      ui.transcriptRev++;
      await reload();
    }
  }
  if (action === 'review') return submit(async () => {
    const r = await post(`/cards/${enc(id)}/review`);
    await reload();
    return r;
  }, r => `Requested review for "${label}". It is now ${r.status}.`, label);
  ui.moving[id] = true; patchStatus(id, status);
  const ok = await submit(async () => {
    try { const r = await post(`/cards/${enc(id)}/move`, {status}); await reload(); return r; }
    // The text uses status names, and says when the result is not known; the raw error (API path, HTTP code) stays on `cause`.
    catch (e) { patchStatus(id, before); throw Object.assign(new Error(moveRefusalText(label, before, status, e)), {status: e.status, detail: e.detail, cause: e}); }
  }, r => (r?.status === status ? `Moved "${label}" to ${status}.` : `Moved "${label}". The controller placed it in ${r?.status ?? 'another status'}, not ${status}.`), label);
  delete ui.moving[id];
  if (!ok) await reload();
  return ok;
}

export const createTriage = fields => submit(async () => {
  const r = await post('/cards/triage', {project_id: ui.project, title: fields.title.trim(), body: fields.body, priority: fields.priority});
  await Promise.all([refreshBoard(), refreshCardList()]); selectCard(r.id);
}, 'Card created in triage.');

export const dispatchTick = () => submit(async () => {
  const project = ui.project, live = liveProject();
  const r = await post('/tick', {project_id: project});
  if (live()) ui.lastTick = {project, at: new Date().toISOString(), reserved: Array.isArray(r?.reserved) ? r.reserved : [], waiting: r?.waiting ?? {}};
  await Promise.all([refreshBoard(), refreshDetail()]);
  return r;
}, r => `Dispatch tick complete. Started: ${r?.reserved?.length ?? 0}.`, ui.project ? projectLabel(ui.project) : '');

let sessionsToken = 0;
function resetSessions() {
  sessionsToken++;
  // Auth invalidation must not be cancellable by a draft guard.
  ui.sessions = null; ui.sessionsError = ''; navigation.session = '';
}

export async function refreshSessions() {
  const token = ++sessionsToken, project = ui.project, account = ui.auth.principal?.id;
  const current = () => token === sessionsToken && project === ui.project && account === ui.auth.principal?.id;
  try {
    const q = project ? `?project=${enc(project)}` : '';
    const rows = await api('/sessions' + q);
    if (current()) { ui.sessions = rows; ui.sessionsError = ''; }
  } catch (e) { if (current()) ui.sessionsError = e.message; }
}

// Controller health, measured by the browser: round-trip time of GET /api/health.
export async function refreshHealth() {
  const t0 = performance.now();
  try {
    const h = await api('/health');
    ui.health = {status: String(h?.status ?? 'unknown'), platform: h?.platform, ms: Math.round(performance.now() - t0), at: Date.now(), error: ''};
  } catch (e) { ui.health = {status: 'unreachable', ms: null, at: Date.now(), error: e.message}; }
}

// GET /api/readiness answers {ready, steps:[{id, title, done, detail, view}]}. A controller without it shows no checklist rather than an invented one.
export async function refreshReadiness() {
  try { ui.readiness = await api('/readiness'); ui.readinessError = ''; } catch (e) { ui.readinessError = e.message; }
}
// The dismissal is stored with the list of steps that were open, so a step that becomes undone brings the card back.
export function dismissReadiness(openIds) { ui.readyDismissed = [...openIds].sort().join(','); try { storage?.setItem(READY_KEY, ui.readyDismissed); } catch { /* ignore */ } }
// Go where a readiness step points: a view, a Control Center page, or the one place that creates projects (the Projects page, M7.36).
export function goTo(view) {
  const t = readinessTarget(view); if (!t) return false;
  if (t.view === 'projects') { ui.view = 'projects'; ui.rail = false; ui.createOpen = true; setTimeout(() => document.getElementById('proj-create-summary')?.focus(), 250); return true; }
  ui.view = t.view; if (t.cc) ui.cc = t.cc; ui.rail = false; return true;
}

export async function refreshUsage() {
  try { ui.usage = await api('/usage'); ui.usageError = ''; } catch (e) { ui.usageError = e.message; }
}

export async function refreshRuns() {
  try { ui.runs = await api('/runs'); } catch { /* keep the last list; the Runs tab shows its own error */ }
}

let stopTimers;
export function startPolling() {
  stopPolling();
  let timer, clock, generation = 0;
  const pause = () => {
    generation++;
    clearTimeout(timer);
    clearInterval(clock);
  };
  const syncVisibility = () => {
    pause();
    if (document.hidden) return;
    const gen = generation;
    let wait = POLL_MS;
    const loop = async () => {
      if (gen !== generation || document.hidden) return;
      const started = Date.now(), failures = readLoad.failures;
      await Promise.all([refreshHealth(), ui.project && refreshBoard().then(() => boardReads), ui.selected && refreshDetail(),
        refreshSessions(), refreshProjects(), refreshUsage(), refreshRuns(), refreshAgents(), refreshReadiness()]);
      // A hidden, stopped or replaced loop cannot schedule another refresh.
      if (gen !== generation) return;
      wait = pollDelay(wait, Date.now() - started, readLoad.failures > failures || !!ui.health?.error || ui.boardErrors.length > 0);
      timer = setTimeout(loop, Math.max(wait, readLoad.retryAt - Date.now()));
    };
    ui.now = Date.now();
    clock = setInterval(() => { ui.now = Date.now(); }, 2000);
    void loop();
  };
  document.addEventListener('visibilitychange', syncVisibility);
  stopTimers = () => {
    document.removeEventListener('visibilitychange', syncVisibility);
    pause();
  };
  syncVisibility();
  return stopTimers;
}
export function stopPolling() { stopTimers?.(); stopTimers = undefined; }

export function togglePin(id) { ui.pinned = toggleIn(ui.pinned, id); }
export function toggleArchive(id) {
  const on = !ui.archived.includes(id);
  ui.archived = toggleIn(ui.archived, id);
  if (on) ui.pinned = ui.pinned.filter(x => x !== id);
}

// ---- optional panel sign-in (M7.30) ----
// The store keeps the last GET /api/auth/state. The controller decides every request; the page only gates its own display.
const authEvent = ev => {
  const next = authReduce(ui.auth, ev);
  if (next.principal?.id !== ui.auth.principal?.id || next.principal?.role !== ui.auth.principal?.role ||
      next.required !== ui.auth.required || ['signed-in', 'signed-out', 'unauthorized'].includes(ev.type)) {
    resetSessions(); forgetUnrecorded();
    accountGeneration++; resetMeta();
    // 3.04: card evidence read for the old account is not shown to the new one. The next poll reads it again.
    detailToken++; ui.detail = null;
    ui.pending = {}; ui.receipts = [];
  }
  ui.auth = next;
};
onUnauthorized(() => { if (ui.auth.principal) void clearPush(); authEvent({type: 'unauthorized'}); });
export async function loadAuth() {
  try {
    const data = await api('/auth/state');
    if (ui.auth.principal && ui.auth.principal.id !== data.principal?.id) await clearPush();
    authEvent({type: 'state', data});
  }
  catch (e) { if (e.status !== 401) authEvent({type: 'error', message: e.message, absent: e.status === 404}); }
}
// The role the page enforces, or null when sign-in is off (then every action is enabled).
export const myRole = () => roleOf(ui.auth);
// The role an action needs that the signed-in user lacks, or ''.
export const need = (method, path, options) => needOf(ui.auth, method, path, options);
// Sign-in and setup throw the controller's error; the form shows it inline. The session itself is the HttpOnly cookie the controller sets.
export async function signIn(f) {
  await clearPush();
  const r = await post('/auth/login', credentials(f));
  authEvent({type: 'signed-in', principal: r?.principal}); await loadAuth(); return r?.principal ?? null;
}
export async function setupOwner(f) {
  await clearPush();
  const r = await post('/auth/setup', credentials(f));
  authEvent({type: 'signed-in', principal: r?.principal}); await loadAuth(); return r?.principal ?? null;
}
export async function signOut() {
  await clearPush();
  try { await post('/auth/logout', {}); } finally { authEvent({type: 'signed-out'}); await loadAuth(); }
}
export async function setSignInRequired(required) {
  const r = await put('/auth/settings', {required: !!required});
  authEvent({type: 'required', required: r?.required ?? required}); await loadAuth(); return r;
}
