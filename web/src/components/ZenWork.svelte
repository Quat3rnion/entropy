<script>
  // One collapsed run of work in Zen mode (M7.29): thinking blocks and tool calls between two answers. Collapsed by default; expanded it
  // renders the same rows as without Zen (children), in order, so Raw and every detail stay one step away.
  import {workLabel, workText} from '../lib/zen.js';
  let {stats, children} = $props();
  const uid = 'zw-' + Math.random().toString(36).slice(2, 8);
  let open = $state(false);
  const l = $derived(workLabel(stats));
</script>

<div class="zen-work" data-zen-work data-live={stats?.streaming ? 'true' : 'false'} data-tone={stats?.errors ? 'bad' : undefined} data-open={open ? 'true' : 'false'}>
  <button type="button" class="zen-t" aria-expanded={open} aria-controls={uid} aria-label="{workText(stats)}. {open ? 'Hide' : 'Show'} the steps" onclick={() => (open = !open)}>
    <span class="think-chev" aria-hidden="true"></span>{#if stats?.streaming}<span class="spin zen-spin" aria-hidden="true"></span>{/if}
    <span data-zen-label><span class="zen-h">{l.head}</span>{#each l.facts as f (f)}<span class="zen-f">{` · ${f}`}</span>{/each}{#if l.error}<span class="zen-e" data-zen-errors>{` · ${l.error}`}</span>{/if}</span>
  </button>
  <div class="zen-b" id={uid} hidden={!open}>{#if open}{@render children?.()}{/if}</div>
</div>
