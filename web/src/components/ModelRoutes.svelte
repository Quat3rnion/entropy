<script>
  import {takeFailure} from '../lib/inlineFailure.js';
  // Model routes in Agents: which provider and model answers for an agent, with ordered fallbacks (GET/POST /api/model-routes, DELETE /api/model-routes/:key).
  // Providers, projects, agent keys and models are chosen from loaded data; this page types no id. The controller takes the first usable target and
  // answers with an error when none is usable. It stores no secret in a route.
  import InfoNote from './InfoNote.svelte';
  import {onMount, untrack} from 'svelte';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, submit, need, projectRows, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('POST', '/model-routes'));
  import {api, post, del, enc, outcomeUnknown} from '../lib/api.js';
  import {sharedRead, accountKey} from '../lib/sharedRead.js';
  import {opener, revealEditor, returnFocus} from '../lib/reveal.js';
  import {projectOptions, redactText} from '../lib/format.js';
  import {authInfo} from '../lib/management.js';
  import {providerOptions, modelOptions, keyOptions, routeApplies, splitRoutes, blankRoute, blankTarget, routeToForm, routePayload, routeProblem, moveItem, protocolLabel, protocolOf, targetText} from '../lib/routing.js';

  let {globals = null, projectAgents = null, pid = ''} = $props();
  let routes = $state(null), routesErr = $state(''), providers = $state(null), provErr = $state(''), auth = $state({});
  let ed = $state(null), f = $state(blankRoute()), refresh = $state({});
  const uid = Math.random().toString(36).slice(2, 7);
  const rows = $derived(projectRows().rows);
  const split = $derived(splitRoutes(routes));
  const problem = $derived(ed ? routeProblem(f, providers ?? []) : '');
  const existing = $derived(ed && !ed.key && f.key.trim() && (routes ?? []).find(r => r.key === f.key.trim()));
  const agentCtx = $derived({globals: globals ?? [], projectAgents: projectAgents ?? [], orchestrator: ui.agentsGlobal?.name, projects: rows});
  const keys = $derived(keyOptions({globals: globals ?? [], projectAgents: projectAgents ?? [], routes: routes ?? [], project: pid ? {id: pid, name: projectLabel(pid)} : null}));
  // A route keyed by a project shows the project name.
  const routeName = key => (rows.some(p => p.id === key) ? `Project ${projectLabel(key)}` : key);
  const provOpts = $derived(providerOptions(providers));
  const missing = $derived(routesErr && /\(404\)/.test(routesErr));

  async function loadAuth(p) { try { auth[p.id] = {status: await api(`/providers/${enc(p.id)}/auth`)}; } catch (e) { auth[p.id] = {error: e.message}; } }
  // 3.09: the Agents panel above reads the same list when the section opens; sharedRead sends one request for both.
  // Refresh and a model refresh read again (fresh), so a changed credential or model list is never taken from an older read.
  async function loadProviders(fresh = false) { try { providers = await sharedRead('/providers', {account: accountKey(ui.auth), fresh}); provErr = ''; providers.forEach(loadAuth); } catch (e) { provErr = e.message; providers = []; } }
  async function loadRoutes() { try { routes = await api('/model-routes'); routesErr = ''; } catch (e) { routesErr = e.message; routes = []; } }
  onMount(() => { loadRoutes(); loadProviders(); });

  // Asks the endpoint for its models again (POST /api/providers/:id/models/refresh) and reads the providers so the select shows them.
  async function refreshModels(id) {
    if (!id) return; refresh[id] = {loading: true};
    try { const r = await post(`/providers/${enc(id)}/models/refresh`, {}); refresh[id] = {result: r}; await loadProviders(true); }
    catch (e) { refresh[id] = {error: e.message}; }
  }
  const refreshNote = id => { const r = refresh[id]; return !r ? null : r.loading ? {tone: 'unknown', text: 'Refreshing...'} : r.error ? (outcomeUnknown(r.error) ? {tone: 'warn', text: `Result not known. ${redactText(r.error)}`} : {tone: 'bad', text: `Refreshing failed: ${redactText(r.error)}`}) : r.result.ok ? {tone: 'ok', text: `HTTP ${r.result.status}: ${(r.result.models ?? []).length} models found.`} : {tone: 'bad', text: `${r.result.status ? 'HTTP ' + r.result.status : 'No HTTP response'}: the refresh failed.${r.result.error ? ' ' + redactText(r.result.error) : ''}`}; };
  const provider = id => (providers ?? []).find(p => p.id === id);
  function stateOf(t) {
    const p = provider(t.provider_id);
    if (!providers) return {label: 'loading', tone: 'unknown'};
    if (!p) return {label: 'provider not listed', tone: 'bad'};
    if (!p.enabled) return {label: 'provider disabled', tone: 'warn'};
    const a = auth[p.id]; if (!a) return {label: 'checking credential', tone: 'unknown'};
    if (a.error) return {label: 'credential state unavailable', tone: 'unknown'};
    const i = authInfo(a.status); return {label: `enabled, ${i.label}`, tone: i.tone};
  }
  const tone = t => (t === 'bad' ? 'bad' : t === 'warn' ? 'warn' : t === 'ok' ? 'ok' : t === 'info' ? 'info' : 'unknown');

  // 2.03: the form opens below every route. Edit and Add move the focus to its heading (its first fields are searchable selects,
  // which open their list on focus); Cancel, Save and Delete give the focus back to the trigger, or to Add route.
  let saveError = $state(''), conflict = $state.raw(null);
  let trigger = null, addBtn = $state(), original = '';
  const routeDraft = {scope: 'view', label: 'model route', dirty: () => !!ed && JSON.stringify(f) !== original, discard: () => { ed = null; f = blankRoute(); }};
  onMount(() => registerDraft(routeDraft));
  const open = (r, event) => { if (adminNeed || ui.busy || !allowDiscard(routeDraft)) return; saveError = ''; conflict = null; trigger = opener(event); ed = {key: r?.key ?? ''}; f = r ? routeToForm(r) : blankRoute(); original = JSON.stringify(f); revealEditor('mr-form', ['#mf-h']); };
  const close = () => { ed = null; f = blankRoute(); returnFocus(trigger, addBtn); };
  const setProvider = (t, id) => { t.model = provider(id)?.model ?? ''; };
  const addFallback = () => { f.fallbacks = [...f.fallbacks, blankTarget()]; };
  const dropFallback = i => { f.fallbacks = f.fallbacks.filter((_, k) => k !== i); };
  const move = (i, d) => { f.fallbacks = moveItem(f.fallbacks, i, i + d); };

  // A new route for an agent that has one replaces it. This is the route at the time of the choice; a reload of the list does not change it.
  let replaced = null;
  $effect(() => { const key = f.key.trim(), adding = !!ed && !ed.key; untrack(() => { if (adding) { const r = (routes ?? []).find(x => x.key === key); replaced = r ? routeToForm(r) : null; } }); });
  const ROUTE_LABELS = {scope: 'Applies in', project_id: 'Project', primary: 'Primary target', fallbacks: 'Fallbacks'};
  const routeText = ({field, value}) => (field === 'primary' ? targetText(value, providers) : field === 'fallbacks' ? value.map(x => targetText(x, providers)).join('\n') || 'none'
    : field === 'scope' ? (value === 'project' ? 'One project' : 'Every project') : field === 'project_id' && value ? projectLabel(value) : undefined);
  const useNewer = () => { if (allowDiscard({...routeDraft, discard: () => {}})) { f = JSON.parse(original); conflict = null; } };
  const save = async () => { if (adminNeed || ui.busy || problem) return; saveError = ''; const key = f.key.trim(); const ok = await submit(async () => {
    // The save sends the whole route without a version, so it is compared with the stored one first.
    const body = routePayload($state.snapshot(f)), start = ed.key ? JSON.parse(original) : replaced, none = {...blankRoute(), key};
    try {
      await saveOver({what: 'model route', form: routeToForm(body), original: start ?? none, joined: [['scope', 'project_id']], write: () => post('/model-routes', body), read: async () => {
        const list = await api('/model-routes'), row = list.find(r => r.key === key);
        return row ? {form: routeToForm(row), list} : start ? null : {form: none, list};
      }});
    } catch (e) {
      if (e.newer) { routes = e.newer.list; ed = {key}; original = JSON.stringify(e.newer.original); f = e.newer.form; conflict = conflictRows(e.newer.changes, ROUTE_LABELS, routeText); }
      // The next press makes the route again, and the form says so. The list comes first: `replaced` is read from it when `ed` changes.
      else if (e.gone) { const form = ed; await loadRoutes(); if (ed === form) { ed = {key: ''}; replaced = null; original = JSON.stringify(blankRoute()); conflict = null; } }
      throw e;
    }
    close(); await loadRoutes(); return key;
  }, k => `Route for ${k} saved.`, key); if (!ok) saveError = takeFailure(); };
  const remove = r => submit(async () => {
    await del(`/model-routes/${enc(r.key)}`); await loadRoutes();
    if ((routes ?? []).some(x => x.key === r.key)) throw new Error(`The controller answered but the route for "${r.key}" is still listed.`);
    if (ed?.key === r.key) close();
  }, `Route for ${r.key} removed.`, r.key);
</script>

{#snippet refreshRow(id)}
  {#if id}{@const p = provider(id)}{@const n = refreshNote(id)}{@const refreshNeed = need('POST', `/providers/${enc(id)}/models/refresh`)}
    <div class="cluster" data-model-refresh={id}><button type="button" class="btn small" disabled={refresh[id]?.loading || !!refreshNeed} onclick={() => refreshModels(id)} aria-label="Refresh the models of {p?.name ?? 'this provider'}">{refresh[id]?.loading ? 'Refreshing...' : 'Refresh models'}</button><RoleNeed need={refreshNeed} what="refreshing models" />
      <span class="faint xs" data-model-count>{(p?.models ?? []).filter(m => !String(m).startsWith('capability:')).length ? `${p.models.filter(m => !String(m).startsWith('capability:')).length} discovered` : 'none discovered yet'}</span>
      {#if n && !refresh[id]?.loading}<span class="xs {n.tone === 'bad' ? 'bad-t' : n.tone === 'warn' ? 'warn-t' : 'ok-t'}" role="status" data-refresh-note>{n.text}</span>{/if}</div>
  {/if}
{/snippet}

{#snippet target(t, n, label)}
  {@const st = stateOf(t)}{@const p = provider(t.provider_id)}
  <li class="rt" data-target={n}>
    <span class="rt-n mono" aria-hidden="true">{n + 1}</span>
    <span class="rt-b"><span class="faint xs">{label}</span>
      <span class="rt-t"><b>{p?.name ?? 'unknown provider'}</b> / <code>{t.model}</code>{#if p}<span class="faint xs"> {protocolLabel(protocolOf(p))}</span>{/if}</span></span>
    <span class="badge" data-tone={tone(st.tone)} data-state><span class="shape" aria-hidden="true"></span>{st.label}</span>
  </li>
{/snippet}

{#snippet card(r)}
  {@const ap = routeApplies(r, agentCtx)}
  <li class="item-card" data-route={r.key} data-scope={r.project_id ? 'project' : 'global'}>
    <div class="between"><b>{routeName(r.key)}</b>
      <span class="badges"><span class="badge plain">{r.project_id ? `project ${projectLabel(r.project_id)}` : 'global'}</span>
        <span class="badge" data-tone={ap.kind === 'unknown' ? 'warn' : 'info'} data-applies><span class="shape" aria-hidden="true"></span>{ap.text}</span></span></div>
    <ol class="plain rt-list" aria-label="Targets of the route for {r.key}, in order">
      {@render target(r.primary, 0, 'primary')}
      {#each r.fallbacks as t, i (i)}{@render target(t, i + 1, `fallback ${i + 1}`)}{/each}
    </ol>
    {#if !r.fallbacks.length}<p class="hint xs">No fallback. If the primary target is not usable, the controller tries the next route.</p>{/if}
    <div class="cluster" style="margin-top:var(--s-2)">
      <button class="btn small" disabled={ui.busy || !!adminNeed} onclick={e => open(r, e)} aria-label="Edit the route for {r.key}">Edit</button>
      <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || !!adminNeed} onconfirm={() => remove(r)} />
    </div>
  </li>
{/snippet}

<section class="panel" aria-labelledby="mr-h">
  <header><span class="cluster"><h2 id="mr-h">Model routes {#if routes}<span class="count">{routes.length}</span>{/if}</h2><InfoNote topic="model routes" data-routes-note>A route names a <b>primary</b> target and ordered <b>fallbacks</b>. The controller uses the <b>first usable</b> target: its provider is enabled and has a credential, or needs none. <b>Chat</b> reads the route <code>orchestrator</code>, then the route of the project. Chat can also send another key, chosen in its Model list. A <b>card run</b> uses the model saved for its phase, its profile or its agent, if there is one. If not, it reads the route of the card, then the route of its agent (<code>worker</code> when the card names no agent), then the route of the project. Card runs do not read <code>orchestrator</code>. When no route has a usable target, the controller uses the first enabled provider with a credential and a default model; with none, the call is an error. A project route applies in that project only.</InfoNote></span>
    <div class="cluster"><button class="btn small" onclick={() => { loadRoutes(); loadProviders(true); }}>Refresh</button>
      <button bind:this={addBtn} class="btn small primary" disabled={!providers?.length || !!adminNeed} onclick={e => open(null, e)} aria-label="Add model route">Add route</button><RoleNeed need={adminNeed} what="changing model routes" /></div></header>
  <div class="body">
    {#if provErr}<p class="note bad" role="alert">Providers could not be read, so routes cannot be edited: {provErr}</p>
    {:else if providers && !providers.length}<p class="note warn" role="status">The controller lists no providers. Add one under Providers first; a route chooses among them.</p>{/if}
    {#if routesErr}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-routes-missing={missing ? '' : undefined}>{missing ? 'This controller has no model route endpoint (HTTP 404). It may be older than model routing. ' : 'Model routes could not be read. '}{routesErr}</p>
    {:else if !routes}<p class="hint">Loading...</p>
    {:else if !routes.length}<div class="empty left"><h3>No model routes</h3><p>Without a route the controller picks the model itself. Add a route to choose one for an agent or for Chat.</p></div>
    {:else}
      <h3 class="eyebrow">Global routes <span class="count">{split.global.length}</span></h3>
      {#if !split.global.length}<p class="hint">No global route.</p>{/if}
      <ul class="plain stack tight" aria-label="Global routes">{#each split.global as r (r.key)}{@render card(r)}{/each}</ul>
      <h3 class="eyebrow">Project routes <span class="count">{split.project.length}</span></h3>
      {#if !split.project.length}<p class="hint">No project route.</p>{/if}
      <ul class="plain stack tight" aria-label="Project routes">{#each split.project as r (r.key)}{@render card(r)}{/each}</ul>
    {/if}
  </div>
</section>

{#if ed && !adminNeed}
  <section class="panel" id="mr-form" aria-labelledby="mf-h">
    <header><h2 id="mf-h" tabindex="-1">{ed.key ? `Edit the route for ${routeName(ed.key)}` : 'Add model route'}</h2></header>
    <form class="body form narrow" onsubmit={e => { e.preventDefault(); if (!problem) save(); }} aria-label="Model route">
      {#if ed.key}<p class="kvline"><span class="faint">Agent</span> <b>{routeName(f.key)}</b> <span class="faint xs">The key of a saved route does not change. Delete the route to use another key.</span></p>
      {:else}<Combo label="Agent this route is for" bind:value={f.key} options={keys} empty="No agent is loaded." placeholder="Search agents"
        hint="Orchestrator is Chat. Card worker is each card run that names no agent. A project key applies when no earlier route does." />{/if}
      {#if existing}<p class="note warn" role="status" data-replace>A route for <b>{existing.key}</b> exists. Saving replaces it, including its scope.</p>{/if}

      <div class="field"><span id="ms-{uid}">Applies in</span>
        <div class="seg" role="group" aria-labelledby="ms-{uid}">
          <button type="button" aria-pressed={f.scope === 'global'} onclick={() => (f.scope = 'global')}>Every project</button>
          <button type="button" aria-pressed={f.scope === 'project'} onclick={() => (f.scope = 'project')}>One project</button></div></div>
      {#if f.scope === 'project'}
        <Combo label="Project for this route" bind:value={f.project_id} options={projectOptions(rows)} loading={ui.projects === null && !ui.projectsError} error={ui.projectsError && !rows.length ? ui.projectsError : ''}
          empty="The controller has no projects." placeholder="Search projects" />
      {/if}

      <p class="hint">Saving this route changes the primary target and fallbacks for the selected scope. It does not change the agent definition or tool policy.</p>
      <fieldset class="targets"><legend>Targets, first usable wins</legend>
        <div class="tgt" data-form-target="0">
          <p class="eyebrow">Primary</p>
          <Combo label="Primary provider" bind:value={f.primary.provider_id} options={provOpts} loading={providers === null && !provErr} error={provErr} empty="The controller lists no providers." placeholder="Search providers" onchange={id => setProvider(f.primary, id)} />
          <Combo label="Primary model" bind:value={f.primary.model} options={modelOptions(providers, f.primary.provider_id, f.primary.model)} empty={f.primary.provider_id ? 'This provider record has no model.' : 'Choose a provider first.'} placeholder="Search models" />
          {@render refreshRow(f.primary.provider_id)}
        </div>
        {#each f.fallbacks as t, i (i)}
          <div class="tgt" data-form-target={i + 1}>
            <div class="between"><p class="eyebrow">Fallback {i + 1}</p>
              <span class="cluster">
                <button type="button" class="btn small" disabled={i === 0} onclick={() => move(i, -1)} aria-label="Move fallback {i + 1} up">Up</button>
                <button type="button" class="btn small" disabled={i === f.fallbacks.length - 1} onclick={() => move(i, 1)} aria-label="Move fallback {i + 1} down">Down</button>
                <button type="button" class="btn small" onclick={() => dropFallback(i)} aria-label="Remove fallback {i + 1}">Remove</button></span></div>
            <Combo label="Fallback {i + 1} provider" bind:value={t.provider_id} options={provOpts} empty="The controller lists no providers." placeholder="Search providers" onchange={id => setProvider(t, id)} />
            <Combo label="Fallback {i + 1} model" bind:value={t.model} options={modelOptions(providers, t.provider_id, t.model)} empty={t.provider_id ? 'This provider record has no model.' : 'Choose a provider first.'} placeholder="Search models" />
            {@render refreshRow(t.provider_id)}
          </div>
        {/each}
        <div><button type="button" class="btn small" onclick={addFallback} disabled={!providers?.length}>Add fallback</button></div>
        <p class="hint xs">Recorded and discovered models.<InfoNote topic="model lists">Models are the one on the provider record plus the ones the controller discovered from its endpoint. Refresh asks the endpoint again.</InfoNote></p>
      </fieldset>

      {#if conflict}{#key conflict}<EditConflict what="model route" save="Save changes" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
      <div class="cluster"><button class="btn primary" aria-describedby={saveError ? `route-error-${uid}` : undefined} disabled={ui.busy || !!problem || !!adminNeed}>{ed.key ? 'Save changes' : existing ? 'Replace route' : 'Save route'}</button><button type="button" class="btn" onclick={close}>Cancel</button></div>
      {#if saveError}<p class="note bad" role="alert" id="route-error-{uid}" data-route-error>{saveError}</p>{/if}
      {#if problem}<p class="hint" data-problem>Not ready: {problem}</p>{/if}
    </form>
  </section>
{/if}
