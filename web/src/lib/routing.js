// Pure helpers for model routes (M7.12). No network, no DOM.
// A route (GET/POST /api/model-routes) binds a key to a primary target and ordered fallbacks: {key, project_id, primary:{provider_id, model}, fallbacks:[...]}.
// The key is an agent name, "worker" for card runs that name no agent, a card or project ID, or "orchestrator" for chat. project_id is null for a global route. The controller takes the first usable target; if none is usable the call is an error.
// Nothing here invents an id: provider ids come from GET /api/providers, models from the provider record, keys from the loaded agents.

export const ROUTE_ORCHESTRATOR = 'orchestrator';

export const PROTOCOLS = ['openai', 'anthropic', 'gemini'];
export const protocolLabel = p => (p === 'anthropic' ? 'Anthropic Messages' : p === 'openai' ? 'OpenAI-compatible' : p === 'gemini' ? 'Gemini (generateContent)' : 'unknown');
// Known wire protocols map directly. Other presets use the compatible route when available.
export function presetProtocol(preset) {
  if (!preset) return 'openai';
  if (preset.kind === 'anthropic') return 'anthropic';
  if (preset.kind === 'openai') return 'openai';
  if (preset.kind === 'gemini') return 'gemini';
  return /anthropic/i.test(String(preset.base_url ?? '')) ? 'anthropic' : 'openai';
}
// A provider record from an older controller has no protocol: it behaves as openai.
export const protocolOf = p => (p?.protocol === 'anthropic' ? 'anthropic' : p?.protocol === 'gemini' ? 'gemini' : 'openai');

// The label of a chosen model in a narrow control: the model first, because the end of a long label is cut. Every select that offers the models of
// several providers uses it. The list draws the parts on their own, so the provider that tells two equal model names apart stays in view.
export const modelLabel = (provider, model) => [model, provider].filter(Boolean).join(' \u00b7 ');
const modelChoice = (provider, model) => ({label: modelLabel(provider, model), model, provider});

// ---- options built from loaded data ----
export const providerOptions = list => (Array.isArray(list) ? list : []).map(p => ({value: p.id, label: p.name || p.id,
  sub: `${p.model || 'no model'} | ${protocolLabel(protocolOf(p))} | ${p.enabled ? 'enabled' : 'disabled'}`, keywords: `${p.model} ${p.kind} ${protocolOf(p)} ${p.enabled ? 'enabled' : 'disabled'}`}));

// The models of a provider: the one on its record, the models the controller discovered from its endpoint (GET /api/providers, field models), plus a model a saved
// route already uses (marked) so an existing route can be opened and saved unchanged. Capability markers (capability:...) are configuration, not models.
export function modelOptions(providers, providerId, saved = '') {
  const p = (providers ?? []).find(x => x.id === providerId); if (!p) return [];
  const out = p.model ? [{value: p.model, label: p.model, sub: 'the model of this provider record'}] : [];
  for (const m of Array.isArray(p.models) ? p.models : []) if (typeof m === 'string' && m && !m.startsWith('capability:') && !out.some(o => o.value === m)) out.push({value: m, label: m, sub: 'discovered from the provider endpoint'});
  if (saved && !out.some(o => o.value === saved)) out.push({value: saved, label: saved, sub: 'saved in this route, not on the provider record'});
  return out;
}

// The key of card runs that name no agent. The controller reserves this name, so no agent can have it (execute.rs, agents.rs).
export const ROUTE_WORKER = 'worker';
// Keys offered for a route: chat, the default card worker, the global agents and the agents of the chosen project, the project itself, then keys
// that already have a route. project is {id, name} or null.
export function keyOptions({globals = [], projectAgents = [], routes = [], project = null} = {}) {
  const seen = new Set(), out = [];
  const add = (value, sub, label = value) => { if (!value || seen.has(value)) return; seen.add(value); out.push({value, label, sub}); };
  add(ROUTE_ORCHESTRATOR, 'Chat. Card runs do not read it.');
  add(ROUTE_WORKER, 'Card runs that name no agent', 'Card worker (default)');
  for (const g of globals) add(g.name, 'global agent');
  for (const a of projectAgents) add(a.name, 'project agent');
  if (project?.id) add(project.id, 'Chat and card runs of this project, when no earlier route applies', `Project ${project.name || project.id}`);
  for (const r of routes) add(r.key, 'has a route');
  return out;
}

// Which agent a route applies to, from the loaded agent lists. Never guessed: a key that is not a loaded agent is said so.
export function routeApplies(route, {globals = [], projectAgents = [], orchestrator = ROUTE_ORCHESTRATOR, projects = []} = {}) {
  const key = route?.key, pid = route?.project_id ?? null;
  if (key === ROUTE_ORCHESTRATOR || key === orchestrator) return {kind: 'orchestrator', text: pid ? 'orchestrator (chat) in this project' : 'orchestrator (chat) in every project'};
  const inProject = pid && (projectAgents ?? []).some(a => a.name === key), inGlobal = (globals ?? []).some(a => a.name === key);
  if (key === ROUTE_WORKER) return {kind: 'agent', text: `card runs that name no agent${pid ? ' in this project' : ''}`};
  const owner = (projects ?? []).find(p => p.id === key);
  if (owner) return {kind: 'agent', text: `chat and card runs of project ${owner.name || owner.id}, when no earlier route applies`};
  if (pid) return inProject || inGlobal ? {kind: 'agent', text: `agent ${key} in this project`} : {kind: 'unknown', text: `no loaded agent is named ${key}`};
  return inGlobal ? {kind: 'agent', text: `global agent ${key}`} : {kind: 'unknown', text: `no loaded global agent is named ${key}`};
}

// ---- grouping ----
export function splitRoutes(list) {
  const rows = Array.isArray(list) ? list : [];
  return {global: rows.filter(r => !r.project_id), project: rows.filter(r => !!r.project_id)};
}
// Routes that apply in a project: its own and the global ones (a project route with the same key wins in the list only because keys are unique on the controller).
export const routesFor = (list, projectId) => (Array.isArray(list) ? list : []).filter(r => !r.project_id || r.project_id === projectId);

// ---- form ----
export const blankTarget = () => ({provider_id: '', model: ''});
export const blankRoute = () => ({key: '', scope: 'global', project_id: '', primary: blankTarget(), fallbacks: []});
export function routeToForm(r) {
  return {key: r.key, scope: r.project_id ? 'project' : 'global', project_id: r.project_id ?? '', primary: {...r.primary}, fallbacks: (r.fallbacks ?? []).map(x => ({...x}))};
}
export function routePayload(f) {
  const t = x => ({provider_id: x.provider_id, model: x.model.trim()});
  return {key: f.key.trim(), project_id: f.scope === 'project' ? f.project_id : null, primary: t(f.primary), fallbacks: f.fallbacks.map(t)};
}
const providerName = (providers, id) => (providers ?? []).find(p => p.id === id)?.name ?? 'unknown provider';
// A target in running text, where nothing is cut.
export const targetText = (t, providers) => `${providerName(providers, t?.provider_id)} / ${t?.model ?? ''}`;
export const targetChoice = (t, providers) => modelLabel(providerName(providers, t?.provider_id), t?.model);

// The first problem that blocks Save, or ''. Provider ids must be in the loaded list; this page types none of them.
export function routeProblem(f, providers) {
  if (!f.key.trim()) return 'Choose the agent this route is for.';
  if (f.scope === 'project' && !f.project_id) return 'Choose the project, or make the route global.';
  const all = [['The primary target', f.primary], ...f.fallbacks.map((x, i) => [`Fallback ${i + 1}`, x])];
  for (const [name, t] of all) {
    if (!t.provider_id) return `${name} needs a provider.`;
    if (!(providers ?? []).some(p => p.id === t.provider_id)) return `${name} uses a provider the controller does not list. Choose another.`;
    if (!t.model.trim()) return `${name} needs a model.`;
  }
  const seen = new Set();
  for (const [name, t] of all) { const k = t.provider_id + '\u0000' + t.model.trim(); if (seen.has(k)) return `${name} repeats an earlier target. A repeated target can never be the first usable one.`; seen.add(k); }
  return '';
}

export function moveItem(list, from, to) {
  if (from === to || from < 0 || to < 0 || from >= list.length || to >= list.length) return list;
  const next = [...list]; const [x] = next.splice(from, 1); next.splice(to, 0, x); return next;
}

// ---- chat selector: a saved route, a provider default, an exact provider/model, or auto ----
export const CHAT_NONE = '';
const chatModelUsable = (p, model) => typeof model === 'string' && model.trim() !== '' &&
  !model.startsWith('capability:') && !/\p{Cc}/u.test(model) &&
  !(p.auth?.type === 'oauth' && p.auth.preset === 'codex' && model === 'codex-auto-review');
export function chatModelOptions(routes, providers) {
  const out = [];
  for (const r of routes ?? []) out.push({value: `route:${r.key}`, label: `Route ${r.key}`, sub: `${r.project_id ? 'project route' : 'global route'} | ${r.primary.model}${r.fallbacks?.length ? ` +${r.fallbacks.length} ${r.fallbacks.length === 1 ? 'fallback' : 'fallbacks'}` : ''}`, keywords: `route ${r.key} ${r.primary.model}`});
  for (const p of providers ?? []) {
    if (!p.enabled) continue;
    for (const model of new Set([p.model, ...(Array.isArray(p.models) ? p.models : [])])) {
      if (!chatModelUsable(p, model)) continue;
      const value = model === p.model ? `provider:${p.id}` : `model:${targetValue({provider_id: p.id, model})}`;
      out.push({value, ...modelChoice(p.name || p.id, model), sub: `direct provider | ${protocolLabel(protocolOf(p))}`, keywords: `provider direct ${p.name} ${model}`});
    }
  }
  return out;
}
// The fields POST /api/chat accepts for the choice. A choice that is not in the loaded options sends nothing.
export function chatModelFields(value, options) {
  if (!value || !(options ?? []).some(o => o.value === value)) return {};
  const [kind, ...rest] = value.split(':'), id = rest.join(':');
  return kind === 'route' ? {route_key: id} : kind === 'provider' ? {provider_id: id} : kind === 'model' ? parseTarget(id) ?? {} : {};
}

// ---- the answering model on a turn ----
// response.model is the provider/model that answered (nullable). response.error is a controller error (nullable): no reply was produced.
export function modelInfo(turn) {
  if (turn?.modelError) return {state: 'error', label: 'no reply', text: turn.modelError};
  if (turn?.model) return {state: 'model', label: String(turn.model), text: `Answered by ${turn.model}.`};
  if (turn?.commands?.length) return {state: 'control', label: 'control response', text: 'A slash command. The controller answered it itself; no model was called.'};
  if (turn?.echo) return {state: 'echo', label: 'echo', text: 'The controller repeated the message. No model answered.'};
  return {state: 'unknown', label: 'unknown', text: 'The controller did not report which model answered.'};
}

// ---- agent model select ----
// A card run uses the model of an agent only as "route:<key>" or "<provider-id>/<model>" (the first slash ends the provider ID, so a model name can
// contain more). Older panels saved the bare model name, which card runs do not use. Empty: card runs use the route of the agent, then of the project.
export const AGENT_MODEL_UNUSED = 'Not used by card runs. Choose again.';
const agentDirect = (providers, value) => {
  const i = value.indexOf('/'), p = i > 0 ? (providers ?? []).find(x => x.id === value.slice(0, i)) : null;
  return p ? {provider: p, model: value.slice(i + 1)} : null;
};
/** True for a saved value that no card run can resolve. Without a loaded provider list a value with a slash is not judged. */
export function agentModelUnused(providers, value) {
  if (!value || value.startsWith('route:')) return false;
  return !value.includes('/') || (Array.isArray(providers) && !agentDirect(providers, value));
}
/** The provider and model name of a saved value, or the value itself. */
export function agentModelLabel(providers, value) {
  if (value?.startsWith('route:')) return `Route ${value.slice(6)}`;
  const d = agentDirect(Array.isArray(providers) ? providers : [], value ?? '');
  return d ? modelLabel(d.provider.name || d.provider.id, d.model) : value ?? '';
}
// project is '' for a global agent, which can use global routes only.
export function agentModelOptions(providers, routes, saved = '', project = '') {
  const list = Array.isArray(providers) ? providers : [], known = Array.isArray(routes) ? routes : [], out = [];
  if (!list.length && !saved) return out;
  for (const r of routesFor(known, project)) out.push({value: `route:${r.key}`, label: `Route ${r.key}`,
    sub: `${r.project_id ? 'project route' : 'global route'} | ${targetText(r.primary, list)}${r.fallbacks?.length ? ` +${r.fallbacks.length} ${r.fallbacks.length === 1 ? 'fallback' : 'fallbacks'}` : ''}`, keywords: `route ${r.key} ${r.primary?.model ?? ''}`});
  for (const p of list) {
    if (!p.enabled || p.id.includes('/')) continue;
    for (const m of new Set([p.model, ...(Array.isArray(p.models) ? p.models : [])])) {
      const value = `${p.id}/${m}`;
      // The controller refuses a value that is also the key of a route.
      if (chatModelUsable(p, m) && !known.some(r => r.key === value)) out.push({value, ...modelChoice(p.name || p.id, m), sub: `direct provider | ${protocolLabel(protocolOf(p))}`, keywords: `${p.name} ${m}`});
    }
  }
  if (saved && !out.some(o => o.value === saved)) out.push({value: saved, label: agentModelLabel(list, saved),
    sub: agentModelUnused(providers, saved) ? AGENT_MODEL_UNUSED : saved.startsWith('route:') ? 'saved; this agent cannot use the route, or it was deleted' : 'saved; the provider is disabled or does not list this model'});
  return out;
}

// ---- chat route switcher (M7.22) ----
// Chat resolves its model from the model route "orchestrator", then from the route keyed by the project id (controller chat_provider). Route keys are
// unique on the controller, so the orchestrator route is one record. The switcher changes its primary target and keeps its key, scope and fallbacks.
const SEP = '\u0000';
export const targetValue = t => `${t.provider_id}${SEP}${t.model}`;
export function parseTarget(v) {
  const s = String(v ?? ''), i = s.indexOf(SEP);
  return i > 0 && i < s.length - 1 ? {provider_id: s.slice(0, i), model: s.slice(i + 1)} : null;
}
export const sameTarget = (a, b) => !!a && !!b && a.provider_id === b.provider_id && a.model === b.model;
export function chatTargetOptions(providers, saved = null) {
  const out = [];
  for (const p of Array.isArray(providers) ? providers : []) {
    if (!p.enabled) continue;
    for (const m of modelOptions(providers, p.id)) out.push({value: targetValue({provider_id: p.id, model: m.value}), ...modelChoice(p.name || p.id, m.value), sub: `${protocolLabel(protocolOf(p))} | ${m.sub}`, keywords: `${p.name} ${m.value}`});
  }
  if (saved?.provider_id && saved?.model && !out.some(o => o.value === targetValue(saved)))
    out.push({value: targetValue(saved), ...modelChoice(providerName(providers, saved.provider_id), saved.model), sub: 'saved in the route; the provider is disabled or does not list this model'});
  return out;
}
export function chatRouteInEffect(routes, projectId) {
  const list = Array.isArray(routes) ? routes : [];
  const orch = list.find(r => r.key === ROUTE_ORCHESTRATOR) ?? null, proj = projectId ? list.find(r => r.key === projectId) ?? null : null;
  if (orch) return {key: ROUTE_ORCHESTRATOR, route: orch, shadowed: proj};
  if (proj) return {key: proj.key, route: proj, shadowed: null};
  return {key: ROUTE_ORCHESTRATOR, route: null, shadowed: null};
}
export function orchestratorPayload(route, target) {
  const t = x => ({provider_id: x.provider_id, model: x.model});
  return route ? {key: route.key, project_id: route.project_id ?? null, primary: t(target), fallbacks: (route.fallbacks ?? []).map(t)}
    : {key: ROUTE_ORCHESTRATOR, project_id: null, primary: t(target), fallbacks: []};
}
