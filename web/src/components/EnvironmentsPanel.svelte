<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {onMount, untrack} from 'svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import EnvironmentSelection from './EnvironmentSelection.svelte';
  import NoProject from './NoProject.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc, post, put} from '../lib/api.js';
  import {relTime} from '../lib/format.js';
  import {goTo, need, submit, isBusy, ui} from '../lib/store.svelte.js';
  import {ENVIRONMENT_CACHES, environmentForm, environmentNormal, environmentPayload, environmentProblem} from '../lib/environments.js';

  const path = $derived(`/projects/${enc(ui.project)}/environments`);
  const role = $derived(need('POST', path));
  // 1.06: a rebuild holds its environment's key and a save holds the form's key. A rebuild that runs for minutes does not
  // block the board, other environments or the polls; a second press on the same environment starts nothing.
  const envKey = (project, id) => `env:${project}:${id || 'new'}`;
  const disabled = $derived(!!role);
  const problem = $derived(environmentProblem(form));
  let rows = $state(null), refs = $state([]), edit = $state(null), form = $state(environmentForm());
  let error = $state(''), refError = $state(''), missing = $state(false), writeError = $state(''), conflict = $state.raw(null);
  let read = 0, touched = $state(false);
  let original = '';
  const environmentDraft = {scope: 'view', label: 'environment', dirty: () => edit !== null && JSON.stringify(form) !== original, discard: () => { edit = null; writeError = ''; }};
  onMount(() => registerDraft(environmentDraft));
  // CC-15: show the image size in decimal units, as Docker does (1 MB = 1,000,000 bytes).
  const UNITS = ['byte', 'kilobyte', 'megabyte', 'gigabyte', 'terabyte'];
  function imageSize(n) {
    let v = Number(n), i = 0;
    while (v >= 1000 && i < UNITS.length - 1) { v /= 1000; i++; }
    return new Intl.NumberFormat(undefined, {style: 'unit', unit: UNITS[i], unitDisplay: 'short', maximumFractionDigits: i ? 1 : 0}).format(v);
  }
  const editing = $derived(edit ? rows?.find(row => row.id === edit) : null);
  const formBusy = $derived(edit !== null && isBusy(envKey(ui.project, edit)));

  async function load(endpoint) {
    const token = ++read;
    const [list, secrets] = await Promise.allSettled([api(endpoint), api(`${endpoint}/secret-refs`)]);
    if (token !== read) return;
    if (list.status === 'fulfilled') { rows = list.value; error = ''; missing = false; }
    else { error = list.reason.message; missing = list.reason.status === 404; }
    if (secrets.status === 'fulfilled') { refs = secrets.value; refError = ''; }
    else { refs = []; refError = secrets.reason.message; }
  }
  $effect(() => {
    const endpoint = path, project = ui.project;
    rows = null; error = ''; refError = ''; missing = false; edit = null; writeError = '';
    if (project) untrack(() => load(endpoint));
    return () => { ++read; };
  });

  function open(row) {
    if (!allowDiscard(environmentDraft)) return;
    edit = row?.id ?? '';
    form = environmentForm(row); original = JSON.stringify(form);
    writeError = ''; conflict = null; touched = false;
    setTimeout(() => document.getElementById('env-form-h')?.focus(), 0);
  }
  const ENV_LABELS = {name: 'Name', source: 'Source', base: 'Base', setup: 'Setup', caches: 'Caches', variables: 'Variables', secrets: 'Secret references'};
  const envText = ({field, value}) => (field === 'variables' ? value.map(v => `${v.name}=${v.value}`).join('\n') : field === 'secrets' ? value.map(v => `${v.name} from ${v.ref}`).join('\n') : undefined);
  // The save sends the whole environment without a version, so it is compared with the stored one first.
  async function putEnvironment(collection, id, value) {
    try {
      await saveOver({what: 'environment', form: environmentForm($state.snapshot(value)), original: JSON.parse(original), joined: [['source', 'base']], normal: environmentNormal, write: () => put(`${collection}/${enc(id)}`, value),
        read: async () => { const row = (await api(collection)).find(r => r.id === id); return row ? {form: environmentForm(row)} : null; }});
    } catch (e) {
      if (e.newer && collection === path && edit === id) { form = e.newer.form; original = JSON.stringify(e.newer.original); conflict = conflictRows(e.newer.changes, ENV_LABELS, envText); }
      throw e;
    }
  }
  const useNewer = () => { if (allowDiscard({...environmentDraft, discard: () => {}})) { form = JSON.parse(original); conflict = null; } };
  async function save(event) {
    event.preventDefault();
    const collection = path, id = edit, value = environmentPayload(form), key = envKey(ui.project, id);
    if (problem || disabled || isBusy(key)) return;
    writeError = '';
    let failure = 'This environment already has an action in progress. Wait for it to finish.';
    const ok = await submit(async () => {
      failure = '';
      try {
        if (id) await putEnvironment(collection, id, value);
        else await post(collection, value);
      } catch (e) { failure = e.conflict ? '' : e.message; throw e; }
      if (collection === path && edit === id) { edit = null; await load(collection); }
    }, id ? 'Environment updated.' : 'Environment created.', value.name, {key, label: `Saving environment ${value.name}`});
    if (!ok && collection === path) writeError = failure;
  }
  async function rebuild(row) {
    const collection = path, key = envKey(ui.project, row.id);
    if (isBusy(key)) return;
    writeError = '';
    let failure = 'This environment already has an action in progress. Wait for it to finish.';
    const ok = await submit(async () => {
      failure = '';
      try { return await post(`${collection}/${enc(row.id)}/rebuild`, {}, 920000); }
      catch (e) { failure = e.message; throw e; }
    }, 'Environment rebuilt.', row.name, {key, label: `Rebuilding ${row.name}`});
    if (collection !== path) return;
    if (!ok) writeError = failure;
    await load(collection);
  }
</script>

{#if !ui.project}
  <NoProject text="Open a project to manage its environments." />
{:else}
  <section class="panel" aria-labelledby="environments-h" data-environments>
    <header><h2 id="environments-h">Environments</h2>{#if rows}<button type="button" class="btn small" onclick={() => load(path)}>Refresh</button>{/if}</header>
    <div class="body stack">
      <p class="hint">A Docker environment runs setup once per revision. Card runs and checks use the same image. Bubblewrap stays the default.</p>
      {#if missing}<p class="note warn" role="status">This controller does not offer project environments.</p>
      {:else if error}
        <p class="note bad" role="alert">{error}</p>
        <div><button class="btn small" onclick={() => load(path)}>Retry</button></div>
      {:else if !rows}<p class="hint" role="status">Loading environments...</p>
      {:else}
        {#if !rows.length}<p class="hint">This project has no Docker environments.</p>{/if}
        {#each rows as row (row.id)}
          {@const rowBusy = isBusy(envKey(ui.project, row.id))}
          <div class="item-card stack tight">
            <div class="between"><strong>{row.name}</strong><span class="badge">{row.build?.state ?? 'Not built'}</span></div>
            <dl class="kv">
              <dt>Source</dt><dd><code>{row.image ?? row.dockerfile}</code></dd>
              <dt>Last used</dt><dd>{row.last_used ? relTime(row.last_used) : 'Never'}</dd>
              <dt>Image size</dt><dd data-image-size title={row.build?.size == null ? undefined : `${row.build.size.toLocaleString()} bytes`}>{row.build?.size == null ? 'Not available' : imageSize(row.build.size)}</dd>
            </dl>
            {#if row.build}
              <details><summary>Setup log</summary>
                <p class="hint">Revision <code title={row.build.revision}>{row.build.revision?.slice(0, 12)}</code></p>
                {#if row.build.log}<pre class="environment-log">{row.build.log}</pre>
                {:else}<p class="hint">Setup did not produce any output.</p>{/if}
              </details>
            {/if}
            <div class="cluster">
              <button class="btn small" disabled={disabled || rowBusy} onclick={() => open(row)}>Edit {row.name}</button>
              <ConfirmButton label={row.build ? 'Rebuild' : 'Build now'} confirmLabel="Run setup" onconfirm={() => rebuild(row)} small disabled={disabled || rowBusy} />
            </div>
          </div>
        {/each}
        {#if edit === null}<div class="cluster"><button class="btn" disabled={disabled} onclick={() => open()}>Create environment</button><RoleNeed need={role} what="managing environments" /></div>{/if}
        {#if edit !== null}
          <form class="form item-card env-form" onsubmit={save} oninput={() => (touched = true)} aria-labelledby="env-form-h" data-env-form>
            <h3 id="env-form-h" tabindex="-1">{edit ? `Edit ${editing?.name ?? 'environment'}` : 'Create environment'}</h3>
            <label class="field"><span>Environment name</span><input bind:value={form.name} maxlength="100" {disabled} /></label>
            <label class="field"><span>Base source</span>
              <select bind:value={form.source} {disabled}><option value="image">Base image</option><option value="dockerfile">Repository Dockerfile</option></select>
            </label>
            <label class="field"><span>{form.source === 'image' ? 'Image reference' : 'Dockerfile path'}</span><input bind:value={form.base} {disabled} /></label>
            {#if form.source === 'dockerfile'}<p class="hint">Docker builds use tracked files and need project network permission.</p>{/if}
            <label class="field"><span>Setup script</span><textarea rows="5" bind:value={form.setup} {disabled}></textarea></label>
            <p class="hint">Put files to keep in <code>$ENTROPY_ENV_HOME</code>. Setup cannot write to the checkout and does not get stored secrets.</p>
            <fieldset class="field"><legend>Dependency caches</legend>
              <div class="cluster">
                {#each ENVIRONMENT_CACHES as [key, label] (key)}
                  <label class="check"><input type="checkbox" value={key} bind:group={form.caches} {disabled} /> {label}</label>
                {/each}
              </div>
            </fieldset>
            <fieldset class="field"><legend>Environment variables</legend>
              <p class="hint">These values are not secret. Do not enter credentials here.</p>
              {#each form.variables as _, i}
                <div class="environment-field">
                  <label class="field"><span>Variable {i + 1} name</span><input bind:value={form.variables[i].name} {disabled} /></label>
                  <label class="field"><span>Variable {i + 1} value</span><input bind:value={form.variables[i].value} {disabled} /></label>
                  <button type="button" class="btn small" {disabled} onclick={() => form.variables.splice(i, 1)}>Remove variable {i + 1}</button>
                </div>
              {/each}
              <div><button type="button" class="btn small" {disabled} onclick={() => form.variables.push({name:'', value:''})}>Add variable</button></div>
            </fieldset>
            <fieldset class="field"><legend>Stored secret references</legend>
              <p class="note warn">Commands and checks can read the selected secrets. Only grant secrets to code and agents you trust.</p>
              {#if refError}
                <p class="note bad" role="alert">{refError}</p><div><button type="button" class="btn small" onclick={() => load(path)}>Retry</button></div>
              {:else if !refs.length}
                <p class="hint">No stored secrets. Ask for a secret in <button type="button" class="btn ghost small" onclick={() => goTo('chat') || (ui.view = 'chat')}>Chat</button> first.</p>
              {/if}
              {#each form.secrets as _, i}
                <div class="environment-field">
                  <label class="field"><span>Secret {i + 1} variable</span><input bind:value={form.secrets[i].name} {disabled} /></label>
                  <Combo label={`Stored secret ${i + 1}`} bind:value={form.secrets[i].ref} options={refs.map(value => ({value, label:value}))} {disabled} fallback="Stored secret not available" />
                  <button type="button" class="btn small" {disabled} onclick={() => form.secrets.splice(i, 1)}>Remove secret {i + 1}</button>
                </div>
              {/each}
              <div><button type="button" class="btn small" disabled={disabled || !refs.length} onclick={() => form.secrets.push({name:'', ref:''})}>Add secret reference</button></div>
            </fieldset>
            {#if problem}<p class="hint" class:bad-t={touched} data-problem>{touched ? problem : `Not ready: ${problem}`}</p>{/if}
            {#if conflict}{#key conflict}<EditConflict what="environment" save="Save environment" rows={conflict} disabled={formBusy} onuse={useNewer} />{/key}{/if}
            <div class="cluster">
              <button class="btn primary" disabled={disabled || formBusy || !!problem}>{formBusy ? 'Saving...' : 'Save environment'}</button>
              <button type="button" class="btn" disabled={formBusy} onclick={() => { if (allowDiscard(environmentDraft)) { edit = null; writeError = ''; } }}>Cancel</button>
            </div>
          </form>
        {/if}
      {/if}
      {#if writeError}<p class="note bad" role="alert" data-row-error>{writeError}</p>{/if}
    </div>
  </section>
  {#if rows}
    <section class="panel" aria-labelledby="project-environment-h">
      <header><h2 id="project-environment-h">Project default</h2></header>
      <div class="body">
        <EnvironmentSelection project={ui.project} {rows} />
      </div>
    </section>
  {/if}
{/if}

<style>
  .env-form h3:focus { outline: none; }
  .env-form h3:focus-visible { outline: 2px solid var(--focus); outline-offset: 2px; }
</style>
