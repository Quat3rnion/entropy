<script>
  // Resource guard: a note when a run of this card waits in a resource queue. It reads GET /api/resources (the live snapshot) while the card
  // runs, every 5 seconds while the tab is visible. A controller without the route (404) or a failed read shows nothing here; the Control Center
  // panel says why.
  import {onMount} from 'svelte';
  import {ui} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {snapshotOf, waitsOfCard, queueText, slotNoun} from '../lib/resources.js';
  let {card} = $props();
  let waits = $state([]), gone = false;
  async function load() {
    if (gone || document.visibilityState !== 'visible') return;
    try { waits = waitsOfCard(snapshotOf(await api('/resources', {cache: 'no-store'})), card.id); }
    catch (e) { waits = []; if (e?.status === 404) gone = true; }
  }
  onMount(() => { load(); const t = setInterval(load, 5000); return () => clearInterval(t); });
  function openPanel() { ui.view = 'settings'; ui.cc = 'resources'; }
</script>

{#each waits as w (w.id)}
  <p class="note warn" role="status" data-card-resource-wait={w.resource}>
    A run of this card waits for {w.exclusive ? 'the quiet host' : `a ${slotNoun(w.resource)}`}{queueText(w) ? ` (${queueText(w)})` : ''}. It continues when a slot is free.
    <button type="button" class="btn small ghost" onclick={openPanel}>Open Resource guard</button>
  </p>
{/each}
