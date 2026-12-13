<script>
  import {tick} from 'svelte';
  import {ui} from '../lib/store.svelte.js';
  import {redactText} from '../lib/format.js';
  import StatusMark from './StatusMark.svelte';

  let {card, events, onopen} = $props();
  const outcomes = {
    'auto_triage.claimed': 'No result recorded',
    'auto_triage.single': 'One Todo',
    'auto_triage.split': 'Split into Todo cards',
    'auto_triage.child': 'Created from a split',
    'auto_triage.clarification': 'Clarification needed',
    'auto_triage.failed': 'Planning failed',
    'auto_triage.stale': 'Result not applied',
  };
  const result = $derived(events?.findLast(e => e.card_id === card.id && Object.hasOwn(outcomes, e.kind)));
  const split = $derived(result?.kind === 'auto_triage.split');
  const child = $derived(result?.kind === 'auto_triage.child');
  const waitingForIntegration = $derived.by(() => {
    if (!child || typeof result.detail !== 'string' || !result.detail.trim() || !['todo', 'ready'].includes(card.status)) return false;
    const receipt = events.findLast(e => e.card_id === card.id && e.seq > result.seq &&
      (e.kind === 'auto_dispatch.integration_waiting' || e.kind === 'auto_dispatch.integration_ready'));
    if (receipt?.kind !== 'auto_dispatch.integration_waiting') return false;
    try {
      const detail = JSON.parse(receipt.detail);
      return detail?.status === 'waiting_on_integration' && typeof detail.reason === 'string' && !!detail.reason.trim();
    } catch { return false; }
  });
  const trackerNote = $derived(split && events.findLast(e => e.card_id === card.id && e.kind === 'auto_triage.tracker_needs_input' && e.seq > result.seq));
  function display(text) {
    const safe = redactText(text);
    return safe.length > 768 ? safe.slice(0, 768) + '…' : safe;
  }
  const ids = $derived.by(() => {
    if (child) return result.detail?.trim() ? [result.detail] : [];
    if (!split) return [];
    try {
      const ids = JSON.parse(result.detail)?.card_ids;
      return Array.isArray(ids) && ids.every(id => typeof id === 'string' && id.trim()) ? ids : [];
    } catch { return []; }
  });
  // 2.08: an outcome that asks for manual specification links to the Specify form, but only when the controller allows Specify now.
  const MANUAL = new Set(['auto_triage.claimed', 'auto_triage.failed', 'auto_triage.clarification', 'auto_triage.stale']);
  const canSpecify = $derived(!!result && MANUAL.has(result.kind) && !!card.allowed_actions?.includes('specify'));
  async function specify() {
    ui.tab = 'workflow';
    if (ui.tab !== 'workflow') return; // the operator kept an unsaved draft on this card
    for (let i = 0; i < 10; i++) {
      await tick();
      const field = document.querySelector('#insp-panel section[aria-label="Specify"] textarea');
      if (field) { field.focus(); field.scrollIntoView({block: 'center'}); return; }
      await new Promise(resolve => requestAnimationFrame(resolve));
    }
    document.getElementById('insp-panel')?.focus();
  }
  function linked(id) {
    if (!card.project_id || card.project_id !== ui.project) return null;
    return ui.cardList?.find(c => c.id === id && c.project_id === card.project_id);
  }
</script>

{#if result || !events}
  <section class="note stack tight" aria-label="Automatic triage">
    <h3>Automatic triage</h3>
    {#if !result}
      <p class="hint err">Card events unavailable.</p>
    {:else}
      <p><b>{outcomes[result.kind]}</b></p>
      {#if waitingForIntegration}
        <div class="note warn" role="status"><strong>Waiting for prerequisite integration</strong>
          <p>Integrate the exact verified prerequisite commit into this card’s selected local base. Keep the files changed by that commit intact. A squashed copy is not sufficient.</p>
        </div>
      {/if}
      {#if split || child}
        <p>{split ? 'Cards tracked by this source:' : 'Source card:'}</p>
      {:else if result.detail}
        <p class="pre-wrap">{display(result.detail)}</p>
      {/if}
    {/if}
    {#if canSpecify}
      <div class="cluster"><button type="button" class="btn small primary" onclick={specify} data-triage-specify>Specify this card</button>
        <span class="hint xs">Opens the Specify form in Workflow.</span></div>
    {/if}
    {#if trackerNote}<p class="hint">Recorded tracker notice:</p><p class="pre-wrap">{display(trackerNote.detail)}</p>{/if}
    {#if (split || child) && !ids.length}
      <p class="hint">Card references unavailable in the recorded result.</p>
    {:else if ids.length && ui.cardsError}
      <p class="hint err">Could not load project cards.</p>
    {:else if ids.length && !ui.cardList}
      <p class="hint">Loading project cards...</p>
    {:else if ids.length}
      <ol class="plain stack tight">
        {#each ids as id}
          {@const target = linked(id)}
          <li class="between">
            {#if target}
              <button class="link wrap-any" onclick={() => onopen(target.id)}>{display(target.title || id)}</button>
              <StatusMark status={target.status} />
            {:else}
              <span><code>{display(id)}</code> is not in the loaded project cards.</span>
            {/if}
          </li>
        {/each}
      </ol>
    {/if}
  </section>
{/if}
