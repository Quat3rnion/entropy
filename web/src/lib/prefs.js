// Remembered operator view state. Storage is injected so the logic is testable.
export const KEY = 'entropy.operator.v2';
export const VIEWS = ['board', 'chat', 'queue', 'activity', 'projects', 'recipes', 'hosts', 'skills', 'files', 'terminal', 'git', 'gitlab', 'knowledge', 'plans', 'memory', 'mcp', 'plugins', 'sessions', 'conversations', 'workstations', 'stats', 'settings'];
export const BOARD_MODES = ['kanban', 'list', 'graph'];

export const DEFAULTS = {
  iconsOnly: false, favouriteViews: [], recentViews: [], foldedGroups: [],
  reopenChat: true,
  project: '', view: 'board', boardMode: 'kanban', theme: 'dark', themeFollow: false, themeDark: 'entropy-night', themeLight: 'entropy-day', density: 'compact', grouped: true, queueGrouped: false, inspectorWidth: 500, zen: false, chatDensity: 'comfy', sessionsGrouped: true, celebrate: true, fireworkSounds: false, fireworkVolume: 0.25,
  recents: [], pinned: [], archived: [], archivedProjects: [], filters: {status: [], owner: 'all', priority: 'all', search: '', showArchived: false}
};

const str = (v, d) => (typeof v === 'string' ? v : d);
const themeId = (v, d) => (typeof v === 'string' && /^[a-z0-9-]{1,80}$/.test(v) ? v : d);
const idList = v => (Array.isArray(v) ? [...new Set(v.filter(x => typeof x === 'string' && x))].slice(-200) : []);

export function sanitize(raw) {
  const r = raw && typeof raw === 'object' ? raw : {};
  const f = r.filters && typeof r.filters === 'object' ? r.filters : {};
  return {
    project: str(r.project, ''),
    view: VIEWS.includes(r.view) ? r.view : DEFAULTS.view,
    iconsOnly: r.iconsOnly === true,
    favouriteViews: idList(r.favouriteViews).filter(id => VIEWS.includes(id)),
    recentViews: idList(r.recentViews).filter(id => VIEWS.includes(id)).slice(0, 5),
    foldedGroups: idList(r.foldedGroups),
    theme: r.theme === 'light' ? 'light' : 'dark',
    // M7.35: follow the system or keep the fixed mode in theme; the dark and light theme of the pair (ids are checked against the known
    // themes by lib/themes.js pairOf, so a deleted custom theme falls back to Entropy Night or Day).
    themeFollow: r.themeFollow === true,
    themeDark: themeId(r.themeDark, DEFAULTS.themeDark), themeLight: themeId(r.themeLight, DEFAULTS.themeLight),
    density: r.density === 'comfortable' ? 'comfortable' : 'compact',
    boardMode: BOARD_MODES.includes(r.boardMode) ? r.boardMode : DEFAULTS.boardMode,
    grouped: r.grouped !== false,
    queueGrouped: r.queueGrouped === true,
    inspectorWidth: typeof r.inspectorWidth === 'number' && Number.isFinite(r.inspectorWidth) ? Math.min(900, Math.max(380, Math.round(r.inspectorWidth))) : DEFAULTS.inspectorWidth,
    zen: r.zen === true,
    // M7.37: chat density, Comfy (the block layout) or Compact (IRC style lines). Separate from the board's row density.
    chatDensity: r.chatDensity === 'compact' ? 'compact' : 'comfy',
    reopenChat: r.reopenChat !== false,
    // M7.36: Sessions grouped by project (default) or one flat list; projects archived in this browser (the controller has no project archive).
    sessionsGrouped: r.sessionsGrouped !== false,
    // M7.38: fireworks when this browser sees a card move to done (on by default; reduced motion shows only the toast).
    celebrate: r.celebrate !== false,
    // M7.39: firework sounds (off by default) and their volume, the master gain from 0 to 1.
    fireworkSounds: r.fireworkSounds === true,
    fireworkVolume: typeof r.fireworkVolume === 'number' && Number.isFinite(r.fireworkVolume) ? Math.min(1, Math.max(0, r.fireworkVolume)) : DEFAULTS.fireworkVolume,
    pinned: idList(r.pinned), archived: idList(r.archived), archivedProjects: idList(r.archivedProjects),
    recents: Array.isArray(r.recents)
      ? r.recents.filter(x => x && typeof x.id === 'string' && x.id).slice(0, 12).map(x => ({id: x.id, name: str(x.name, '')}))
      : [],
    filters: {
      status: Array.isArray(f.status) ? f.status.filter(s => typeof s === 'string') : [],
      owner: str(f.owner, 'all'),
      priority: ['all', 'high', 'normal', 'low'].includes(f.priority) ? f.priority : 'all',
      search: str(f.search, ''),
      showArchived: f.showArchived === true
    }
  };
}

export function load(storage) {
  try { return sanitize(JSON.parse(storage?.getItem(KEY) ?? 'null')); }
  catch { return sanitize(null); }
}

export function save(storage, prefs) {
  try { storage?.setItem(KEY, JSON.stringify(sanitize(prefs))); return true; }
  catch { return false; }
}

// ---- 2.14: several tabs share one stored copy ----
// Every change a tab makes gets a stamp (time, then a tie-breaker of the tab). The stored copy keeps the stamps beside the
// values, and a save merges by stamp: per key for single values, per member for lists of ids (with removals kept as
// tombstones). The merge does not depend on the order in which two tabs read and write, so when their read, merge and write
// cycles overlap, the next storage event of either tab writes the lost change back, and no tab ever shows an older value.
// A write that fails keeps the stamps in the tab, so the next sync writes the change and no other tab can revert it.
// The place a tab shows (project, view, recent views, filters, board mode) is its own: another tab's place never moves this
// tab. The stored place is always one tab's whole place, from the tab that moved last, so a new tab opens there.
export const TAB_KEYS = ['project', 'view', 'recentViews', 'filters', 'boardMode'];
const SET_KEYS = ['favouriteViews', 'foldedGroups', 'pinned', 'archived', 'archivedProjects'];
const STAMPS = '$stamps', MAX_STAMPS = 400;
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const num = v => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
const placeMoved = (a, b) => TAB_KEYS.some(k => !same(a[k], b[k]));

/** A stamp source for one tab: increasing, and unique between tabs through the tie-breaker. */
export function clock(tie = Math.floor(Math.random() * 1000)) {
  let last = 0;
  return () => (last = Math.max(Date.now() * 1000 + (tie % 1000), last + 1000));
}

// Member stamps: {id: [stamp, present]}. At most MAX_STAMPS; the oldest tombstones go first.
function cleanMembers(raw) {
  const out = {};
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return out;
  for (const [id, e] of Object.entries(raw)) if (Array.isArray(e) && num(e[0])) out[id] = [num(e[0]), e[1] === true];
  const ids = Object.keys(out);
  if (ids.length > MAX_STAMPS) ids.filter(id => !out[id][1]).sort((a, b) => out[a][0] - out[b][0]).slice(0, ids.length - MAX_STAMPS).forEach(id => delete out[id]);
  return out;
}
function cleanStamps(raw) {
  const out = {};
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return out;
  for (const [k, v] of Object.entries(raw)) {
    if (typeof v === 'number' && num(v)) out[k] = v;
    else if (SET_KEYS.includes(k)) { const m = cleanMembers(v); if (Object.keys(m).length) out[k] = m; }
  }
  return out;
}
// Mark the members a tab added or removed since it last synced.
function noteMembers(mine, before, after, t, key = x => x, equal = () => true) {
  const was = new Map(before.map(x => [key(x), x])), now = new Map(after.map(x => [key(x), x]));
  for (const [id, x] of now) if (!was.has(id) || !equal(was.get(id), x)) mine[id] = [t, true];
  for (const id of was.keys()) if (!now.has(id)) mine[id] = [t, false];
}
// Merge member stamps: the newer stamp of each member wins. Returns the present ids in a stable order and the stamps.
function mergeMembers(storedIds, storedStamps, mine) {
  const entries = new Map();
  for (const id of storedIds) entries.set(id, [num(storedStamps[id]?.[0]), true]);
  for (const [id, e] of Object.entries(storedStamps)) if (!entries.has(id)) entries.set(id, e);
  for (const [id, e] of Object.entries(mine)) if (!entries.has(id) || e[0] > entries.get(id)[0]) entries.set(id, e);
  const stamps = {};
  for (const [id, e] of entries) if (e[0]) stamps[id] = e;
  return {ids: [...entries].filter(([, e]) => e[1]).map(([id]) => id), stamps: cleanMembers(stamps)};
}

// The stored copy with its stamps, or null when the storage cannot be read (then nothing is merged or written).
function readStored(storage) {
  let text;
  try { text = storage?.getItem(KEY) ?? null; } catch { return null; }
  let parsed = null;
  try { parsed = JSON.parse(text ?? 'null'); } catch { parsed = null; }
  return {prefs: sanitize(parsed), stamps: cleanStamps(parsed?.[STAMPS])};
}

/** The sync state of one tab: what it showed at its last sync, and the stamps of its own changes. */
export function createTab(storage, {tie, now} = {}) {
  return {shown: load(storage), mine: {}, now: now ?? clock(tie)};
}

/**
 * Note this tab's changes, merge them with the stored copy by stamp and write the result when it changed.
 * Returns {saved, merged, patch}: patch holds the keys the tab must take over (never its place).
 */
export function sync(storage, tab, local) {
  const l = sanitize(local), {mine} = tab, t = tab.now();
  if (placeMoved(tab.shown, l)) mine.place = t;
  for (const k of Object.keys(l)) {
    if (TAB_KEYS.includes(k) || same(l[k], tab.shown[k])) continue;
    if (SET_KEYS.includes(k)) noteMembers(mine[k] ??= {}, tab.shown[k], l[k], t);
    else mine[k] = t;
  }
  tab.shown = l;
  const stored = readStored(storage);
  if (!stored) return {saved: false, merged: l, patch: {}};
  const s = stored.prefs, ss = stored.stamps, out = {}, stamps = {...ss};
  const mineWins = k => num(mine[k]) > num(ss[k]);
  for (const k of Object.keys(l)) {
    if (TAB_KEYS.includes(k)) out[k] = mineWins('place') ? l[k] : s[k];
    else if (SET_KEYS.includes(k)) {
      const r = mergeMembers(s[k], ss[k] ?? {}, mine[k] ?? {});
      out[k] = r.ids;
      if (Object.keys(r.stamps).length) stamps[k] = r.stamps; else delete stamps[k];
    } else if (k === 'recents') {
      // The newer list first, then projects only the other list remembers.
      const [a, b] = mineWins(k) ? [l.recents, s.recents] : [s.recents, l.recents];
      out[k] = [...a, ...b.filter(r => !a.some(x => x.id === r.id))].slice(0, 12);
    } else out[k] = mineWins(k) ? l[k] : s[k];
  }
  for (const [k, v] of Object.entries(mine)) if (typeof v === 'number') stamps[k] = Math.max(v, num(ss[k]));
  const merged = sanitize(out), clean = cleanStamps(stamps);
  let saved = true;
  if (!same(merged, s) || !same(clean, ss)) {
    try { storage.setItem(KEY, JSON.stringify({...merged, [STAMPS]: clean})); } catch { saved = false; }
  }
  const patch = {};
  for (const k of Object.keys(merged)) if (!TAB_KEYS.includes(k) && !same(merged[k], l[k])) patch[k] = merged[k];
  tab.shown = {...merged};
  for (const k of TAB_KEYS) tab.shown[k] = l[k];
  return {saved, merged, patch};
}

/** The sync state of one tab for a list of records with ids (custom themes). */
export function createRecordTab(list, {tie, now} = {}) {
  return {shown: list, mine: {}, now: now ?? clock(tie)};
}

/**
 * The same stamped merge for records with an id: read() gives the stored list or null when it cannot be read,
 * write(list) returns false when the write failed, and stampsKey holds the stamps in the storage.
 * Returns {saved, value}: value is the list the tab shows.
 */
export function syncRecords(storage, tab, local, {stampsKey, read, write, key = JSON.stringify}) {
  const t = tab.now();
  noteMembers(tab.mine, tab.shown, local, t, r => r.id, (a, b) => key(a) === key(b));
  tab.shown = local;
  let stored, ss;
  try { stored = read(); ss = cleanMembers(JSON.parse(storage?.getItem(stampsKey) ?? 'null')); } catch { stored = null; }
  if (!stored) return {saved: false, value: local};
  const byId = new Map(stored.map(r => [r.id, r]));
  for (const r of local) if (num(tab.mine[r.id]?.[0]) > num(ss[r.id]?.[0])) byId.set(r.id, r);
  const r = mergeMembers(stored.map(x => x.id), ss, tab.mine);
  const value = r.ids.map(id => byId.get(id) ?? local.find(x => x.id === id)).filter(Boolean);
  let saved = true;
  if (value.map(key).join('\n') !== stored.map(key).join('\n') || !same(r.stamps, ss)) {
    // The list first: stamps that claim a theme the list does not hold would hide it from the other tabs.
    try { saved = write(value) !== false; if (saved) storage.setItem(stampsKey, JSON.stringify(r.stamps)); } catch { saved = false; }
  }
  tab.shown = value;
  return {saved, value};
}

export function remember(recents, id, name = '') {
  const known = recents.find(r => r.id === id);
  const entry = {id, name: name || known?.name || ''};
  return [entry, ...recents.filter(r => r.id !== id)].slice(0, 12);
}

// Project list shown to the operator. The controller list wins whenever it was
// read successfully (even if empty). Browser-remembered projects are a fallback
// for a failed read only. `fetched` is the array from GET /api/projects or null.
export function projectList(fetched, recents) {
  if (Array.isArray(fetched)) {
    const rows = fetched.filter(p => p && typeof p.id === 'string' && p.id)
      .map(p => ({id: p.id, name: typeof p.name === 'string' ? p.name : '', created_at: p.created_at ?? '',
        ...(p.ssh_location ? {ssh_location: p.ssh_location} : {}),
        directory: str(p.directory, null), git_url: str(p.git_url, null), default_branch: str(p.default_branch, null)}));
    rows.sort((a, b) => String(b.created_at).localeCompare(String(a.created_at)) || a.name.localeCompare(b.name));
    return {source: 'controller', rows};
  }
  return {source: 'browser', rows: recents.map(r => ({id: r.id, name: r.name, created_at: '', directory: null, git_url: null, default_branch: null}))};
}

// Best known display name for an id: controller name, else remembered name, else ''.
export function projectName(id, fetched, recents) {
  const hit = (Array.isArray(fetched) ? fetched : []).find(p => p?.id === id && p.name);
  return hit?.name ?? recents.find(r => r.id === id)?.name ?? '';
}
