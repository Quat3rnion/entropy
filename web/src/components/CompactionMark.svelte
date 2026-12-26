<script>
  // How often the runs of a card were compacted (board tile and list). Nothing shows for a card without a compaction, or while the count is not known.
  import {cardCompactionsOf} from '../lib/store.svelte.js';
  import {timesText} from '../lib/context.js';
  let {id} = $props();
  const total = $derived(cardCompactionsOf(id)?.total ?? 0);
</script>
{#if total}<span class="badge plain" data-compactions={total} title="The history was compacted {timesText(total)} in the runs of this card and their subagents">Compacted {total}×</span>{/if}
