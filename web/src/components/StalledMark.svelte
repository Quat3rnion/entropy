<script>
  // Stalled marker (M7.25): a card that GET /api/projects/:id/stalled lists: a stalled running card, or a stopped card with an open attempt. The controller decides; this only shows its reason
  // and the last time a worker was seen. `plain` drops the popup for places inside a button (a kanban card), where a title carries the text.
  import InfoNote from './InfoNote.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {stallOf, relTime, clock} from '../lib/format.js';
  let {id, plain = false} = $props();
  const row = $derived(stallOf(id, ui.stalled));
  const text = $derived(row ? `${row.reason.replace(/\.$/, '')}.${row.last_seen ? ` Last seen ${relTime(row.last_seen, ui.now)} (${clock(row.last_seen)}).` : ''}` : '');
  const name = $derived(row?.stopped ? 'release needed' : 'stalled');
</script>

{#if row}
  <span class="stall" data-stalled={id}>
    <span class="badge" data-tone="warn" title={plain ? `${row.stopped ? 'Release needed' : 'Stalled'}: ${text}` : undefined}><span class="shape" aria-hidden="true"></span>{name}</span>
    {#if !plain && row.stopped}<InfoNote topic="why this card needs a release" data-stall-note>This card stopped, but the controller cannot prove that its worker ended: {text} The card cannot run again until you release its attempt from the card inspector. The card keeps its status.</InfoNote>
    {:else if !plain}<InfoNote topic="why this card is stalled" data-stall-note>The controller lists this running card as stalled: {text} Nothing works on it, and it still takes a capacity slot. Release it from the card inspector to put it back to ready; the controller never releases it by itself.</InfoNote>{/if}
  </span>
{/if}
