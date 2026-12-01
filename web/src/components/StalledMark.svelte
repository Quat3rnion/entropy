<script>
  // Stalled marker (M7.25): a running card that GET /api/projects/:id/stalled lists. The controller decides; this only shows its reason
  // and the last time a worker was seen. `plain` drops the popup for places inside a button (a kanban card), where a title carries the text.
  import InfoNote from './InfoNote.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {stallOf, relTime, clock} from '../lib/format.js';
  let {id, plain = false} = $props();
  const row = $derived(stallOf(id, ui.stalled));
  const text = $derived(row ? `${row.reason}. Last seen ${relTime(row.last_seen, ui.now)} (${clock(row.last_seen)}).` : '');
</script>

{#if row}
  <span class="stall" data-stalled={id}>
    <span class="badge" data-tone="warn" title={plain ? `Stalled: ${text}` : undefined}><span class="shape" aria-hidden="true"></span>stalled</span>
    {#if !plain}<InfoNote topic="why this card is stalled" data-stall-note>The controller lists this running card as stalled: {text} Nothing works on it, and it still takes a capacity slot. Release it from the card inspector to put it back to ready; the controller never releases it by itself.</InfoNote>{/if}
  </span>
{/if}
