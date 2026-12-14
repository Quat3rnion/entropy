// Views of the operator UI. The left rail lists every view in these groups, in this order.
// A group answers "what is the operator doing": Work (cards and their flow), Code (the checkout and the forge), Intelligence (what agents know
// and can use), Ops (running sessions and configuration). DESIGN.md says which group a new view joins.
export const NAV_GROUPS = [
  {id: 'work', label: 'Work', views: [['board', 'Board'], ['plans', 'Plans'], ['chat', 'Chat'], ['queue', 'Queue'], ['activity', 'Activity'], ['projects', 'Projects']]},
  {id: 'automation', label: 'Automation', views: [['recipes', 'Recipes'], ['hosts', 'Hosts'], ['skills', 'Skills']]},
  {id: 'code', label: 'Code', views: [['files', 'Files'], ['terminal', 'Terminal'], ['git', 'Git'], ['gitlab', 'Forge']]},
  {id: 'intel', label: 'Intelligence', views: [['knowledge', 'Knowledge'], ['memory', 'Memory'], ['mcp', 'MCP servers'], ['plugins', 'Plugins']]},
  {id: 'ops', label: 'Ops', views: [['sessions', 'Sessions'], ['conversations', 'Conversations'], ['workstations', 'Workstations'], ['stats', 'Stats'], ['settings', 'Control Center']]}
];
// Flat list in rail order: the palette's "Go to" commands, the page title and the view lists of the tests read it.
export const NAV = NAV_GROUPS.flatMap(g => g.views);
export const viewLabel = id => NAV.find(n => n[0] === id)?.[1] ?? '';
// 2.14: the document title tells tabs apart: view and project. It names nothing before sign-in (the title goes to the
// window list, the task bar and the browser history), and never a card, a session or an account. A long project name is cut.
// When the sign-in state could not be read (an error other than 404 from an older controller), nobody knows whether sign-in
// is on, so the remembered project name stays out of the title too.
export function pageTitle({gate = 'app', auth = null, view = '', project = ''} = {}) {
  if (gate === 'signin') return 'Sign in · Entropy';
  if (gate !== 'app' || auth?.status === 'loading') return 'Entropy';
  const unknown = !!auth && !!auth.error && !auth.absent;
  const name = unknown ? '' : String(project ?? '').replace(/\s+/g, ' ').trim();
  const short = name.length > 40 ? name.slice(0, 39) + '…' : name;
  return [viewLabel(view), short, 'Entropy'].filter(Boolean).join(' · ');
}
export const groupOf = id => NAV_GROUPS.find(g => g.views.some(v => v[0] === id))?.id ?? '';
// Roving focus in the rail nav: the next index for a key, or -1 when the key does not move.
export function navMove(key, i, n) {
  if (key === 'ArrowDown' || key === 'ArrowRight') return (i + 1) % n;
  if (key === 'ArrowUp' || key === 'ArrowLeft') return (i - 1 + n) % n;
  if (key === 'Home') return 0;
  if (key === 'End') return n - 1;
  return -1;
}
