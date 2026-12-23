<script>
  import {onMount, untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, put, enc} from '../lib/api.js';
  import {ui, need, submit, refreshDetail, refreshBoard} from '../lib/store.svelte.js';
  import {profileOptions, profilesPath} from '../lib/profiles.js';
  import {accept, conflictOf, isDirty, rebase, track} from '../lib/settingsDraft.js';

  let {card, locked = false} = $props();
  let rows = $state(null), error = $state(null), writeError = $state('');
  const endpoint = $derived(`/cards/${enc(card.id)}/profile`);
  const required = $derived(need('PUT', endpoint));
  const options = $derived(profileOptions(rows));
  const saved = $derived(rows?.find(row => row.id === card.owner_profile));
  const disabled = $derived(locked || !!required || !!card.parent_id || !!card.recipe || !!card.waiting_on_model ||
    !['draft', 'triage', 'todo', 'ready', 'blocked'].includes(card.status));
  // An unsaved choice survives board polls (settingsDraft.js). A locked field shows the saved profile.
  const cardId = $derived(card.id), savedId = $derived(card.owner_profile ?? '');
  let field = $state(track(undefined, ''));
  $effect(() => { const s = savedId, id = cardId; untrack(() => { field = rebase(field, s, id); }); });
  const choice = $derived(disabled ? savedId : field.value ?? savedId);
  const conflicted = $derived(!disabled && !!conflictOf(field, savedId));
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
<section class="stack tight" data-card-profile>
  {#if error}
    <p class="note slim {error.status === 404 ? 'warn' : 'bad'}" role={error.status === 404 ? 'status' : 'alert'}>
      {error.status === 404 ? 'This controller does not have profiles.' : error.message}
      <button class="btn small" onclick={load}>Retry</button>
    </p>
  {:else}
    <SettingsDraftStatus conflict={conflicted ? saved?.name ?? savedId : ''} />
    <div class="inline-form">
      <Combo label="Owner profile" bind:value={() => choice, value => (field = accept({...field, value}, savedId, cardId))} {options} loading={rows === null} disabled={disabled || ui.busy}
        fallback={saved ? `${saved.name}${saved.archived ? ' (archived)' : ''}` : ''} empty="No active profiles in this project." placeholder="Search profiles" />
      {#if !disabled}<button class="btn" disabled={ui.busy || !options.some(row => row.value === choice) || !isDirty(field, savedId)} onclick={save}>Save owner profile</button>{/if}
      <SettingsDraftStatus label="owner profile" scope="card" dirty={!disabled && isDirty(field, savedId)} disabled={ui.busy} discard={() => (field = track(savedId, cardId))} />
      <RoleNeed need={required} what="change the owner profile" />
    </div>
  {/if}
  {#if writeError}<p class="note bad slim" role="alert" data-row-error>{writeError}</p>{/if}
</section>
