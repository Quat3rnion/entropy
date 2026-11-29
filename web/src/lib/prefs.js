// Remembered operator view state. Storage is injected so the logic is testable.
const KEY = 'entropy.operator.v2';
export const VIEWS = ['board', 'queue', 'activity', 'knowledge', 'sessions', 'settings'];

export const DEFAULTS = {
  project: '', view: 'board', theme: 'dark', density: 'compact', grouped: true,
  recents: [], filters: {status: [], owner: 'all', priority: 'all', search: ''}
};

const str = (v, d) => (typeof v === 'string' ? v : d);

export function sanitize(raw) {
  const r = raw && typeof raw === 'object' ? raw : {};
  const f = r.filters && typeof r.filters === 'object' ? r.filters : {};
  return {
    project: str(r.project, ''),
    view: VIEWS.includes(r.view) ? r.view : DEFAULTS.view,
    theme: r.theme === 'light' ? 'light' : 'dark',
    density: r.density === 'comfortable' ? 'comfortable' : 'compact',
    grouped: r.grouped !== false,
    recents: Array.isArray(r.recents)
      ? r.recents.filter(x => x && typeof x.id === 'string' && x.id).slice(0, 12).map(x => ({id: x.id, name: str(x.name, '')}))
      : [],
    filters: {
      status: Array.isArray(f.status) ? f.status.filter(s => typeof s === 'string') : [],
      owner: str(f.owner, 'all'),
      priority: ['all', 'high', 'normal', 'low'].includes(f.priority) ? f.priority : 'all',
      search: str(f.search, '')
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
