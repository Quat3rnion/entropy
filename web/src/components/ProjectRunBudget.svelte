<script>
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import SettingsActions from './SettingsActions.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, submit, refreshBoard, projectLabel} from '../lib/store.svelte.js';
  import {accept, conflictOf, rebase, track} from '../lib/settingsDraft.js';

  const settings = $derived(ui.settings);
  const path = $derived(`/projects/${enc(ui.project)}/settings`);
  const role = $derived(need('PATCH', path));
  const reported = $derived(settings && Number.isInteger(settings.max_turns));
  let error = $state('');
  // Each limit keeps its own edit across board polls (settingsDraft.js). null is a limit that is not used; undefined is not read yet.
  const savedTurns = $derived(settings?.max_turns), savedMinutes = $derived(settings ? settings.max_minutes ?? null : undefined), savedCost = $derived(settings ? settings.max_cost_usd ?? null : undefined);
  const savedUnlimited = $derived(settings?.unlimited_run_budget);
  const supported = $derived(typeof savedUnlimited === 'boolean');
  let saving = $state(false), saved = $state(false);
  let draft = $state({turns: track(undefined, ''), minutes: track(undefined, ''), cost: track(undefined, ''), unlimited: track(undefined, '')});
  const values = $derived({turns: savedTurns, minutes: savedMinutes, cost: savedCost, unlimited: savedUnlimited});
  const each = (fn, now = values) => { for (const key of Object.keys(draft)) draft[key] = fn(draft[key], now[key], ui.project); };
  $effect(() => {
    const now = values, project = ui.project;
    untrack(() => { if (draft.turns.project !== project) { error = ''; saved = false; } each(rebase, now); });
  });
  function reset() { each((_, value, project) => track(value, project)); error = ''; saved = false; }
  const turns = $derived(draft.turns.value), minutes = $derived(draft.minutes.value), cost = $derived(draft.cost.value), unlimited = $derived(draft.unlimited.value === true);
  const conflict = $derived([
    conflictOf(draft.turns, savedTurns) && `model turns ${savedTurns}`,
    conflictOf(draft.minutes, savedMinutes) && `minutes ${savedMinutes ?? 'not used'}`,
    conflictOf(draft.cost, savedCost) && `cost ${savedCost === null ? 'not used' : `$${savedCost}`}`,
    supported && conflictOf(draft.unlimited, savedUnlimited) && `unlimited card runs ${savedUnlimited ? 'on' : 'off'}`,
  ].filter(Boolean).join(', '));
  // Blank means "not used". The controller also treats 0 as "not used".
  const blank = v => v === undefined || v === null || v === '';
  const badTurns = $derived(!Number.isInteger(turns) || turns < 1 || turns > 10000);
  const badMinutes = $derived(!blank(minutes) && (!Number.isInteger(minutes) || minutes < 0 || minutes > 10080));
  const badCost = $derived(!blank(cost) && (!Number.isFinite(cost) || cost < 0 || cost > 1000000 || Number(cost.toFixed(2)) !== cost));
  const next = $derived({max_turns: turns, max_minutes: blank(minutes) || minutes === 0 ? null : minutes, max_cost_usd: blank(cost) || cost === 0 ? null : cost});
  // The controller keeps a limit that a save does not name, so only the changed limits are sent.
  const changedLimits = $derived(Object.fromEntries(Object.entries(next).filter(([key, value]) => value !== (settings?.[key] ?? null))));
  const limitsChanged = $derived(Object.keys(changedLimits).length > 0);
  const modeChanged = $derived(supported && unlimited !== savedUnlimited);
  const unchanged = $derived(!modeChanged && !limitsChanged);
  const locked = $derived(ui.busy || !!role || unlimited);

  async function save() {
    if (role || ui.busy || badTurns || badMinutes || badCost || unchanged) return;
    saving = true; error = '';
    const body = {...changedLimits}, project = ui.project;
    // 0 also means "not used", and the controller stores it as null.
    if (limitsChanged) { draft.minutes.value = next.max_minutes; draft.cost.value = next.max_cost_usd; }
    if (modeChanged) body.unlimited_run_budget = unlimited;
    const ok = await submit(async () => {
      const result = await api(path, {method: 'PATCH', body: JSON.stringify(body)});
      if (Object.entries(body).some(([key, value]) => result?.[key] !== value)) {
        throw new Error('The controller did not confirm the run budget. Check the project settings.');
      }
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
      <!-- A checkbox has its new value only at its change event. -->
      <form class="form" onchange={() => each(accept)} oninput={e => { if (e.target.type !== 'checkbox') each(accept); saved = false; error = ''; }} onsubmit={event => { event.preventDefault(); save(); }}>
        {#if supported}
          <label class="check"><input type="checkbox" bind:checked={draft.unlimited.value} disabled={ui.busy || !!role || badTurns || badMinutes || badCost} aria-describedby="project-unlimited-help"> Unlimited card runs</label>
          <p class="hint" id="project-unlimited-help">Unlimited runs have no turn, time or run cost limit. The failed-attempt breaker and separate spending limits still apply.</p>
        {:else}
          <p class="hint">This controller does not report support for unlimited card runs.</p>
        {/if}
        <p class="hint">{unlimited ? 'Clear the checkbox to use the limits below again.' : 'The first limit reached stops the run. Leave minutes or cost blank to omit that limit.'}</p>
        <div class="split">
          <label class="field"><span>Model turns</span><input type="number" min="1" max="10000" step="1" bind:value={draft.turns.value} aria-invalid={badTurns} aria-describedby={badTurns ? 'turn-error' : undefined} disabled={locked}>
            {#if badTurns}<span class="err small" id="turn-error">Enter a whole number from 1 to 10,000.</span>{/if}</label>
          <label class="field"><span>Minutes</span><input type="number" min="0" max="10080" step="1" placeholder="Not used" bind:value={draft.minutes.value} aria-invalid={badMinutes} aria-describedby={badMinutes ? 'minutes-error' : undefined} disabled={locked}>
            {#if badMinutes}<span class="err small" id="minutes-error">Enter a whole number from 0 to 10,080.</span>{/if}</label>
          <label class="field"><span>Cost (USD)</span><input type="number" min="0" max="1000000" step="0.01" placeholder="Not used" bind:value={draft.cost.value} aria-invalid={badCost} aria-describedby={badCost ? 'cost-error' : undefined} disabled={locked}>
            {#if badCost}<span class="err small" id="cost-error">Enter $0 to $1,000,000 with up to two decimal places.</span>{/if}</label>
        </div>
        <SettingsDraftStatus {conflict} />
        <SettingsActions label="Save run budget" dirty={!unchanged} invalid={badTurns || badMinutes || badCost}
          {saving} {saved} {error} {reset} {role} what="changing the run budget" />
      </form>
    {/if}
  </div>
</section>
