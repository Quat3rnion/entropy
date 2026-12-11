// Remembered operator view state. Storage is injected so the logic is testable.
const KEY = 'entropy.operator.v2';
export const VIEWS = ['board', 'chat', 'queue', 'activity', 'projects', 'recipes', 'hosts', 'skills', 'files', 'git', 'gitlab', 'knowledge', 'plans', 'memory', 'mcp', 'plugins', 'sessions', 'conversations', 'workstations', 'stats', 'settings'];
export const BOARD_MODES = ['kanban', 'list', 'graph'];

export const DEFAULTS = {
  iconsOnly: false, favouriteViews: [], recentViews: [], foldedGroups: [],
  reopenChat: true,
  project: '', view: 'board', boardMode: 'kanban', theme: 'dark', themeFollow: false, themeDark: 'entropy-night', themeLight: 'entropy-day', density: 'compact', grouped: true, zen: false, chatDensity: 'comfy', sessionsGrouped: true, celebrate: true, fireworkSounds: false, fireworkVolume: 0.25,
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
