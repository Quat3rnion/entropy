<script>
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, put, enc} from '../lib/api.js';
  import {ui, need, submit, refreshDetail, refreshBoard} from '../lib/store.svelte.js';
  import {profileOptions, profilesPath} from '../lib/profiles.js';

  let {card, locked = false} = $props();
  let rows = $state(null), error = $state(null), writeError = $state(''), choice = $state('');
  const endpoint = $derived(`/cards/${enc(card.id)}/profile`);
  const required = $derived(need('PUT', endpoint));
  const options = $derived(profileOptions(rows));
  const saved = $derived(rows?.find(row => row.id === card.owner_profile));
  const disabled = $derived(locked || !!required || !!card.parent_id || !!card.recipe || !!card.waiting_on_model ||
    !['draft', 'triage', 'todo', 'ready', 'blocked'].includes(card.status));
  $effect(() => { choice = card.owner_profile ?? ''; });
  async function load() {
    error = null;
    try { rows = (await api(profilesPath(card.project_id))).profiles; }
    catch (e) { error = e; }
  }
  async function save() {
    writeError = '';
    if (!await submit(async () => {
      await put(endpoint, {profile_id: choice});
      await Promise.all([refreshDetail(), refreshBoard()]);
    }, 'Owner profile saved.', card.title)) writeError = ui.failure;
  }
  onMount(load);
</script>
<div class="stack tight" data-card-profile>
  {#if error}
    <p class="note slim {error.status === 404 ? 'warn' : 'bad'}" role={error.status === 404 ? 'status' : 'alert'}>
      {error.status === 404 ? 'This controller does not have profiles.' : error.message}
      <button class="btn small" onclick={load}>Retry</button>
    </p>
  {:else}
    <div class="inline-form">
      <Combo label="Owner profile" bind:value={choice} {options} loading={rows === null} disabled={disabled || ui.busy}
        fallback={saved ? `${saved.name}${saved.archived ? ' (archived)' : ''}` : ''} empty="No active profiles in this project." placeholder="Search profiles" />
      {#if !disabled}<button class="btn" disabled={ui.busy || !options.some(row => row.value === choice) || choice === card.owner_profile} onclick={save}>Save owner profile</button>{/if}
      <RoleNeed need={required} what="change the owner profile" />
    </div>
  {/if}
  {#if writeError}<p class="note bad slim" role="alert" data-row-error>{writeError}</p>{/if}
</div>
