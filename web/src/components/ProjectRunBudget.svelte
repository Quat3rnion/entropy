<script>
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, submit, refreshBoard, projectLabel} from '../lib/store.svelte.js';

  const settings = $derived(ui.settings);
  const path = $derived(`/projects/${enc(ui.project)}/settings`);
  const role = $derived(need('PATCH', path));
  const reported = $derived(settings && Number.isInteger(settings.max_turns));
  let turns = $state(), minutes = $state(), cost = $state(), error = $state('');
  // Copy the saved values only when they change, like RepoMapSettings. A poll
  // replaces ui.settings with an equal object and must not drop unsaved edits.
  const savedTurns = $derived(settings?.max_turns), savedMinutes = $derived(settings?.max_minutes ?? undefined), savedCost = $derived(settings?.max_cost_usd ?? undefined);
  $effect(() => { ui.project; savedTurns; savedMinutes; savedCost; turns = savedTurns; minutes = savedMinutes; cost = savedCost; error = ''; });
  // Blank means "not used". The controller also treats 0 as "not used".
  const blank = v => v === undefined || v === null || v === '';
  const badTurns = $derived(!Number.isInteger(turns) || turns < 1 || turns > 10000);
  const badMinutes = $derived(!blank(minutes) && (!Number.isInteger(minutes) || minutes < 0 || minutes > 10080));
  const badCost = $derived(!blank(cost) && (!Number.isFinite(cost) || cost < 0 || cost > 1000000));
  const next = $derived({max_turns: turns, max_minutes: blank(minutes) || minutes === 0 ? null : minutes, max_cost_usd: blank(cost) || cost === 0 ? null : cost});
  const unchanged = $derived(next.max_turns === settings?.max_turns && next.max_minutes === (settings?.max_minutes ?? null) && next.max_cost_usd === (settings?.max_cost_usd ?? null));

  async function save() {
    error = '';
    const body = next;
    const ok = await submit(async () => {
      await api(path, {method: 'PATCH', body: JSON.stringify(body)});
      await refreshBoard();
    }, 'Run budget saved.', projectLabel(ui.project));
    if (!ok) error = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="run-budget-settings">
  <header><div class="cluster"><h2 id="run-budget-settings">Run budget</h2><InfoNote topic="the run budget">A card run stops when it reaches the first limit you set. Model turns default to 200. Leave minutes or cost blank to not use them. A time limit also stops a long tool call or model wait. A cost limit uses the recorded spend of the run; a model without a price stops the run, because its cost is unknown. The budget applies to card runs, their subagents, recipe steps and scheduled prompts. Chat has no limit. The spending limits are a separate control.</InfoNote></div></header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to set its run budget.</p>
    {:else if ui.settings === null && !ui.boardErrors.some(e => e.startsWith('settings:'))}<p class="hint" role="status">Loading project settings…</p>
    {:else if !reported}<p class="note warn" role="status">The controller did not report a run budget for this project.</p>
    {:else}
      <form class="inline-form" onsubmit={event => { event.preventDefault(); save(); }}>
        <label class="field"><span>Model turns</span><input type="number" min="1" max="10000" step="1" bind:value={turns} disabled={ui.busy || !!role}></label>
        <label class="field"><span>Minutes</span><input type="number" min="0" max="10080" step="1" placeholder="Not used" bind:value={minutes} disabled={ui.busy || !!role}></label>
        <label class="field"><span>Cost (USD)</span><input type="number" min="0" max="1000000" step="0.01" placeholder="Not used" bind:value={cost} disabled={ui.busy || !!role}></label>
        <div class="cluster"><button class="btn" disabled={ui.busy || !!role || badTurns || badMinutes || badCost || unchanged}>Save run budget</button><RoleNeed need={role} what="changing the run budget" /></div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert" data-row-error>{error}</p>{/if}
  </div>
</section>
