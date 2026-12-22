<script>
  import {registerDraft} from '../lib/unsaved.js';
  import {onMount, untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc, put} from '../lib/api.js';
  import {goTo, need, submit, ui} from '../lib/store.svelte.js';
  import {DEFAULT_ENVIRONMENT, environmentOptions} from '../lib/environments.js';

  let {project, card, rows: projectRows} = $props();
  // The inspector re-renders on every board poll and hands this component a new card object; a
  // parent re-render also invalidates any effect that read a prop, even an unchanged string. An
  // effect that read these directly restarted (and blanked the panel) on every poll. Mirror the two
  // identifiers that matter, compared by value, so only a real change restarts the load.
  let scope = $state({project: '', cardId: null});
  $effect(() => {
    const next = {project: typeof project === 'string' ? project : '', cardId: card?.id ?? null};
    if (next.project !== scope.project || next.cardId !== scope.cardId) scope = next;
  });
  const cardId = $derived(scope.cardId);
  const path = $derived(cardId !== null ? `/cards/${enc(cardId)}/environment` : `/projects/${enc(scope.project)}/environment`);
  const role = $derived(need('PUT', path));
  const disabled = $derived(ui.busy || !!role);
  let row = $state(), rows = $state([]), choice = $state(DEFAULT_ENVIRONMENT);
  let readError = $state(''), missing = $state(false), writeError = $state(''), loading = $state(true);
  let read = 0;
  onMount(() => registerDraft({get scope() { return cardId !== null ? 'card' : 'view'; }, label: 'environment selection', dirty: () => !!row && !role && choice !== (row.environment_id ?? DEFAULT_ENVIRONMENT), discard: () => { choice = row.environment_id ?? DEFAULT_ENVIRONMENT; }}));
  const options = $derived(environmentOptions(cardId !== null ? rows : projectRows ?? [], cardId !== null ? 'Project default' : 'Bubblewrap (default)'));

  async function load(endpoint, projectId, isCard, background = false) {
    const token = ++read;
    if (!background) { loading = true; row = undefined; writeError = ''; }
    try {
      const [record, list] = await Promise.all([
        api(endpoint), isCard ? api(`/projects/${enc(projectId)}/environments`) : [],
      ]);
      if (token !== read) return;
      if (!background || record.environment_id !== row?.environment_id) choice = record.environment_id ?? DEFAULT_ENVIRONMENT;
      row = record; rows = list; readError = ''; missing = false;
    } catch (error) {
      if (token !== read) return;
      readError = error.message; missing = error.status === 404;
    } finally { if (token === read) loading = false; }
  }

  $effect(() => {
    const {project: projectId, cardId: cid} = scope;
    const isCard = cid !== null;
    const endpoint = isCard ? `/cards/${enc(cid)}/environment` : `/projects/${enc(projectId)}/environment`;
    if (!projectId) return;
    untrack(() => load(endpoint, projectId, isCard));
    const timer = isCard && setInterval(() => load(endpoint, projectId, true, true), 5000);
    return () => { ++read; if (timer) clearInterval(timer); };
  });

  async function save() {
    const endpoint = path, environment_id = choice === DEFAULT_ENVIRONMENT ? null : choice;
    writeError = '';
    const ok = await submit(async () => {
      const result = await put(endpoint, {environment_id});
      if (endpoint === path) row = result;
    }, 'Environment selection saved.', card?.title ?? project);
    if (!ok && endpoint === path) writeError = ui.failure;
  }
</script>

<div class="stack tight" data-environment-selection>
  {#if loading}<p class="hint" role="status">Loading environment selection...</p>
  {:else if missing}<p class="note warn" role="status">This controller does not offer environment selection.</p>
  {:else if readError}
    <p class="note bad" role="alert">{readError}</p>
    <div><button class="btn small" onclick={() => load(path, project, !!card)}>Retry</button></div>
  {:else if row}
    {#if card}
      <p class="hint">Last run environment:
        {#if row.last_run?.backend === 'docker'}<strong>{row.last_run.name}</strong> <code title={row.last_run.revision}>{row.last_run.revision?.slice(0, 12)}</code>
        {:else if row.last_run?.backend === 'default'}Default sandbox
        {:else}Not recorded{/if}
      </p>
      {#if !row.environment_id && row.project_environment_id}
        <p class="hint">Project default: {rows.find(item => item.id === row.project_environment_id)?.name ?? 'Saved environment unavailable'}</p>
      {/if}
      {#if !rows.length}<p class="hint">This project has no Docker environments. <button type="button" class="btn ghost small" onclick={() => goTo('settings:environments')}>Open Environments</button></p>{/if}
    {/if}
    <Combo label={card ? 'Card environment' : 'Project environment'} bind:value={choice} {options}
      placeholder="Search environments" {disabled} fallback="Saved environment unavailable" />
    <div class="cluster">
      <button type="button" class="btn" disabled={disabled || choice === (row.environment_id ?? DEFAULT_ENVIRONMENT)} onclick={save}>Save {card ? 'card' : 'project'} environment</button>
      <RoleNeed need={role} what="changing the execution environment" />
    </div>
    {#if writeError}<p class="note bad" role="alert" data-row-error>{writeError}</p>{/if}
  {/if}
</div>
