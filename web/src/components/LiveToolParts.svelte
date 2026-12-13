<script>
  import {SvelteSet} from 'svelte/reactivity';
  import {toolRuns} from '../lib/zen.js';
  import ToolGroup from './ToolGroup.svelte';

  let {owner, renderPart} = $props();
  // The stream replaces snapshots. Keep an inspected row at its original index,
  // outside automatic groups, so the browser keeps focus and native disclosures.
  const inspected = new SvelteSet();
  const groups = $derived(toolRuns(owner?.parts, (p, i) => p.kind === 'tool' && !inspected.has(i) && p));
</script>

{#each groups as g (g.key)}
  {#if g.work}
    <ToolGroup count={g.items.length}>{#each g.items as x (x.index)}{@render renderPart?.(owner, x.item, x.index)}{/each}</ToolGroup>
  {:else}
    {@render renderPart?.(owner, g.item, g.index, () => inspected.add(g.index))}
  {/if}
{/each}
