<script>
  import {registerDraft} from '../lib/unsaved.js';
  import {takeFailure} from '../lib/inlineFailure.js';
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc, put} from '../lib/api.js';
  import {polledRead} from '../lib/poll.js';
  import {providerOptions, modelOptions} from '../lib/routing.js';
  import {ui, need, submit, refreshBoard, projectLabel} from '../lib/store.svelte.js';

  const path = '/settings/session-naming';
  const admin = $derived(need('PUT', path));
  let saved = $state(), enabled = $state(false), provider = $state(''), model = $state('');
  let providers = $state(null), providerError = $state(''), loadError = $state(''), saveError = $state('');
  const choices = $derived(providerOptions(providers));
  const models = $derived(modelOptions(providers, provider));
  const valid = $derived(models.some(m => m.value === model));
  const changed = $derived(edited && (!enabled || valid));
  let saving = $state(false);
  const locked = $derived(ui.busy || saving || !!admin);

  // The saved model that the unsaved choice was made from. No board poll reads this setting, so the panel reads it again.
  let base = $state();
  const same = (a, b) => a?.provider_id === b?.provider_id && a?.model === b?.model;
  const edited = $derived(enabled !== !!saved || (enabled && !same({provider_id: provider, model}, saved)));
  const conflict = $derived(edited && !same(base, saved) ? saved ? nameOf(saved) : 'automatic names off' : '');
  const nameOf = row => `${choices.find(p => p.value === row.provider_id)?.label ?? row.provider_id} / ${row.model}`;
  $effect(() => { if (!edited) base = saved; });
  function show(row) { base = row; enabled = !!row; provider = row?.provider_id ?? ''; model = row?.model ?? ''; }

  let writes = 0;
  const load = polledRead(async () => {
    const write = writes;
    try {
      const result = await api(path);
      if (result?.model !== null && !(result?.model?.provider_id && result.model.model)) throw new Error('Missing naming settings.');
      if (write !== writes) return; // A read from before a save has the old value.
      const clean = saved === undefined || !edited;
      saved = result.model; loadError = '';
      if (clean || !edited) show(saved);
    } catch (e) {
      if (saved !== undefined) return; // Keep the form when a later read fails.
      loadError = e.status === 404 ? 'This controller does not support automatic session names.' : `Naming settings unavailable: ${e.message}`;
    }
  });
  async function loadProviders() {
    providerError = '';
    try {
      providers = (await api('/providers')).filter(p => p.enabled);
    } catch (e) { providerError = e.message; }
  }
  onMount(() => {
    load(); loadProviders();
    const timer = setInterval(() => { if (!document.hidden && !saving) load.tick(); }, 5000);
    return () => clearInterval(timer);
  });
  onMount(() => registerDraft({scope: 'view', label: 'session naming', dirty: () => saved !== undefined && !admin && edited, discard: () => show(saved)}));
  onMount(() => registerDraft({scope: 'view', label: 'project naming preference', dirty: () => typeof current === 'boolean' && allow !== current, discard: () => { allow = current === true; }}));

  async function saveModel() {
    if (locked || !changed) return;
    saveError = '';
    const target = enabled ? {provider_id: provider, model} : null, shown = saved;
    saving = true;
    try {
      // A model that another operator saved since the last read is shown first; the next press replaces it.
      await load();
      if (!same(shown, saved) || !edited) return;
      writes++;
      const ok = await submit(() => put(path, {model: target}), 'Naming model saved.');
      if (ok) { saved = target; show(target); }
      else saveError = takeFailure();
    } finally { saving = false; }
  }

  const projectPath = $derived(`/projects/${enc(ui.project)}/settings`);
  const projectRole = $derived(need('PATCH', projectPath));
  const current = $derived(ui.settings?.session_naming_enabled);
  let allow = $state(false), projectError = $state('');
  $effect(() => { ui.project; allow = current === true; projectError = ''; });
  async function saveProject() {
    if (ui.busy || projectRole || typeof current !== 'boolean' || allow === current) return;
    const url = projectPath;
    projectError = '';
    const ok = await submit(async () => {
      await api(url, {method: 'PATCH', body: JSON.stringify({session_naming_enabled: allow})});
      await refreshBoard();
    }, 'Project naming preference saved.', projectLabel(ui.project));
    if (!ok && url === projectPath) projectError = takeFailure();
  }
</script>

<section class="panel" aria-labelledby="naming-heading">
  <header><h2 id="naming-heading">Automatic session names</h2><span class="badge plain">Controller</span></header>
  <div class="body">
    {#if loadError}
      <p class="note warn" role="status">{loadError}</p>
      <button class="btn small" onclick={load}>Retry</button>
    {:else if saved === undefined}
      <p class="hint" role="status">Loading naming settings…</p>
    {:else}
      <div class="form">
        <p class="small wrap-any" role="status">Naming model: <b>{saved ? nameOf(saved) : 'Off by default'}</b></p>
        <label class="check"><input type="checkbox" bind:checked={enabled} aria-describedby={saveError ? "naming-save-error" : undefined} disabled={locked}> Name new chats and sessions automatically</label>
        <p class="hint">A small model receives a short, redacted excerpt of the first user message. It receives no attachments or tool output. Your chat model, session goals and existing names stay unchanged.</p>
        {#if enabled}
          <div class="split">
            <Combo label="Naming provider" bind:value={provider} options={choices} disabled={locked} loading={!providers && !providerError} error={providerError}
              placeholder="Search providers" empty="No enabled providers. Enable one in Providers." onchange={() => model = ''} />
            <Combo label="Naming model" bind:value={model} options={models} disabled={locked || !provider} loading={!providers && !providerError}
              placeholder="Search models" empty={provider ? 'No models available. Refresh the model list in Providers.' : 'Choose a provider first.'} />
          </div>
          {#if providerError}<button class="btn small" onclick={loadProviders}>Retry providers</button>
          {:else if providers && model && !valid}<p class="note warn" role="status">The saved model is unavailable. Choose another model or turn off automatic names.</p>{/if}
        {/if}
        <SettingsDraftStatus {conflict} />
        <div class="cluster">
          <button class="btn primary" disabled={locked || !changed} onclick={saveModel}>Save naming model</button>
          <SettingsDraftStatus dirty={edited && !admin} disabled={locked} discard={() => { show(saved); saveError = ''; }} />
          <RoleNeed need={admin} what="changing the naming model" />
        </div>
        {#if saveError}<p class="note bad" role="alert" id="naming-save-error">{saveError}</p>{/if}
      </div>
    {/if}
  </div>
</section>

<section class="panel" aria-labelledby="naming-project">
  <header><h2 id="naming-project">Project preference</h2>
    {#if ui.project && typeof current === 'boolean'}<span class="badge plain">{current ? 'Use controller setting' : 'Off for this project'}</span>{/if}
  </header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to change its preference.</p>
    {:else if typeof current !== 'boolean'}<p class="hint" role="status">This controller did not report a naming preference for this project.</p>
    {:else}
      <div class="form">
        <label class="check"><input type="checkbox" bind:checked={allow} aria-describedby={projectError ? "naming-project-error" : undefined} disabled={ui.busy || !!projectRole}> Use automatic names in this project</label>
        <p class="hint wrap-any">Clear this option to keep messages from <b>{projectLabel(ui.project)}</b> out of the naming model, even if an admin enables it later.</p>
        <div class="cluster">
          <button class="btn" disabled={ui.busy || !!projectRole || allow === current} onclick={saveProject}>Save project preference</button>
          <RoleNeed need={projectRole} what="changing the project preference" />
        </div>
        {#if projectError}<p class="note bad" role="alert" id="naming-project-error">{projectError}</p>{/if}
      </div>
    {/if}
  </div>
</section>
