<script>
  import {fmtUSD} from '../lib/stats.js';
  let {value} = $props();
</script>

{#if Number.isFinite(value)}
  <span class="block xs muted">Subscription API-equivalent estimate<span class="block"><b>{fmtUSD(value)}</b> (not charged)</span></span>
{/if}
