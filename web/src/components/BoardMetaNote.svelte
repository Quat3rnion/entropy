<script>
  // 3.01: says when owner and attempt counts are not known, and how many cards the owner filter hides only because of that.
  import {ui, refreshBoard} from '../lib/store.svelte.js';
  import {ownerUnknown} from '../lib/format.js';
  let {cards = []} = $props();
  const state = $derived(ui.metaState?.state ?? 'idle');
  const hidden = $derived(ownerUnknown(cards, ui.filters, ui.meta));
  const plural = n => `${n} ${n === 1 ? 'card' : 'cards'}`;
  // The owner select can sit in a collapsed filter panel; then focus goes to the Filters toggle.
  const clearOwner = () => {
    ui.filters.owner = 'all';
    const select = document.getElementById('owner-filter');
    (select?.checkVisibility?.() ? select : document.getElementById('filter-toggle') ?? select)?.focus();
  };
</script>

{#if state === 'unavailable'}
  <p class="note warn slim" role="alert" data-board-meta="unavailable">
    <b>Owner and attempt counts are unavailable.</b> {ui.metaState.error}
    {#if hidden}The owner filter cannot match {plural(hidden)} until the read succeeds.{/if}
    <button class="btn small" onclick={refreshBoard}>Retry</button>
    {#if hidden}<button class="btn small ghost" onclick={clearOwner}>Clear owner filter</button>{/if}
  </p>
{:else if hidden}
  <p class="note info slim" role="status" data-board-meta={state}>
    {state === 'ready' ? `${plural(hidden)} have no owner data yet and are not shown by the owner filter. The next refresh reads them.` : `Reading owners. The owner filter shows ${plural(hidden)} when the read finishes.`}
  </p>
{/if}
