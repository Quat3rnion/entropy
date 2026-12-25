<script>
  import {spendLabel} from '../lib/spending.js';
  let {row, badge = false} = $props();
  const label = $derived(spendLabel(row?.spend));
</script>
{#if label}<span class="xs num faint wrap-any spend" data-spend title="Recorded spend in USD: model calls, provider image and search">{label}</span>{/if}
{#if badge && (row?.paused || row?.warning)}
  <span class="badge wrap" data-tone={row.paused ? 'bad' : 'warn'} data-spend-badge title={row.paused ?? 'Check the spending limit or unpriced calls'}><span class="shape" aria-hidden="true"></span>{row.paused ? 'Spending paused' : 'Spending warning'}</span>
{/if}
