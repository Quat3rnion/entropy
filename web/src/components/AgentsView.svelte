<script>
  import {registerDraft, allowDiscard} from '../lib/unsaved.js';
  // Agents in Control Center, in three separate places: the orchestrator (a singleton), global agents (inherited by every project) and the agents of one
  // project. A project agent with the name of a global agent overrides it in that project. The controller stores and resolves them; names are scoped.
  import InfoNote from './InfoNote.svelte';
  import Dialog from './Dialog.svelte';
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import RulePicker from './RulePicker.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import ModelRoutes from './ModelRoutes.svelte';
  import AgentModelField from './AgentModelField.svelte';
  import AgentPermissionEditor from './AgentPermissionEditor.svelte';
  import PhaseModelFields from './PhaseModelFields.svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, sameForm, saveOver} from '../lib/editConflict.js';
  import {phaseKey, targetLabel} from '../lib/phaseModels.js';
  import {ui, submit, need, refreshAgents, projectRows, projectLabel, goTo} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  import {blockOf} from '../lib/auth.js';
  const deleteNeed = name => need('DELETE', `/agents/${enc(name)}`);
  const globalCreatePath = '/agents/definitions/global/create';
  const projectAgentsPath = id => `/projects/${enc(id)}/agents`;
  const projectCreatePath = id => `${projectAgentsPath(id)}/create`;
  // Create and edit routes are signed_in: the controller wants a session and the role even while panel sign-in is off.
  // blockOf returns 'sign-in' when nobody is signed in; the role for that message comes from the controller's route table.
  const createNeed = path => blockOf(ui.auth, 'POST', path, {signedIn: true});
  const editBlock = (scope, project) => blockOf(ui.auth, 'PATCH', scope === 'project' ? projectAgentsPath(project) : '/agents/definitions', {signedIn: true});
  const editRole = scope => (scope === 'project' ? 'operator' : 'admin');
  const globalCreateNeed = $derived(createNeed(globalCreatePath));
  const projectCreateNeed = $derived(createNeed(projectCreatePath(pid)));
  const saveOrchNeed = $derived(need('PUT', '/agents/global'));
  const resetOrchNeed = $derived(need('POST', '/agents/global/reset'));
  const phaseNeed = $derived(need('PATCH', '/agents/phase-models'));
  import {api, post, put, del, enc} from '../lib/api.js';
  import {sharedRead, accountKey} from '../lib/sharedRead.js';
  import {projectOptions} from '../lib/format.js';
  import {agentModelLabel, agentModelUnused, AGENT_MODEL_UNUSED} from '../lib/routing.js';
  import {agentGroups, agentPayload, agentToForm, agentProblem, promptProblem, toolsOf} from '../lib/orchestrator.js';

  let orch = $state(null), orchErr = $state(''), oConflict = $state.raw(null), o = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: []});
  let globals = $state(null), globalErr = $state(''), pid = $state(ui.project), proj = $state(null), projErr = $state('');
  let ed = $state(null), a = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: []}), saveError = $state('');
  let policyDirty = $state(false);
  const editPath = form => form.scope === 'project' ? projectAgentsPath(form.project) : '/agents/definitions';
  const formNeed = $derived(ed?.name ? editBlock(ed.scope, ed.project)
    : ed?.scope === 'project' ? createNeed(projectCreatePath(ed.project)) : globalCreateNeed);
  // CC-6: an agent that this principal cannot save opens read-only, and its card says View, not Edit.
  const viewOnly = $derived(!!ed?.name && !!formNeed);
  let phaseProfile = $state(null), planner = $state(null), editor = $state(null), phaseError = $state(''), phaseConflict = $state.raw(null);
  const phaseDirty = $derived(phaseKey(planner) !== phaseKey(phaseProfile?.planner_model) || phaseKey(editor) !== phaseKey(phaseProfile?.editor_model));
  let oPending = $state([]), aPending = $state([]);
  const withPending = f => ({...f, tools: [...f.tools, ...aPending]});
  const blank = () => ({name: '', soul_md: '', system_prompt: '', model: '', tools: []});
  const rows = $derived(projectRows().rows);
  const groups = $derived(agentGroups(globals, proj));
  const globalNames = $derived(new Set((globals ?? []).map(g => g.name)));
  const formProblem = $derived(ed ? (ed.name ? promptProblem(a) : agentProblem(a)) : '');
  const nameClash = $derived(ed && !ed.name && globalNames.has(a.name.trim()));
  const draftProjectRows = $derived(ed?.project === pid ? proj : ed?.projectRows);
  const projClash = $derived(ed && !ed.name && (draftProjectRows ?? []).some(x => typeof x.scope === 'object' && x.name === a.name.trim()));
  const model = d => (d.model ? agentModelLabel(providers, d.model) + (agentModelUnused(providers, d.model) ? `. ${AGENT_MODEL_UNUSED}` : '') : 'caller decides');

  const orchForm = def => ({name: def.name, soul_md: def.soul_md, system_prompt: def.system_prompt, model: def.model, tools: [...(def.tool_allow ?? [])]});
  function showOrch(def) {
    orch = def; orchErr = ''; o = orchForm(def); oPending = []; oConflict = null;
  }
  async function loadOrch() {
    try { showOrch(await api('/agents/global')); }
    catch (e) { orchErr = e.message; }
  }
  async function loadGlobals() { try { globals = await api('/agents/definitions/global'); globalErr = ''; } catch (e) { globalErr = e.message; } }
  async function loadProject(refresh = false) {
    if (!refresh) proj = null; projErr = ''; if (!pid) return; const id = pid;
    try { const r = await api(`/projects/${enc(id)}/agents`); if (id === pid) proj = r; } catch (e) { if (id === pid) projErr = e.message; }
  }
  // Providers feed the model selects (M7.22). Read once on mount; Retry reads again.
  let providers = $state(null), provErr = $state(''), modelRoutes = $state(null);
  // 3.09: Model routes below reads the same list when the section opens; sharedRead sends one request for both. Retry reads again.
  async function loadProviders(fresh = false) { provErr = ''; providers = null; try { providers = await sharedRead('/providers', {account: accountKey(ui.auth), fresh}); } catch (e) { provErr = e.message; } }
  // Without the routes the select still offers the provider models; the Model routes section below shows the read error.
  async function loadModelRoutes() { try { modelRoutes = await sharedRead('/model-routes', {account: accountKey(ui.auth)}); } catch { modelRoutes = null; } }
  const reloadAll = async () => { await Promise.all([loadGlobals(), loadProject(true)]); refreshAgents(); };
  onMount(() => { loadOrch(); loadGlobals(); refreshAgents(); loadProviders(); loadModelRoutes(); });
  const orchDraft = {scope: 'view', label: 'orchestrator', dirty: () => !!orch && !saveOrchNeed && (!sameForm(o, orchForm(orch)) || oPending.length > 0), discard: () => showOrch(orch)};
  onMount(() => registerDraft(orchDraft));
  onMount(() => registerDraft({scope: 'view', get label() { return ed ? `agent ${ed.name || a.name || 'form'}` : 'phase models'; }, dirty: () => editorDirty(), discard: () => { close(); phaseProfile = null; }}));
  $effect(() => { pid; loadProject(); });
  let lastUiProject = ui.project;
  $effect(() => {
    const next = ui.project;
    if (next && next !== lastUiProject) { lastUiProject = next; pid = next; }
    else if (!pid && next) pid = next;
  });

  const open = (scope, d) => {
    loadModelRoutes(); // a route can be new since this page opened
    phaseProfile = null; saveError = ''; policyDirty = false; aPending = []; a = d ? agentToForm(d) : blank();
    ed = {scope, project: pid, projectRows: proj, name: d?.name ?? '', revision: d?.revision, initial: JSON.stringify(a)};
  };
  const close = () => { ed = null; a = blank(); policyDirty = false; };
  const editorDirty = () => (ed ? ed.initial !== JSON.stringify(a) || aPending.length > 0 || policyDirty : !!phaseProfile && phaseDirty);
  function dismiss() {
    if (ui.busy) return false;
    if (editorDirty() && !allowDiscard({label: ed ? `agent ${ed.name || a.name || 'form'}` : 'phase models', dirty: editorDirty, discard: () => {}})) return false;
    close(); phaseProfile = null; return true;
  }
  const openProviders = () => { if (dismiss()) goTo('settings:providers'); };

  // The save sends the whole definition without a version, so it is compared with the stored one first.
  const saveOrch = () => submit(async () => {
    const form = {...$state.snapshot(o), name: o.name.trim() || 'orchestrator', model: o.model.trim(), tools: toolsOf([...o.tools, ...oPending])};
    try {
      await saveOver({what: 'orchestrator', form, original: orchForm(orch), read: async () => { const row = await api('/agents/global'); return {form: orchForm(row), row}; },
        write: () => put('/agents/global', {name: form.name, soul_md: form.soul_md, system_prompt: form.system_prompt, model: form.model, tool_allow: form.tools, scope: 'global'})});
    } catch (e) { if (e.newer) { orch = e.newer.row; o = e.newer.form; oPending = []; oConflict = {rows: conflictRows(e.newer.changes, FIELDS, shownValue)}; } throw e; }
    await loadOrch(); refreshAgents();
  }, 'Orchestrator saved.', 'orchestrator');
  function useNewerOrch() { if (allowDiscard(orchDraft)) showOrch(orch); }
  const resetOrch = () => submit(async () => { showOrch(await api('/agents/global/reset', {method: 'POST'})); refreshAgents(); }, 'Orchestrator reset to default.', 'orchestrator');

  // A name the controller cannot address in a URL is not removed, and it still answers "deleted". Read the list again to be sure.
  async function removeChecked(name, scope) {
    await del(`/agents/${enc(name)}?scope=${scope}`);
    const left = scope === 'global' ? await api('/agents/definitions/global') : (await api(`/projects/${enc(scope)}/agents`)).filter(x => typeof x.scope === 'object');
    if (left.some(x => x.name === name)) throw new Error(`The controller answered but "${name}" is still listed. Names with special characters cannot be addressed.`);
  }
  const storedRows = async form => form.scope === 'project' ? (await api(projectAgentsPath(form.project))).filter(x => typeof x.scope === 'object') : api('/agents/definitions/global');
  const FIELDS = {soul_md: 'SOUL.md', system_prompt: 'System prompt', model: 'Agent model', tools: 'Tool allowlist', planner_model: 'Planner model', editor_model: 'Editor model'};
  const shownValue = ({field, value}) => field === 'tools' ? (value ?? []).join(', ') || 'none' : field === 'model' ? value || 'caller decides' : field.endsWith('_model') ? targetLabel(value) || 'not set' : String(value ?? '');
  // An agent tool or another user saved this agent first. Keep the typed text and show that version; the next save names its revision.
  function takeNewer(form, {row, form: merged, original, changes}) {
    reloadAll();
    if (ed !== form) return;
    a = merged; aPending = []; ed = {...form, revision: row.revision, initial: JSON.stringify(original), saved: false, conflict: {rows: conflictRows(changes, FIELDS, shownValue)}};
  }
  function useNewer() {
    const dirty = ed.initial !== JSON.stringify(a) || aPending.length > 0;
    if (dirty && !allowDiscard({label: `agent ${ed.name}`, dirty: () => true, discard: () => {}})) return;
    a = JSON.parse(ed.initial); aPending = []; saveError = ''; ed = {...ed, conflict: null};
  }
  // The answer to a save has no revision. Take it from the list, but only when that row is what was saved; else the next save must conflict.
  function revisionAfter(form, saved) {
    const row = (form.scope === 'project' ? proj : globals)?.find(x => x.name === saved.name && (typeof x.scope === 'object') === (form.scope === 'project'));
    return row && JSON.stringify(agentToForm(row)) === JSON.stringify(agentToForm(saved)) ? row.revision : form.revision ?? 'unknown';
  }
  const save = async () => { if (formNeed || ui.busy) return; const nm = a.name.trim(), form = ed; let saved; saveError = ''; const ok = await submit(async () => {
    const {scope, name: editing, project} = form;
    const payload = agentPayload(withPending(a), scope === 'project' ? {project} : 'global');
    if (editing) {
      const read = async () => { const row = (await storedRows(form)).find(x => x.name === editing); return row ? {form: agentToForm(row), version: row.revision, row} : null; };
      try {
        const done = await saveOver({what: 'agent', form: agentToForm(payload), original: JSON.parse(form.initial), version: form.revision, read,
          write: () => api(editPath(form), {method: 'PATCH', body: JSON.stringify({...payload, ...(form.revision ? {before_revision: form.revision} : {})})})});
        saved = done.result ?? done.stored.row;
      } catch (e) { if (e.newer) takeNewer(form, e.newer); else if (e.gone) reloadAll(); throw e; }
    } else saved = await post(scope === 'project' ? projectCreatePath(project) : globalCreatePath, payload);
    await reloadAll(); return scope;
  }, s => `${s === 'global' ? 'Global' : 'Project'} agent ${nm} saved. Only the definition was written.`, nm);
    if (ed !== form) return;
    if (!ok) { saveError = ui.failure; return; }
    if (form.name && !policyDirty) { close(); return; }
    aPending = []; a = agentToForm(saved);
    ed = {...form, name: saved.name, created: !form.name, saved: true, conflict: null, revision: revisionAfter(form, saved), initial: JSON.stringify(a)};
  };
  const remove = (d, scope) => submit(async () => { await removeChecked(d.name, scope === 'global' ? 'global' : pid); if (ed?.name === d.name && ed.scope === (scope === 'global' ? 'global' : 'project')) close(); await reloadAll(); },
    scope === 'global' ? `Global agent ${d.name} removed.` : `Project agent ${d.name} removed.`, d.name);

  function openPhase(d) {
    close(); phaseProfile = d; phaseError = ''; phaseConflict = null; planner = d.planner_model ?? null; editor = d.editor_model ?? null;
  }
  const phaseForm = d => ({planner_model: d.planner_model ?? null, editor_model: d.editor_model ?? null});
  async function savePhase() {
    if (!phaseDirty || phaseNeed || !phaseProfile) return;
    const profile = phaseProfile;
    phaseError = '';
    const ok = await submit(async () => {
      const {name, scope} = profile;
      const form = {planner_model: $state.snapshot(planner), editor_model: $state.snapshot(editor)};
      try {
        await saveOver({what: 'agent', form, original: phaseForm(profile), read: async () => {
          const row = (await storedRows(typeof scope === 'object' ? {scope: 'project', project: scope.project} : {scope: 'global'})).find(x => x.name === name);
          return row ? {form: phaseForm(row), row} : null;
        }, write: () => api('/agents/phase-models', {method: 'PATCH', body: JSON.stringify({name, scope, ...form})})});
      } catch (e) {
        if (e.newer && phaseProfile === profile) {
          phaseProfile = e.newer.row; planner = e.newer.form.planner_model ?? null; editor = e.newer.form.editor_model ?? null; phaseConflict = {rows: conflictRows(e.newer.changes, FIELDS, shownValue)};
        }
        throw e;
      }
      await reloadAll();
    }, 'Phase models saved.', profile.name);
    if (phaseProfile === profile) { if (ok) phaseProfile = null; else phaseError = ui.failure; }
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
      {@const block = editBlock(scope, pid)}{@const delNeed = deleteNeed(d.name)}
      <div class="cluster" style="margin-top:var(--s-2)">
        <button class="btn small" disabled={ui.busy} onclick={() => open(scope, d)} aria-label="{block ? 'View' : 'Edit'} {scope} agent {d.name}" data-agent-open={block ? 'view' : 'edit'}>{block ? 'View' : 'Edit'}</button>
        <button class="btn small" disabled={ui.busy || !!phaseNeed} onclick={() => openPhase(d)} aria-label="Set phase models for {scope} agent {d.name}">Phase models</button>
        <RoleNeed need={phaseNeed} what="changing phase models" />
        <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || !!delNeed} onconfirm={() => remove(d, scope)} />
        <RoleNeed need={delNeed} what="deleting this agent" />
      </div>
      {#if block}<p class="hint xs" data-agent-readonly>{block === 'sign-in' ? `Read-only: editing needs a signed-in ${editRole(scope) === 'admin' ? 'Admin' : 'Operator'} or higher.` : block === 'unknown' ? 'Read-only: the controller did not report access for editing.' : `Read-only: editing needs the ${block} role.`}</p>{/if}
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
          <div class="split"><label class="field"><span>Name</span><input bind:value={o.name}></label><AgentModelField label="Orchestrator model" bind:value={o.model} {providers} routes={modelRoutes} error={provErr} onretry={() => loadProviders(true)} /></div>
          <label class="field"><span>SOUL.md</span><textarea rows="4" bind:value={o.soul_md}></textarea></label>
          <label class="field"><span>System prompt</span><textarea rows="4" bind:value={o.system_prompt}></textarea></label>
          <RulePicker label="Tool allowlist" multiple bind:values={o.tools} bind:pending={oPending} mode="exact" placeholder="Search tools, or type a name" />
          {#if oConflict}{#key oConflict}<EditConflict what="orchestrator" save="Save orchestrator" rows={oConflict.rows} disabled={ui.busy} onuse={useNewerOrch} />{/key}{/if}
          <div class="cluster">
            <button class="btn primary" disabled={ui.busy || !!saveOrchNeed || !orchDraft.dirty()}>Save orchestrator</button>
            {#if orchDraft.dirty()}<button type="button" class="btn ghost" disabled={ui.busy} onclick={() => showOrch(orch)}>Discard changes</button>{/if}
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
      {#if globalCreateNeed === 'sign-in'}<p data-signin-hint><RoleNeed need="sign-in" role="operator" what="creating a global agent" /></p>{:else}<RoleNeed need={globalCreateNeed} what="creating a global agent" />{/if}
      <p class="hint">Global agents are inherited by every project.</p>
      {#if globalErr}<p class="note bad" role="alert">{globalErr.includes('(404)') ? 'This controller has no global agent endpoint (HTTP 404). ' : 'Global agents could not be read. '}{globalErr}</p>
      {:else if !globals}<p class="hint">Loading...</p>
      {:else if !globals.length}<div class="empty left"><h3>No global agents</h3><p>Add one so every project can use it.</p></div>
      {:else}<ul class="plain divided-list" aria-label="Global agents">{#each globals as d (d.name)}{@render card(d, 'global', 'global')}{/each}</ul>{/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="ap-h">
    <header><h2 id="ap-h">Project agents</h2>
      <button class="btn small primary" disabled={ui.busy || !pid || !!projectCreateNeed} onclick={() => open('project')}>Add project agent</button></header>
    <div class="body">
      {#if projectCreateNeed === 'sign-in'}<p data-signin-hint><RoleNeed need="sign-in" role="operator" what="creating a project agent" /></p>{:else if pid}<RoleNeed need={projectCreateNeed} what="creating a project agent" />{/if}
      <Combo label="Project" bind:value={pid} options={projectOptions(rows)} loading={ui.projects === null && !ui.projectsError} error={ui.projectsError && !rows.length ? ui.projectsError : ''}
        empty="The controller has no projects. Create one on the Projects page." placeholder="Search projects" />
      {#if !pid}<p class="hint">Choose a project to see its agents.</p>
      {:else if projErr}<p class="note bad" role="alert">Project agents could not be read. {projErr}</p>
      {:else if !proj}<p class="hint">Loading...</p>
      {:else}
        <h3 class="eyebrow">Defined in {projectLabel(pid)} {#if groups.overrides.length + groups.projectOnly.length}<span class="count">{groups.overrides.length + groups.projectOnly.length}</span>{/if}</h3>
        {#if !groups.overrides.length && !groups.projectOnly.length}<p class="hint">This project defines no agent of its own.</p>{/if}
        <ul class="plain divided-list" aria-label="Project agents">
          {#each groups.overrides as d (d.name)}{@render card(d, 'project', 'override')}{/each}
          {#each groups.projectOnly as d (d.name)}{@render card(d, 'project', 'project')}{/each}
        </ul>
        <h3 class="eyebrow">Inherited from global {#if groups.inherited.length}<span class="count">{groups.inherited.length}</span>{/if}</h3>
        {#if !groups.inherited.length}<p class="hint">{groups.overridden.length ? 'Every global agent is overridden in this project.' : 'No global agent is inherited.'}</p>{/if}
        <ul class="plain divided-list" aria-label="Inherited agents">{#each groups.inherited as d (d.name)}{@render card(d, 'global', 'inherited')}{/each}</ul>
      {/if}
    </div>
  </section>

  {#if phaseProfile}
    <Dialog title="Phase models for {phaseProfile.name}" variant="agent-editor" onclose={dismiss}>
      <form class="agent-editor-form" aria-label="Agent phase models" onsubmit={e => { e.preventDefault(); savePhase(); }}>
        <div class="form agent-editor-fields">
          <p class="hint">{phaseProfile.scope === 'global' ? 'Global agent' : `Project agent in ${projectLabel(phaseProfile.scope.project)}`}</p>
          <PhaseModelFields bind:planner bind:editor project={phaseProfile.scope?.project} disabled={ui.busy || !!phaseNeed} onproviders={openProviders} />
        </div>
        <div class="agent-editor-actions">
          {#if phaseConflict}{#key phaseConflict}<EditConflict what="agent" save="Save phase models" rows={phaseConflict.rows} disabled={ui.busy} onuse={() => { if (allowDiscard({label: 'phase models', dirty: () => phaseDirty, discard: () => {}})) openPhase(phaseProfile); }} />{/key}{/if}
          {#if phaseError}<p class="note bad" role="alert" data-row-error>{phaseError}</p>{/if}
          <div class="cluster">
            <button class="btn primary" disabled={ui.busy || !!phaseNeed || !phaseDirty}>Save phase models</button>
            <button type="button" class="btn" disabled={ui.busy} onclick={dismiss}>Cancel</button>
          </div>
        </div>
      </form>
    </Dialog>
  {/if}
  {#if ed}
    <Dialog title="{ed.name ? (viewOnly ? 'View' : 'Edit') : 'Add'} {ed.scope} agent{ed.name ? ` ${ed.name}` : ''}" variant="agent-editor" onclose={dismiss}>
      <div class="agent-editor-form">
        <div class="agent-editor-fields">
          {#if ed.conflict}{#key ed.conflict}<div class="newer"><EditConflict what="agent" save="Save changes to definition" rows={ed.conflict.rows} disabled={ui.busy} onuse={useNewer} /></div>{/key}{/if}
          <form id="agent-definition" class="agent-editor-sections" oninput={() => (saveError = '')} onsubmit={e => { e.preventDefault(); if (!formProblem && !nameClash && !projClash) save(); }} aria-label="Agent definition" aria-busy={ui.busy}>
            <fieldset class="form" disabled={ui.busy || viewOnly}>
              <legend>Identity &amp; instructions</legend>
              <p class="hint">{ed.scope === 'global' ? 'Inherited by every project unless the project overrides it.' : `Defined in ${projectLabel(ed.project)}.`}</p>
              <div class="form tight">
                <label class="field"><span>Name (case-sensitive)</span><input data-autofocus={ed.name ? undefined : true} bind:value={a.name} maxlength={ed.name ? undefined : 96} required readonly={!!ed.name} aria-readonly={ed.name ? 'true' : undefined} autocomplete="off" spellcheck="false" aria-describedby={ed.name ? undefined : 'agent-name-hint'}></label>
                {#if !ed.name}<p class="hint" id="agent-name-hint" class:bad-t={nameClash || projClash}>{nameClash ? 'A global agent with this name exists. Choose a different name.' : projClash ? 'This project already has an agent with this name. Choose a different name.' : 'Choose a new name. It cannot match another agent in any project or the global list.'}</p>{/if}
              </div>
              <div class="split">
                <label class="field"><span>SOUL.md</span><textarea rows="5" bind:value={a.soul_md} data-autofocus={ed.name && !viewOnly ? true : undefined}></textarea></label>
                <label class="field"><span>System prompt (required)</span><textarea rows="5" bind:value={a.system_prompt} required></textarea></label>
              </div>
            </fieldset>
            <fieldset class="form" disabled={ui.busy || viewOnly}>
              <legend>Model</legend>
              <AgentModelField label="Agent model" bind:value={a.model} {providers} routes={modelRoutes} project={ed.scope === 'project' ? ed.project : ''} error={provErr} onretry={() => loadProviders(true)} onproviders={openProviders} />
            </fieldset>
            <fieldset class="form" disabled={ui.busy || viewOnly}>
              <legend>Tool permissions</legend>
              <p class="hint">The allowlist does not grant permission. The controller also checks the policy for this agent name.</p>
              {#key ed.name}
                <RulePicker project={ed.project} label="Tool allowlist" multiple bind:values={a.tools} bind:pending={aPending} mode="exact" placeholder="Search tools, or type a name" />
              {/key}
            </fieldset>
          </form>
           {#if ed.name}
             {#key `${ed.scope}:${ed.project}:${ed.name}`}
               <section class="stack tight" aria-label="Controller tool policy">
                 <h3 class="eyebrow">Controller tool policy</h3>
                 <AgentPermissionEditor agent={ed.name} project={ed.project} embedded ondirty={value => policyDirty = value} />
               </section>
             {/key}
           {:else}
             <p class="hint">Create the agent first to set its Allow, Ask, and Deny policy here.</p>
           {/if}
        </div>
        <div class="agent-editor-actions">
          {#if ed.saved && ed.initial === JSON.stringify(a) && !aPending.length}
            <p class="hint" role="status">{ed.created ? 'Agent created.' : 'Definition saved.'}{policyDirty ? ' The policy still has unsaved changes.' : ''}</p>
          {:else if !viewOnly}<p class="hint">The definition contains the prompts, model, and tool allowlist. Saving it does not save the tool policy.</p>{/if}
          {#if saveError}<p class="note bad" role="alert">Definition save was not confirmed: {saveError}</p>{/if}
          {#if formProblem && (a.name || ed.name)}<p class="hint" class:bad-t={a.name && !ed.name && /Use letters/.test(formProblem)}>Not ready: {formProblem}</p>{/if}
          {#if viewOnly}
            <p class="hint" data-agent-view-only>Read-only. {#if formNeed === 'sign-in'}<RoleNeed need="sign-in" role={editRole(ed.scope)} what="saving changes to this agent" />{:else}<RoleNeed need={formNeed} what="saving this agent" />{/if}</p>
            <div class="cluster"><button type="button" class="btn" onclick={dismiss}>Close</button></div>
          {:else}
            <div class="cluster"><button form="agent-definition" class="btn primary" disabled={ui.busy || !!formProblem || nameClash || projClash || !!formNeed}>{ed.name ? 'Save changes to definition' : 'Create agent'}</button>{#if formNeed === 'sign-in'}<RoleNeed need="sign-in" role="operator" what="creating this agent" />{:else}<RoleNeed need={formNeed} what="saving this agent" />{/if}<button type="button" class="btn" disabled={ui.busy} onclick={dismiss}>Cancel</button></div>
          {/if}

        </div>
      </div>
    </Dialog>
  {/if}
</div>

<style>
  .newer { margin-block-end: var(--gap-section); }
</style>
