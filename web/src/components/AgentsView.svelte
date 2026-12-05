<script>
  // Agents in Control Center, in three separate places: the orchestrator (a singleton), global agents (inherited by every project) and the agents of one
  // project. A project agent with the name of a global agent overrides it in that project. The controller stores and resolves them; names are scoped.
  import InfoNote from './InfoNote.svelte';
  import {onMount, tick} from 'svelte';
  import Combo from './Combo.svelte';
  import RulePicker from './RulePicker.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import ModelRoutes from './ModelRoutes.svelte';
  import AgentModelField from './AgentModelField.svelte';
  import PhaseModelFields from './PhaseModelFields.svelte';
  import {phaseKey, targetLabel} from '../lib/phaseModels.js';
  import {ui, submit, need, refreshAgents, projectRows, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('POST', '/agents'));
  const globalCreatePath = '/agents/definitions/global/create';
  const projectCreatePath = $derived(`/projects/${enc(pid)}/agents/create`);
  const createNeed = path => ui.auth?.principal ? need('POST', path, {signedIn: true}) : 'operator';
  const globalCreateNeed = $derived(createNeed(globalCreatePath));
  const projectCreateNeed = $derived(createNeed(projectCreatePath));
  const saveOrchNeed = $derived(need('PUT', '/agents/global'));
  const resetOrchNeed = $derived(need('POST', '/agents/global/reset'));
  const phaseNeed = $derived(need('PATCH', '/agents/phase-models'));
  import {api, post, put, del, enc} from '../lib/api.js';
  import {projectOptions} from '../lib/format.js';
  import {agentGroups, agentPayload, agentToForm, agentProblem, promptProblem, toolsOf} from '../lib/orchestrator.js';

  let orch = $state(null), orchErr = $state(''), o = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: []});
  let globals = $state(null), globalErr = $state(''), pid = $state(ui.project), proj = $state(null), projErr = $state('');
  let ed = $state(null), a = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: []}), createError = $state(''), nameInput;
  const formNeed = $derived(ed?.name ? adminNeed : ed?.scope === 'project' ? projectCreateNeed : globalCreateNeed);
  let phaseProfile = $state(null), planner = $state(null), editor = $state(null), phaseError = $state('');
  const phaseDirty = $derived(phaseKey(planner) !== phaseKey(phaseProfile?.planner_model) || phaseKey(editor) !== phaseKey(phaseProfile?.editor_model));
  let oPending = $state([]), aPending = $state([]);
  const withPending = f => ({...f, tools: [...f.tools, ...aPending]});
  const blank = () => ({name: '', soul_md: '', system_prompt: '', model: '', tools: []});
  const rows = $derived(projectRows().rows);
  const groups = $derived(agentGroups(globals, proj));
  const globalNames = $derived(new Set((globals ?? []).map(g => g.name)));
  const formProblem = $derived(ed ? (ed.name ? promptProblem(a) : agentProblem(a)) : '');
  const nameClash = $derived(ed && !ed.name && globalNames.has(a.name.trim()));
  const projClash = $derived(ed && !ed.name && (proj ?? []).some(x => typeof x.scope === 'object' && x.name === a.name.trim()));
  const model = d => d.model || 'caller decides';

  function showOrch(def) {
    orch = def; orchErr = ''; o = {name: def.name, soul_md: def.soul_md, system_prompt: def.system_prompt, model: def.model, tools: [...(def.tool_allow ?? [])]}; oPending = [];
  }
  async function loadOrch() {
    try { showOrch(await api('/agents/global')); }
    catch (e) { orchErr = e.message; }
  }
  async function loadGlobals() { try { globals = await api('/agents/definitions/global'); globalErr = ''; } catch (e) { globalErr = e.message; } }
  async function loadProject() {
    proj = null; projErr = ''; if (!pid) return; const id = pid;
    try { const r = await api(`/projects/${enc(id)}/agents`); if (id === pid) proj = r; } catch (e) { if (id === pid) projErr = e.message; }
  }
  // Providers feed the model selects (M7.22). Read once on mount; Retry reads again.
  let providers = $state(null), provErr = $state('');
  async function loadProviders() { provErr = ''; providers = null; try { providers = await api('/providers'); } catch (e) { provErr = e.message; } }
  const reloadAll = async () => { await Promise.all([loadGlobals(), loadProject()]); refreshAgents(); };
  onMount(() => { loadOrch(); loadGlobals(); refreshAgents(); loadProviders(); });
  $effect(() => { pid; ed = null; phaseProfile = null; loadProject(); });
  $effect(() => { if (!pid && ui.project) pid = ui.project; });

  const open = async (scope, d) => {
    phaseProfile = null; createError = ''; aPending = []; ed = {scope, name: d?.name ?? ''}; a = d ? agentToForm(d) : blank();
    if (!d) { await tick(); nameInput?.focus(); }
  };
  const close = () => { ed = null; a = blank(); };

  const saveOrch = () => submit(async () => { await put('/agents/global', {name: o.name.trim() || 'orchestrator', soul_md: o.soul_md, system_prompt: o.system_prompt, model: o.model.trim(), tool_allow: toolsOf([...o.tools, ...oPending]), scope: 'global'}); await loadOrch(); refreshAgents(); }, 'Orchestrator saved.', 'orchestrator');
  const resetOrch = () => submit(async () => { showOrch(await api('/agents/global/reset', {method: 'POST'})); refreshAgents(); }, 'Orchestrator reset to default.', 'orchestrator');

  // A name the controller cannot address in a URL is not removed, and it still answers "deleted". Read the list again to be sure.
  async function removeChecked(name, scope) {
    await del(`/agents/${enc(name)}?scope=${scope}`);
    const left = scope === 'global' ? await api('/agents/definitions/global') : (await api(`/projects/${enc(scope)}/agents`)).filter(x => typeof x.scope === 'object');
    if (left.some(x => x.name === name)) throw new Error(`The controller answered but "${name}" is still listed. Names with special characters cannot be addressed.`);
  }
  const save = async () => { if (formNeed || ui.busy) return; const nm = a.name.trim(), form = ed; createError = ''; const ok = await submit(async () => {
    const scope = ed.scope, editing = ed.name;
    if (!editing) { await post(scope === 'project' ? projectCreatePath : globalCreatePath, agentPayload(withPending(a), scope === 'project' ? {project: pid} : 'global')); }
    else if (scope === 'project') { await post(`/projects/${enc(pid)}/agents`, agentPayload(withPending(a), {project: pid})); }
    else {
      // The controller refuses to overwrite a registered global agent, so an edit removes it and registers it again. The old definition is put back if that fails.
      const old = (globals ?? []).find(x => x.name === editing);
      await removeChecked(editing, 'global');
      try { await post('/agents/definitions/global', agentPayload(withPending(a), 'global')); }
      catch (e) { if (old) await post('/agents/definitions/global', old).catch(() => {}); throw e; }
    }
    close(); await reloadAll(); return scope;
  }, s => `${s === 'global' ? 'Global' : 'Project'} agent ${nm} saved.`, nm);
    if (!ok && ed === form && !form.name) createError = ui.failure;
  };
  const remove = (d, scope) => submit(async () => { await removeChecked(d.name, scope === 'global' ? 'global' : pid); if (ed?.name === d.name && ed.scope === (scope === 'global' ? 'global' : 'project')) close(); await reloadAll(); },
    scope === 'global' ? `Global agent ${d.name} removed.` : `Project agent ${d.name} removed.`, d.name);

  function openPhase(d) {
    close(); phaseProfile = d; phaseError = ''; planner = d.planner_model ?? null; editor = d.editor_model ?? null;
  }
  async function savePhase() {
    if (!phaseDirty || phaseNeed || !phaseProfile) return;
    const profile = phaseProfile;
    phaseError = '';
    const ok = await submit(async () => {
      const {name, scope} = profile;
      await api('/agents/phase-models', {method: 'PATCH', body: JSON.stringify({name, scope, planner_model: planner, editor_model: editor})});
      if (phaseProfile === profile) phaseProfile = null;
      await reloadAll();
    }, 'Phase models saved.', profile.name);
    if (!ok && phaseProfile === profile) phaseError = ui.failure;
  }
</script>

{#snippet card(d, scope, kind)}
  <li class="item-card" data-agent={d.name} data-scope={scope} data-kind={kind}>
    <div class="between"><b>{d.name}</b>
      <span class="badges">
        <span class="badge plain">{scope === 'global' ? 'global' : 'project'}</span>
        {#if kind === 'override'}<span class="badge" data-tone="warn" data-override><span class="shape" aria-hidden="true"></span>overrides global</span>{/if}
        {#if kind === 'inherited'}<span class="badge" data-tone="info"><span class="shape" aria-hidden="true"></span>inherited</span>{/if}
      </span></div>
    <p class="sub">model {model(d)} | tools {d.tool_allow.length}{d.tool_allow.length ? ': ' + d.tool_allow.join(', ') : ''}</p>
    {#if d.planner_model || d.editor_model}
      <p class="small wrap-any">Planner: {targetLabel(d.planner_model) || 'not set'} · Editor: {targetLabel(d.editor_model) || 'not set'}</p>
    {/if}
    {#if kind !== 'inherited'}
      <div class="cluster" style="margin-top:var(--s-2)">
        <button class="btn small" disabled={ui.busy} onclick={() => open(scope, d)} aria-label="Edit {scope} agent {d.name}">Edit</button>
        <button class="btn small" disabled={ui.busy || !!phaseNeed} onclick={() => openPhase(d)} aria-label="Set phase models for {scope} agent {d.name}">Phase models</button>
        <RoleNeed need={phaseNeed} what="changing phase models" />
        <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || !!adminNeed} onconfirm={() => remove(d, scope)} />
      </div>
      {#if kind === 'override'}<p class="hint">Deleting this override makes the global agent apply again in this project.</p>{/if}
    {:else}<p class="hint">Defined globally. Edit it under Global agents.</p>{/if}
  </li>
{/snippet}

<div class="stack">
  <p class="hint">A SOUL.md and a system prompt do not grant permissions.<InfoNote topic="agent identity">A SOUL.md and a system prompt shape identity. They do not grant permissions: the tool allowlist and the Tool permissions policy are enforced by the controller.</InfoNote></p>

  <section class="panel" aria-labelledby="ao-h">
    <header><h2 id="ao-h">Orchestrator</h2><span class="badge plain">single, not a named agent</span></header>
    <div class="body">
      <p class="hint">One record, without scope.<InfoNote topic="the default orchestrator">The default orchestrator is one record. It is not in the global or project lists below and has no scope.</InfoNote></p>
      {#if orchErr}<p class="note bad" role="alert">{orchErr}</p>
      {:else if !orch}<p class="hint">Loading...</p>
      {:else}
        <form class="form" onsubmit={e => { e.preventDefault(); saveOrch(); }} aria-label="Orchestrator">
          <div class="split"><label class="field"><span>Name</span><input bind:value={o.name}></label><AgentModelField label="Orchestrator model" bind:value={o.model} {providers} error={provErr} onretry={loadProviders} /></div>
          <label class="field"><span>SOUL.md</span><textarea rows="4" bind:value={o.soul_md}></textarea></label>
          <label class="field"><span>System prompt</span><textarea rows="4" bind:value={o.system_prompt}></textarea></label>
          <RulePicker label="Tool allowlist" multiple bind:values={o.tools} bind:pending={oPending} mode="exact" placeholder="Search tools, or type a name" />
          <div class="cluster">
            <button class="btn primary" disabled={ui.busy || !!saveOrchNeed}>Save orchestrator</button>
            {#if orch.is_default === false}
              <ConfirmButton label="Reset to default" confirmLabel="Confirm reset" disabled={ui.busy || !!resetOrchNeed} onconfirm={resetOrch} />
              <RoleNeed need={resetOrchNeed} what="resetting the orchestrator" />
            {/if}
          </div>
          {#if orch.is_default === false}<p class="hint">The saved definition differs from the built-in default. Reset discards the saved prompts, model selection, and tool allowlist.</p>{/if}
        </form>
      {/if}
    </div>
  </section>

  <ModelRoutes {globals} projectAgents={proj} {pid} />

  <section class="panel" aria-labelledby="ag-h">
    <header><h2 id="ag-h">Global agents {#if globals}<span class="count">{globals.length}</span>{/if}</h2>
      <button class="btn small primary" disabled={ui.busy || !!globalCreateNeed} onclick={() => open('global')}>Add global agent</button></header>
    <div class="body">
      {#if !ui.auth?.principal}<p class="hint">Sign in as an Operator or higher in Control Center, Access to create a global agent.</p>{:else}<RoleNeed need={globalCreateNeed} what="creating a global agent" />{/if}
      <p class="hint">Global agents are inherited by every project.</p>
      {#if globalErr}<p class="note bad" role="alert">{globalErr.includes('(404)') ? 'This controller has no global agent endpoint (HTTP 404). ' : 'Global agents could not be read. '}{globalErr}</p>
      {:else if !globals}<p class="hint">Loading...</p>
      {:else if !globals.length}<div class="empty left"><h3>No global agents</h3><p>Add one so every project can use it.</p></div>
      {:else}<ul class="plain stack tight" aria-label="Global agents">{#each globals as d (d.name)}{@render card(d, 'global', 'global')}{/each}</ul>{/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="ap-h">
    <header><h2 id="ap-h">Project agents</h2>
      <button class="btn small primary" disabled={ui.busy || !pid || !!projectCreateNeed} onclick={() => open('project')}>Add project agent</button></header>
    <div class="body">
      {#if !ui.auth?.principal}<p class="hint">Sign in as an Operator or higher in Control Center, Access to create a project agent.</p>{:else if pid}<RoleNeed need={projectCreateNeed} what="creating a project agent" />{/if}
      <Combo label="Project" bind:value={pid} options={projectOptions(rows)} loading={ui.projects === null && !ui.projectsError} error={ui.projectsError && !rows.length ? ui.projectsError : ''}
        empty="The controller has no projects. Create one on the Projects page." placeholder="Search projects" />
      {#if !pid}<p class="hint">Choose a project to see its agents.</p>
      {:else if projErr}<p class="note bad" role="alert">Project agents could not be read. {projErr}</p>
      {:else if !proj}<p class="hint">Loading...</p>
      {:else}
        <h3 class="eyebrow">Defined in {projectLabel(pid)} {#if groups.overrides.length + groups.projectOnly.length}<span class="count">{groups.overrides.length + groups.projectOnly.length}</span>{/if}</h3>
        {#if !groups.overrides.length && !groups.projectOnly.length}<p class="hint">This project defines no agent of its own.</p>{/if}
        <ul class="plain stack tight" aria-label="Project agents">
          {#each groups.overrides as d (d.name)}{@render card(d, 'project', 'override')}{/each}
          {#each groups.projectOnly as d (d.name)}{@render card(d, 'project', 'project')}{/each}
        </ul>
        <h3 class="eyebrow">Inherited from global {#if groups.inherited.length}<span class="count">{groups.inherited.length}</span>{/if}</h3>
        {#if !groups.inherited.length}<p class="hint">{groups.overridden.length ? 'Every global agent is overridden in this project.' : 'No global agent is inherited.'}</p>{/if}
        <ul class="plain stack tight" aria-label="Inherited agents">{#each groups.inherited as d (d.name)}{@render card(d, 'global', 'inherited')}{/each}</ul>
      {/if}
    </div>
  </section>

  {#if phaseProfile}
    <section class="panel" aria-labelledby="agent-phase-h">
      <header><h2 id="agent-phase-h">Phase models for {phaseProfile.name}</h2></header>
      <form class="body form narrow" aria-label="Agent phase models" onsubmit={e => { e.preventDefault(); savePhase(); }}>
        <PhaseModelFields bind:planner bind:editor project={phaseProfile.scope?.project} disabled={ui.busy || !!phaseNeed} />
        {#if phaseError}<p class="note bad" role="alert" data-row-error>{phaseError}</p>{/if}
        <div class="cluster">
          <button class="btn primary" disabled={ui.busy || !!phaseNeed || !phaseDirty}>Save phase models</button>
          <button type="button" class="btn" onclick={() => (phaseProfile = null)}>Cancel</button>
        </div>
      </form>
    </section>
  {/if}
  {#if ed}
    <section class="panel" id="ag-form" aria-labelledby="af-h">
      <header><h2 id="af-h">{ed.name ? 'Edit' : 'Add'} {ed.scope === 'global' ? 'global' : 'project'} agent{ed.scope === 'project' ? ` in ${projectLabel(pid)}` : ''}</h2></header>
      <form class="body form narrow" oninput={() => (createError = '')} onsubmit={e => { e.preventDefault(); if (!formProblem && !nameClash && !projClash) save(); }} aria-label="Agent definition">
        <label class="field"><span>Name (case-sensitive)</span><input bind:this={nameInput} bind:value={a.name} maxlength={ed.name ? undefined : 96} required readonly={!!ed.name} aria-readonly={ed.name ? 'true' : undefined} autocomplete="off" spellcheck="false"></label>
        
        {#if nameClash}<p class="hint bad-t">A global agent with this name exists. Choose a different name.</p>
        {:else if projClash}<p class="hint bad-t">This project already has an agent with this name. Choose a different name.</p>{/if}
        {#if !ed.name && !nameClash && !projClash}<p class="hint">Choose a new name. It cannot match another agent in any project or the global list.</p>{/if}
        <AgentModelField label="Agent model" bind:value={a.model} {providers} error={provErr} onretry={loadProviders} />
        <label class="field"><span>SOUL.md</span><textarea rows="4" bind:value={a.soul_md}></textarea></label>
        <label class="field"><span>System prompt (required)</span><textarea rows="4" bind:value={a.system_prompt} required></textarea></label>
        <RulePicker project={pid} label="Tool allowlist" multiple bind:values={a.tools} bind:pending={aPending} mode="exact" placeholder="Search tools, or type a name" />
        {#if ed.scope === 'global' && ed.name}<p class="hint">The controller does not overwrite a registered global agent, so saving removes it and registers it again. The old definition is put back if that fails.</p>{/if}
        {#if createError}<p class="note bad" role="alert">{createError}</p>{/if}
        <div class="cluster"><button class="btn primary" disabled={ui.busy || !!formProblem || nameClash || projClash || !!formNeed}>{ed.name ? 'Save changes' : 'Create agent'}</button><button type="button" class="btn" onclick={close}>Cancel</button></div>
        {#if formProblem && (a.name || ed.name)}<p class="hint" class:bad-t={a.name && !ed.name && /Use letters/.test(formProblem)}>Not ready: {formProblem}</p>{/if}
      </form>
    </section>
  {/if}
</div>
