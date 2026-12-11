<script>
  import InfoNote from './InfoNote.svelte';
  import SettingsActions from './SettingsActions.svelte';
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
  let saving = $state(false), saved = $state(false);
  function reset() { turns = savedTurns; minutes = savedMinutes; cost = savedCost; error = ''; saved = false; }
  $effect(() => { ui.project; reset(); });
  // Blank means "not used". The controller also treats 0 as "not used".
  const blank = v => v === undefined || v === null || v === '';
  const badTurns = $derived(!Number.isInteger(turns) || turns < 1 || turns > 10000);
  const badMinutes = $derived(!blank(minutes) && (!Number.isInteger(minutes) || minutes < 0 || minutes > 10080));
  const badCost = $derived(!blank(cost) && (!Number.isFinite(cost) || cost < 0 || cost > 1000000 || Number(cost.toFixed(2)) !== cost));
  const next = $derived({max_turns: turns, max_minutes: blank(minutes) || minutes === 0 ? null : minutes, max_cost_usd: blank(cost) || cost === 0 ? null : cost});
  const unchanged = $derived(next.max_turns === settings?.max_turns && next.max_minutes === (settings?.max_minutes ?? null) && next.max_cost_usd === (settings?.max_cost_usd ?? null));

  async function save() {
    if (role || ui.busy || badTurns || badMinutes || badCost || unchanged) return;
    saving = true; error = '';
    const body = next, project = ui.project;
    const ok = await submit(async () => {
      await api(path, {method: 'PATCH', body: JSON.stringify(body)});
      await refreshBoard();
    }, 'Run budget saved.', projectLabel(ui.project));
    saving = false;
    if (project !== ui.project) return;
    saved = ok;
    if (!ok) error = ui.failure;
  }
</script>

<section class="panel cc-fields" aria-labelledby="run-budget-settings">
  <header><div class="cluster"><h2 id="run-budget-settings" tabindex="-1">Run budget</h2><InfoNote topic="the run budget">A card run stops when it reaches the first limit you set. Model turns default to 200. Leave minutes or cost blank to not use them. A time limit also stops a long tool call or model wait. A cost limit uses the recorded spend of the run; a model without a price stops the run, because its cost is unknown. The budget applies to card runs, their subagents, recipe steps and scheduled prompts. Chat has no limit. The spending limits are a separate control.</InfoNote></div></header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to set its run budget.</p>
    {:else if ui.settings === null && !ui.boardErrors.some(e => e.startsWith('settings:'))}<p class="hint" role="status">Loading project settings…</p>
    {:else if !reported}<p class="note warn" role="status">The controller did not report a run budget for this project.</p>
    {:else}
      <form class="form" oninput={() => { saved = false; error = ''; }} onsubmit={event => { event.preventDefault(); save(); }}>
        <p class="hint">The first limit reached stops the run. Leave minutes or cost blank to omit that limit.</p>
        <div class="split">
          <label class="field"><span>Model turns</span><input type="number" min="1" max="10000" step="1" bind:value={turns} aria-invalid={badTurns} aria-describedby={badTurns ? 'turn-error' : undefined} disabled={ui.busy || !!role}>
            {#if badTurns}<span class="err small" id="turn-error">Enter a whole number from 1 to 10,000.</span>{/if}</label>
          <label class="field"><span>Minutes</span><input type="number" min="0" max="10080" step="1" placeholder="Not used" bind:value={minutes} aria-invalid={badMinutes} aria-describedby={badMinutes ? 'minutes-error' : undefined} disabled={ui.busy || !!role}>
            {#if badMinutes}<span class="err small" id="minutes-error">Enter a whole number from 0 to 10,080.</span>{/if}</label>
          <label class="field"><span>Cost (USD)</span><input type="number" min="0" max="1000000" step="0.01" placeholder="Not used" bind:value={cost} aria-invalid={badCost} aria-describedby={badCost ? 'cost-error' : undefined} disabled={ui.busy || !!role}>
            {#if badCost}<span class="err small" id="cost-error">Enter $0 to $1,000,000 with up to two decimal places.</span>{/if}</label>
        </div>
        <SettingsActions label="Save run budget" dirty={!unchanged} invalid={badTurns || badMinutes || badCost}
          {saving} {saved} {error} {reset} {role} what="changing the run budget" />
      </form>
    {/if}
  </div>
</section>
