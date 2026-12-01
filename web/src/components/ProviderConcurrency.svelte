<script>
  // Concurrency cap of one provider: GET /api/concurrency (read once by ProvidersView) and PUT /api/concurrency/:provider_id {max}.
  // The provider id comes from the loaded provider record; nothing here is typed by hand.
  import {ui, submit} from '../lib/store.svelte.js';
  import {put, enc} from '../lib/api.js';
  import {capOf, capProblem, capPayload, capText, capSummary, counterText} from '../lib/concurrency.js';
  let {provider, caps = null, capsErr = '', capsLoading = false, onreload} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  const row = $derived(capOf(caps, provider.id));
  const absent = $derived(/\(404\)/.test(capsErr));
  let value = $state(''), err = $state(''), forKey = '';
  $effect(() => { const k = provider.id + '|' + capText(row); if (k !== forKey) { forKey = k; value = capText(row); err = ''; } });
  const problem = $derived(capProblem(value));
  const dirty = $derived(value.trim() !== capText(row));
  async function write(body, msg) {
    err = '';
    const ok = await submit(async () => { const r = await put(`/concurrency/${enc(provider.id)}`, body); await onreload?.(); return r; }, msg, provider.name);
    if (!ok) err = ui.failure;
  }
  const save = () => { if (!problem && dirty) write(capPayload(value), capPayload(value).max === null ? `The cap of ${provider.name} was removed.` : `Cap of ${provider.name} set to ${capPayload(value).max}.`); };
  const clear = () => write({max: null}, `The cap of ${provider.name} was removed.`);
</script>

<fieldset class="field caps conc" data-conc={provider.id}>
  <legend>Concurrency</legend>
  <p class="hint xs" data-conc-about>The cap bounds the inference requests the controller sends to this provider at the same time. At the cap, chat fails fast with "Model busy", and prompt schedules defer and retry on the next sweep. 0 pauses the provider. An empty field means no limit.</p>
  <p class="note warn slim" role="note" data-conc-warn><b>A very low cap can starve parallel agents.</b> Agents that run at the same time wait for a free slot, and chat answers "Model busy" until one finishes.</p>
  {#if capsErr && absent}<p class="note warn slim" role="status" data-conc-absent>This controller does not offer concurrency caps (GET /api/concurrency returned 404).</p>
  {:else if capsErr}<div class="note bad" role="alert" data-conc-read-error><p>The concurrency caps could not be read: {capsErr}</p><button type="button" class="btn small" disabled={capsLoading} onclick={() => onreload?.()}>Retry</button></div>
  {:else if caps === null}<p class="hint xs" aria-live="polite">Reading the cap...</p>
  {:else}
    <form class="conc-form" onsubmit={e => { e.preventDefault(); save(); }}>
      <label class="field conc-field" for="cc-{uid}"><span>Maximum concurrent requests</span>
        <input id="cc-{uid}" type="text" inputmode="numeric" autocomplete="off" placeholder="No limit" bind:value disabled={ui.busy}
          aria-invalid={problem ? 'true' : undefined} aria-describedby="cs-{uid}{problem ? ` ce-${uid}` : ''}" data-conc-input></label>
      <button type="submit" class="btn small" disabled={ui.busy || !dirty || !!problem} data-conc-save>Save cap</button>
      <button type="button" class="btn small" disabled={ui.busy || !row} onclick={clear} data-conc-clear>Clear cap</button>
    </form>
    {#if problem}<p class="hint err xs" id="ce-{uid}" data-conc-problem>{problem}</p>{:else if dirty}<p class="faint xs">Unsaved changes</p>{/if}
    <p class="xs" id="cs-{uid}" data-conc-summary>{capSummary(row)}</p>
    {#if row}
      <div class="cluster conc-live" data-conc-live><span class="xs" aria-live="polite" data-conc-counters>Now: {counterText(row)}</span>
        <button type="button" class="btn small" disabled={capsLoading} onclick={() => onreload?.()} aria-label="Refresh the request counters of {provider.name}" data-conc-refresh>{capsLoading ? 'Refreshing...' : 'Refresh'}</button></div>
    {/if}
  {/if}
  {#if err}<p class="note bad" role="alert" data-conc-error>{err}</p>{/if}
</fieldset>
