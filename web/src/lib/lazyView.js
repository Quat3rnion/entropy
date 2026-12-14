// 3.08: destinations load on demand, so a cold Board or Chat load does not download the code of every other page.
// Each loader is a dynamic import; Vite puts the page in its own chunk under assets/, next to the entry, so a bundle
// served from disk (desktop, phone-local) still has every page without a network.
export const VIEW_LOADERS = {
  board: () => import('../components/BoardView.svelte'),
  chat: () => import('../components/ChatView.svelte'),
  queue: () => import('../components/QueueView.svelte'),
  activity: () => import('../components/ActivityView.svelte'),
  projects: () => import('../components/ProjectsView.svelte'),
  recipes: () => import('../components/RecipesView.svelte'),
  hosts: () => import('../components/HostsView.svelte'),
  files: () => import('../components/FilesView.svelte'),
  terminal: () => import('../components/TerminalView.svelte'),
  git: () => import('../components/GitView.svelte'),
  gitlab: () => import('../components/ForgeView.svelte'),
  knowledge: () => import('../components/KnowledgeView.svelte'),
  plans: () => import('../components/PlansView.svelte'),
  memory: () => import('../components/MemoryView.svelte'),
  skills: () => import('../components/SkillsView.svelte'),
  mcp: () => import('../components/McpView.svelte'),
  plugins: () => import('../components/PluginsView.svelte'),
  sessions: () => import('../components/SessionsView.svelte'),
  conversations: () => import('../components/ConversationsView.svelte'),
  workstations: () => import('../components/WorkstationsView.svelte'),
  stats: () => import('../components/StatsView.svelte'),
  settings: () => import('../components/SettingsView.svelte')
};
export const loadInspector = () => import('../components/Inspector.svelte');

// A loaded component is kept, so a remount (another project in Chat, the inspector opened again) renders at once, without a loading state.
const loaded = new Map();
export const cachedView = load => loaded.get(load);

/** Loads one page. A failure is returned to the caller and is not remembered, so the next attempt fetches again.
 * Nothing else happens on a failure: no request is repeated and no action is sent again. */
export async function loadView(load) {
  const component = (await load()).default;
  loaded.set(load, component);
  return component;
}

/** The plain reason for a failed page load. Exported for tests. */
export function chunkProblem(online = true) {
  return online
    ? 'The panel could not download the code for this page.'
    : 'The panel could not download the code for this page because this device is offline.';
}
