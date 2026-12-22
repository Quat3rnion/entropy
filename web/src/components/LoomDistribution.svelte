<script>
  import {distribution, position} from '../lib/loom.js';
  let {host} = $props();
  const plot = $derived(distribution(host));
  const x = value => `${position(value, plot.domain)}%`;
</script>

{#if plot.domain.length}
  <figure>
    <figcaption>Host latency (ns) · Dots show trials, bars show ranges, ticks show reported medians.</figcaption>
    {#each plot.rows as row}
      <div class:candidate={row.key === 'candidate'}>
        <strong>{row.key === 'baseline' ? 'Baseline' : 'Candidate'}</strong>
        <span>{row.samples.length ? `${row.samples.length} trials` : 'Trial samples unavailable'} · Median: {row.median ?? 'Unavailable'} ·
          {row.reported ? 'Reported range' : 'Trial span'}: {row.range.join('–') || 'Unavailable'}</span>
        <svg width="100%" height="32" aria-hidden="true">
          <line x1="0" x2="100%" y1="16" y2="16" stroke="var(--line)" />
          {#if row.range.length}
            <line x1={x(row.range[0])} x2={x(row.range[1])} y1="16" y2="16" stroke="currentColor" stroke-width="6" stroke-linecap="round" opacity=".45" />
          {/if}
          {#each row.samples as sample}
            <circle cx={x(sample)} cy="16" r="3" fill="currentColor" />
          {/each}
          {#if row.median !== null}
            <line x1={x(row.median)} x2={x(row.median)} y1="4" y2="28" stroke="var(--text)" stroke-width="2" />
          {/if}
        </svg>
      </div>
    {/each}
    <div class="axis" class:single={plot.domain[0] === plot.domain[1]}>
      {#each [...new Set(plot.domain)] as value}<span>{value} ns</span>{/each}
    </div>
  </figure>
{:else}
  <p class="hint">No host latency points available.</p>
{/if}

<style>
  figure { margin: 0; padding: var(--s-2) var(--s-3); background: var(--surface); border: 1px solid var(--line); border-radius: var(--r-md); font-size: var(--fs-xs); color: var(--text-2); font-variant-numeric: tabular-nums; }
  div { display: flex; flex-wrap: wrap; column-gap: var(--s-2); color: var(--info); margin-top: var(--s-1); }
  .candidate { color: var(--accent); }
  strong { color: var(--text); }
  span { color: var(--text-2); }
  svg { overflow: visible; }
  .axis { margin: 0; justify-content: space-between; }
  .single { justify-content: center; }
</style>
