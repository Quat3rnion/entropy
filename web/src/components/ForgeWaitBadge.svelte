<script>
  import {safeHref} from '../lib/toolfmt.js';
  let {wait, reason = '', explain = false} = $props();
  const href = $derived(safeHref(wait?.url));
  const conditions = {checks: 'checks', merge: 'merge', either: 'checks or merge'};
</script>

{#if wait?.pr}
  {#snippet label()}
    Waiting on PR #{wait.pr}{#if wait.checks?.total} · {wait.checks.passed}/{wait.checks.total} checks{/if}
  {/snippet}
  {#if href}<a class="badge" data-tone="info" data-forge-wait href={href} target="_blank" rel="noopener noreferrer" onclick={event => event.stopPropagation()}>{@render label()}</a>
  {:else}<span class="badge" data-tone="info" data-forge-wait>{@render label()}</span>{/if}
  {#if explain && conditions[wait.for]}<span class="hint xs">Wait condition: {conditions[wait.for]}.</span>{/if}
{:else if explain && reason}
  <p class="note warn" data-forge-block-reason>{reason}</p>
{/if}
