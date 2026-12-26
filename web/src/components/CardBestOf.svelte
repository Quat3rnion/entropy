<script>
  import {tick} from 'svelte';
  import {api, enc, post} from '../lib/api.js';
  import {need, refreshBoard, refreshDetail, submit, ui} from '../lib/store.svelte.js';
  import {attemptChoices, attemptCost, bindingOptions, newBatchId, sharedBudget} from '../lib/best-of.js';
  import {candidateChecks, gitWayOut, sharedTreeHint} from '../lib/checks.js';
  import {redactText} from '../lib/format.js';
  import Combo from './Combo.svelte';
  import Dialog from './Dialog.svelte';
  import GitDiff from './GitDiff.svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';

  let {card, onactive = undefined} = $props();
  const base = $derived(`/cards/${enc(card.id)}/best-of`);
  const required = $derived(need('POST', base));
  const canStart = $derived(['ready','todo'].includes(card.status) && (!card.plan || card.plan.state === 'approved'));
  let group = $state(null), loaded = $state(false), unavailable = $state(false), readError = $state('');
  let dialog = $state(''), writeError = $state(''), pick = $state(null), batchId = $state('');
  let confirmButton = $state();
  let choices = $state([]), options = $state(null), optionError = $state(''), requestId = '';
  let readNumber = 0, optionNumber = 0;
  const statusLabel = status => ({
    active:'In progress', awaiting_pick:'Choose a verified attempt', selected:'Selection saved', failed:'No verified attempt',
    queued:'Queued', running:'Running', verified:'Verified', unknown:'Unknown', spending_paused:'Paused at spending limit',
    archived:'Archived', selected_attempt:'Selected',
  }[status] ?? status);
  const active = $derived(['active','awaiting_pick'].includes(group?.batches?.[0]?.state ?? group?.state));
  const history = $derived((group?.batches ?? []).map((b, i, all) => ({
    value:b.id, label:`Batch ${all.length - i}: ${statusLabel(b.state)}`,
  })));
  const agents = $derived((options?.agents ?? []).map(a => ({value:a.name, label:a.name, sub:a.model})));
  const bindings = $derived(bindingOptions(options?.providers, options?.routes, card.project_id));
  $effect(() => { onactive?.(active); return () => onactive?.(false); });

  async function load(path = base, batch = batchId) {
    const n = ++readNumber;
    try {
      const result = await api(batch ? `${path}?batch=${enc(batch)}` : path);
      if (n !== readNumber || path !== base) return;
      group = result; readError = ''; unavailable = false;
    } catch (e) {
      if (n !== readNumber || path !== base) return;
      unavailable = e.status === 404; readError = unavailable ? '' : e.message;
    } finally {
      if (n === readNumber && path === base) loaded = true;
    }
  }
  $effect(() => { const path = base, batch = batchId; ui.loadedAt; void load(path, batch); });

  function count(n) {
    choices = Array.from({length:n}, (_, i) => choices[i] ?? {agent:'', binding:''});
  }
  async function startDialog() {
    dialog = 'start'; writeError = ''; count(2); requestId = newBatchId(); options = null; optionError = '';
    const n = ++optionNumber, path = base, project = enc(card.project_id), id = enc(card.id);
    try {
      const [agents, providers, routes, spend] = await Promise.all([
        api(`/projects/${project}/agents`), api('/providers'), api('/model-routes'), api(`/cards/${id}/spending`),
      ]);
      if (path === base && n === optionNumber) options = {agents, providers, routes, spend};
    } catch (e) {
      if (path === base && n === optionNumber) optionError = e.message;
    }
  }
  function close() { dialog = ''; writeError = ''; pick = null; batchId = ''; ++optionNumber; }
  async function write(path, payload, message, apply) {
    writeError = '';
    return submit(async () => {
      try {
        const result = await post(path, payload);
        ++readNumber;
        apply(result);
      } catch (e) {
        writeError = e.message;
        throw e;
      }
    }, message, card.title);
  }
  async function start() {
    const payload = {request_id:requestId, attempts:attemptChoices(choices, agents, bindings)};
    if (await write(base, payload, 'Best-of attempts queued.', result => { group = result; dialog = 'compare'; })) {
      await Promise.all([refreshBoard(), refreshDetail()]);
    }
  }
  async function choose(attempt, number) {
    const ready = await write(`${base}/pick`, {attempt_id:attempt.id}, 'Confirm the selected attempt.', result => {
      pick = {id:attempt.id, number, token:result.confirmation};
    });
    if (ready) {
      await tick();
      confirmButton?.focus();
    }
  }
  async function confirm() {
    if (await write(`${base}/pick`, {attempt_id:pick.id, confirmation:pick.token}, 'Best-of attempt moved to review.', result => {
      group = result; close();
    })) {
      await Promise.all([refreshBoard(), refreshDetail(), load()]);
    }
  }
</script>

{#if !loaded}
  <p class="hint">Loading best-of attempts.</p>
{:else if unavailable}
  <p class="note warn" role="status">Best-of is not available on this controller.</p>
{:else if readError}
  <div class="note bad" role="alert">Best-of could not be read. {readError} <button type="button" class="btn small" onclick={() => load()}>Retry</button></div>
{:else if canStart || group}
  <div class="cluster" data-best-of>
    {#if canStart && !active && ui.settings?.git_base === false}
      <p class="hint" data-best-of-nogit>Best-of needs a Git repository with a commit: {gitWayOut(ui.settings)}, or run the card normally.</p>
    {:else if canStart && !active}
      <button type="button" class="btn small" disabled={!!required || ui.busy} onclick={startDialog}>Start best-of</button>
      <RoleNeed need={required} what="Start best-of" />
    {/if}
    {#if group}
      <button type="button" class="btn small" onclick={() => {dialog = 'compare'; void load();}}>Compare attempts ({group.attempts.length})</button>
      <span class="badge" data-tone={group.state === 'awaiting_pick' || group.pause_reason ? 'warn' : 'info'}>{group.pause_reason ? 'Spending paused' : statusLabel(group.state)}</span>
    {/if}
    <InfoNote topic="best-of attempts">Run several independent attempts on this card. Only the attempt you confirm can enter review and publication.</InfoNote>
  </div>
{/if}

{#if dialog === 'start'}
  <Dialog title="Start best-of" onclose={close} variant="best-of">
    <div class="field">
      <span id="best-of-count">Attempts</span>
      <div class="seg" role="group" aria-labelledby="best-of-count">
        {#each [2, 3, 4] as n (n)}<button type="button" aria-pressed={choices.length === n} onclick={() => count(n)}>{n}</button>{/each}
      </div>
    </div>
    {#if optionError}<div class="note bad" role="alert">{optionError} <button type="button" class="btn small" onclick={startDialog}>Retry</button></div>
    {:else if !options}<p class="hint">Loading agent profiles, models, routes, and spending limits.</p>
    {:else}
      {#if sharedBudget(options.spend)}<p class="note info">{sharedBudget(options.spend)}</p>{/if}
      <div class="best-of-grid">
        {#each choices as row, i (i)}
          <fieldset class="item-card"><legend>Attempt {i + 1}</legend>
            <Combo label={`Agent profile for attempt ${i + 1}`} bind:value={row.agent} options={agents} placeholder="Default agent" empty="No agent profiles. The default agent applies." clearable />
            <Combo label={`Model or route for attempt ${i + 1}`} bind:value={row.binding} options={bindings} placeholder="Default model or route" empty="No models or routes in the catalog. The default route applies, if configured." clearable />
          </fieldset>
        {/each}
      </div>
    {/if}
    {#if writeError}<p class="note bad" role="alert" data-row-error>{writeError}</p>{/if}
    {#snippet foot()}
      <button type="button" class="btn primary" disabled={!options || !!required || ui.busy} onclick={start}>Start {choices.length} attempts</button>
      <button type="button" class="btn" onclick={close}>Cancel</button>
    {/snippet}
  </Dialog>
{:else if dialog === 'compare' && group}
  <Dialog title="Compare attempts" onclose={close} variant="best-of">
    {#if pick}
      <p class="note warn">Attempt {pick.number} will become the card’s candidate. The other attempts will be archived and cannot be published.</p>
    {:else}
      {#if history.length > 1}
        <Combo label="Best-of batch" value={group.id} onchange={value => batchId = value} options={history} placeholder="Search batches" />
      {/if}
      {#if group.pause_reason}<p class="note warn">{group.pause_reason} Use the card’s Spending limit controls to resume queued work.</p>{/if}
      {#if readError}<div class="note bad" role="alert">{readError} <button type="button" class="btn small" onclick={() => load()}>Retry</button></div>{/if}
      <div class="best-of-grid" aria-label="Best-of attempts">
        {#each group.attempts as a, i (a.id)}
          <article class="item-card stack tight" aria-label={`Attempt ${i + 1}`} data-best-of-attempt={a.status}>
            <div class="between"><h3>Attempt {i + 1}</h3><span class="badge">{statusLabel(a.status === 'selected' ? 'selected_attempt' : a.status)}</span></div>
            <dl class="kv small-kv">
              <dt>Agent profile</dt><dd class="wrap-any">{a.choice?.agent || 'Default'}</dd>
              <dt>Model</dt><dd class="wrap-any">{a.models_used?.join(', ') || a.model || 'Unknown'}</dd>
              <dt>Cost</dt><dd>{attemptCost(a.spend)}</dd>
              <dt>Duration</dt><dd>{a.duration_ms == null ? 'Not recorded' : `${(a.duration_ms / 1000).toFixed(1)} s`}</dd>
            </dl>
            <p class="hint">{candidateChecks(a.checks).map(c => `${c.label}: ${c.state}.`).join(' ')}</p>
            {#if sharedTreeHint(a.checks)}<p class="hint" data-shared-tree-hint>{sharedTreeHint(a.checks)}</p>{/if}
            {#if a.error}<p class="note warn wrap-any">{redactText(a.error)}</p>{/if}
            {#if a.patch != null}<GitDiff patch={a.patch} truncated={a.truncated} />
            {:else}<p class="hint">No diff recorded.</p>{/if}
            {#if group.state === 'awaiting_pick' && a.status === 'verified'}
              <div class="cluster">
                <button type="button" class="btn small" disabled={!!required || ui.busy} onclick={() => choose(a, i + 1)}>Pick attempt {i + 1}</button>
                <RoleNeed need={required} what="Pick an attempt" />
              </div>
            {/if}
          </article>
        {/each}
      </div>
    {/if}
    {#if writeError}<p class="note bad" role="alert" data-row-error>{writeError}</p>{/if}
    {#snippet foot()}
      {#if pick}
        <button type="button" class="btn primary" bind:this={confirmButton} disabled={!!required || ui.busy} onclick={confirm}>Confirm attempt {pick.number}</button>
        <button type="button" class="btn" onclick={() => {pick = null; writeError = '';}}>Back to comparison</button>
      {:else}
        <button type="button" class="btn small" onclick={() => load()}>Refresh attempts</button>
      {/if}
    {/snippet}
  </Dialog>
{/if}
