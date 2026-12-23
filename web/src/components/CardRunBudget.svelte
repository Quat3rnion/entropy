<script>
  import {onMount} from 'svelte';
  import SettingsActions from './SettingsActions.svelte';
  import {api, enc, put} from '../lib/api.js';
  import {ui, need, submit} from '../lib/store.svelte.js';
  import {overridePayload} from '../lib/git.js';
  import {modeChoice, modeValue} from '../lib/planMode.js';

  let {card} = $props();
  const path = $derived(`/cards/${enc(card.id)}/execution`);
  const role = $derived(need('PUT', path));
  let row = $state(null), loadError = $state(''), mode = $state('inherit');
  let saving = $state(false), saved = $state(false), error = $state('');
  const supported = $derived(row?.unlimited_run_budget === null || typeof row?.unlimited_run_budget === 'boolean');
  const dirty = $derived(supported && modeValue(mode) !== row.unlimited_run_budget);

  function reset() { mode = modeChoice(row?.unlimited_run_budget); saved = false; error = ''; }
  // Inspector keys this component by card ID. Board polls replace card objects, not this draft.
  onMount(async () => {
    try { row = await api(path); reset(); }
    catch (e) { loadError = e.message; }
  });

  async function save() {
    if (ui.busy || role || !dirty) return;
    saving = true; error = '';
    saved = await submit(async () => {
      const payload = overridePayload(row, {worktree: row.worktree, base: row.base_branch});
      payload.unlimited_run_budget = modeValue(mode);
      const result = await put(path, payload);
      if (result?.unlimited_run_budget !== payload.unlimited_run_budget || !Number.isInteger(result.revision) || result.revision <= row.revision) {
        throw new Error('The controller did not confirm the card run budget. Reopen the card to check the settings.');
      }
      row = result;
    }, 'Card run budget saved.', card.title);
    saving = false;
    if (!saved) error = ui.failure;
  }
</script>

<form class="form" aria-label="Card run budget" onsubmit={event => { event.preventDefault(); save(); }}>
  <h3 id="card-budget-heading">Card run budget</h3>
  {#if loadError}<p class="note bad" role="alert">Could not read the card run budget: {loadError}</p>
  {:else if !row}<p class="hint" role="status">Loading the card run budget…</p>
  {:else if !supported}<p class="hint" role="status">This controller does not report support for unlimited card runs.</p>
  {:else}
    <select aria-labelledby="card-budget-heading" aria-describedby="card-budget-help" bind:value={mode} disabled={ui.busy || !!role} onchange={() => { saved = false; error = ''; }}>
      <option value="inherit">Inherit project</option>
      <option value="on">Unlimited</option>
      <option value="off">Use saved limits</option>
    </select>
    <p class="hint" id="card-budget-help">Unlimited runs have no turn, time or run cost limit. The failed-attempt breaker and separate spending limits still apply.</p>
    <SettingsActions scope="card" label="Save card run budget" {dirty} {saving} {saved} {error} {reset} {role} what="changing the card run budget" />
  {/if}
</form>
