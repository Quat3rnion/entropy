<script>
  import {onMount} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  // Concurrency cap of one provider: GET /api/concurrency (read once by ProvidersView) and PUT /api/concurrency/:provider_id {max}.
  // The provider id comes from the loaded provider record; nothing here is typed by hand.
  import InfoNote from './InfoNote.svelte';
  import {ui, need, submit} from '../lib/store.svelte.js';
  import {needText} from '../lib/auth.js';
  import {put, enc} from '../lib/api.js';
  import ErrorDetails from './ErrorDetails.svelte';
  import {plainError} from '../lib/management.js';
  import {capOf, capProblem, capPayload, capText, capSummary, counterText, lowCap} from '../lib/concurrency.js';
  let {provider, caps = null, capsErr = '', capsLoading = false, onreload} = $props();
  const capPath = $derived(`/concurrency/${enc(provider.id)}`);
  const roleNeed = $derived(need('PUT', capPath));
  const uid = Math.random().toString(36).slice(2, 7);
  const row = $derived(capOf(caps, provider.id));
  const absent = $derived(/\(404\)/.test(capsErr));
  let value = $state(''), err = $state(''), forKey = '';
  $effect(() => { const k = provider.id + '|' + capText(row); if (k !== forKey) { forKey = k; value = capText(row); err = ''; } });
  const problem = $derived(capProblem(value));
  const dirty = $derived(value.trim() !== capText(row));
  onMount(() => registerDraft({scope: 'view', get label() { return `cap of ${provider.name}`; }, dirty: () => caps !== null && dirty, discard: () => { value = capText(row); }}));
  async function write(body, msg) {
    if (roleNeed || ui.busy) return;
    err = '';
    const ok = await submit(async () => { const r = await put(capPath, body); await onreload?.(); return r; }, msg, provider.name);
    if (!ok) err = ui.failure;
  }
  const save = () => { if (!problem && dirty) write(capPayload(value), capPayload(value).max === null ? `The cap of ${provider.name} was removed.` : `Cap of ${provider.name} set to ${capPayload(value).max}.`); };
  const clear = () => write({max: null}, `The cap of ${provider.name} was removed.`);
</script>

<fieldset class="field caps conc" data-conc={provider.id}>
  <legend>Concurrency <InfoNote topic="the concurrency cap" data-conc-about>The cap bounds the chat and scheduled-prompt requests that the controller sends to this provider at the same time. Automatic card runs do not check the cap. At the cap, chat fails fast with "Model busy", and a scheduled prompt is queued; the sweep, once a minute, runs queued work when a slot is free. 0 pauses chat and scheduled prompts for this provider. An empty field means no limit.</InfoNote></legend>
  {#if capsErr && absent}<div class="note warn slim" role="status" data-conc-absent><p>This controller does not offer concurrency caps.</p><ErrorDetails detail={plainError(capsErr).detail} /></div>
  {:else if capsErr}{@const pe = plainError(capsErr)}<div class="note bad" role="alert" data-conc-read-error><p>Could not read the concurrency caps. {pe.text}</p><div class="cluster"><button type="button" class="btn small" disabled={capsLoading} onclick={() => onreload?.()}>Retry</button><ErrorDetails detail={pe.detail} /></div></div>
  {:else if caps === null}<p class="hint xs" aria-live="polite">Reading the cap...</p>
  {:else}{@const paused = row?.max === 0}{@const low = !!row && !paused && lowCap(String(row.max))}
    {#if paused}
      <p class="note warn slim" role="note" id="cs-{uid}" data-conc-summary data-conc-warn data-conc-state="paused"><b>Paused (cap 0):</b> the controller refuses every inference request to this provider.</p>
    {:else if low}
      <p class="note warn slim" role="note" data-conc-warn data-conc-state="low"><b>A low cap makes chat answer "Model busy"</b> while other chat or scheduled requests to this provider run.</p>
      <p class="xs" id="cs-{uid}" data-conc-summary>{capSummary(row)}</p>
    {:else}
      <p class="xs" id="cs-{uid}" data-conc-summary>{capSummary(row)}</p>
    {/if}
    <details class="disclosure" data-conc-disclosure>
      <summary>{row ? (paused ? 'Paused — change the cap' : `Change the cap (currently ${row.max})`) : 'Set a cap (currently no limit)'}</summary>
      <form class="conc-form" onsubmit={e => { e.preventDefault(); save(); }}>
        <label class="field conc-field" for="cc-{uid}"><span>Maximum concurrent requests</span>
          <input id="cc-{uid}" type="text" inputmode="numeric" autocomplete="off" placeholder="No limit" bind:value disabled={ui.busy}
            aria-invalid={problem ? 'true' : undefined} aria-describedby="cs-{uid}{problem ? ` ce-${uid}` : ''}{roleNeed ? ` ca-${uid}` : ''}" data-conc-input></label>
        <button type="submit" class="btn small" disabled={ui.busy || !dirty || !!problem || !!roleNeed} data-conc-save>Save cap</button>
        <button type="button" class="btn small" disabled={ui.busy || !row || !!roleNeed} onclick={clear} data-conc-clear>Clear cap</button>
      </form>
      {#if roleNeed}
        <p class="note info slim wrap-any" role="status" id="ca-{uid}">{#if roleNeed === 'unknown'}{needText(roleNeed)} Changing your role will not fix this. Reload the panel. If the message remains, ask your administrator to check that the panel and controller use matching versions.{:else}{needText(roleNeed)}. Your role is {ui.auth.principal?.role}. Ask an owner for access.{/if}</p>
      {/if}
      {#if problem}<p class="hint err xs" id="ce-{uid}" data-conc-problem>{problem}</p>{:else if dirty}<p class="faint xs">Unsaved changes</p>{/if}
      {#if row}
        <div class="cluster conc-live" data-conc-live><span class="xs" aria-live="polite" data-conc-counters>Now: {counterText(row)}</span>
          <button type="button" class="btn small" disabled={capsLoading} onclick={() => onreload?.()} aria-label="Refresh the request counters of {provider.name}" data-conc-refresh>{capsLoading ? 'Refreshing...' : 'Refresh'}</button></div>
      {/if}
    </details>
  {/if}
  {#if err}<p class="note bad" role="alert" data-conc-error>{err}</p>{/if}
</fieldset>
