<script>
  import {timeline} from '../lib/loom.js';
  let {samples} = $props();
  const counters = [
    ['utilization_pct', 'GPU %'], ['clock_mhz', 'Clock MHz'], ['power_w', 'Power W'],
    ['temp_c', 'Temp °C'], ['memory_bytes', 'Memory B'], ['bandwidth_gbs', 'Bandwidth GB/s']
  ];
  const tableId = $props.id();
  let choice = $state(''), cursor = $state(0), table = $state();
  const metric = $derived(counters.find(([key]) => key === choice)
    ?? counters.find(([key]) => samples.some(s => Number.isFinite(s[key]))) ?? counters[0]);
  const plot = $derived(timeline(samples, metric[0]));
  const index = $derived(Math.min(cursor, samples.length - 1));
  const current = $derived(samples[index]);
  const elapsed = $derived(Number.isFinite(current.time_ns) ? `${current.time_ns - plot.start} ns` : 'Unavailable');
  const summary = $derived(`Sample ${index + 1} of ${samples.length} · Elapsed: ${elapsed} · ${metric[1]}: ${current[metric[0]] ?? 'Unavailable'} · Source: ${current.kind ?? 'Unavailable'}`);

  function seek(event) {
    cursor = event.currentTarget.valueAsNumber - 1;
    const row = table.tBodies[0].rows[cursor];
    const box = table.parentElement;
    const top = row.getBoundingClientRect().top - box.getBoundingClientRect().top;
    if (top < table.tHead.offsetHeight || top + row.offsetHeight > box.clientHeight) {
      box.scrollTop += top - box.clientHeight / 2;
    }
  }
</script>

<label class="field">
  <span>GPU metric</span>
  <select value={metric[0]} onchange={event => choice = event.currentTarget.value}>
    {#each counters as [key, label]}<option value={key}>{label}</option>{/each}
  </select>
</label>
{#if plot.domain.length}
  <figure>
    <figcaption>{metric[1]} · Solid: measured · Hollow: estimated · Square: other or unknown</figcaption>
    <div class="chart">
      <div class="scale" class:single={plot.domain[0] === plot.domain[1]}>
        <span>{plot.domain[1]}</span>
        {#if plot.domain[0] !== plot.domain[1]}<span>{plot.domain[0]}</span>{/if}
      </div>
      <svg width="100%" height="104" aria-hidden="true">
        {#each plot.points as point, i}
          {#if point}
            {@const prev = plot.points[i - 1]}
            {@const kind = samples[i].kind}
            {#if point.connected}
              <line x1="{prev.x}%" y1="{prev.y}%" x2="{point.x}%" y2="{point.y}%" stroke="var(--accent)" stroke-dasharray={kind === 'measured' ? 'none' : '4 3'} />
            {/if}
            {#if kind === 'measured' || kind === 'estimated' || kind === 'estimate'}
              <circle cx="{point.x}%" cy="{point.y}%" r="3" stroke="var(--accent)" fill={kind === 'measured' ? 'var(--accent)' : 'var(--surface)'} />
            {:else}
              <rect x="{point.x}%" y="{point.y}%" width="6" height="6" transform="translate(-3 -3)" fill="var(--text-2)" />
            {/if}
          {/if}
        {/each}
        {#if plot.points[index]}
          {@const point = plot.points[index]}
          <circle cx="{point.x}%" cy="{point.y}%" r="6" fill="none" stroke="var(--text)" stroke-width="2" />
        {/if}
      </svg>
      <div class="axis" class:single={!plot.duration}>
        <span>0 ns</span>{#if plot.duration}<span>{plot.duration} ns</span>{/if}
      </div>
    </div>
    <p>Elapsed from {plot.start} ns. Missing values and source changes break the line.</p>
  </figure>
{:else}
  <p class="hint">No timestamped values for {metric[1]}.</p>
{/if}
<label class="range-row">
  <span>GPU sample</span>
  <input type="range" min="1" max={samples.length} value={index + 1} disabled={samples.length === 1}
    aria-controls={tableId} aria-valuetext={summary} oninput={seek} />
</label>
<p>{summary}</p>
<!-- svelte-ignore a11y_no_noninteractive_tabindex (Keyboard scrolling for the raw telemetry.) -->
<div class="raw" role="region" aria-label="Raw telemetry" tabindex="0">
  <table id={tableId} class="data" bind:this={table} aria-label="GPU timeline">
    <thead><tr><th scope="col">Sample</th><th scope="col">Time ns</th><th scope="col">Source</th>
      {#each counters as [, label]}<th scope="col">{label}</th>{/each}
    </tr></thead>
    <tbody>
      {#each samples as sample, i}
        <tr aria-current={i === index ? 'true' : undefined}>
          <th scope="row">{i + 1}</th><td>{sample.time_ns ?? 'Unavailable'}</td><td>{sample.kind ?? 'Unavailable'}</td>
          {#each counters as [key]}<td class:active={key === metric[0]}>{sample[key] ?? 'Unavailable'}</td>{/each}
        </tr>
      {/each}
    </tbody>
  </table>
</div>

<style>
  figure, .raw { background: var(--surface); border: 1px solid var(--line); border-radius: var(--r-md); font-variant-numeric: tabular-nums; }
  figure { margin: 0; padding: var(--s-3); color: var(--text-2); font-size: var(--fs-xs); }
  p { margin: 0; }
  .chart { display: grid; grid-template-columns: fit-content(30%) minmax(0, 1fr); gap: var(--s-2) var(--s-3); margin: var(--s-3) var(--s-1) var(--s-1) 0; }
  svg { overflow: visible; border-block: 1px solid var(--line); }
  .scale, .axis { display: flex; justify-content: space-between; }
  .scale { flex-direction: column; text-align: right; }
  .axis { grid-column: 2; }
  .single { justify-content: center; }
  .raw { overflow: auto; max-height: 15rem; }
  .raw:focus-visible { outline: 2px solid var(--focus); outline-offset: 2px; }
  table.data td, table.data th { padding: var(--s-1) var(--s-2); }
  table.data tr[aria-current] { background: var(--accent-soft); box-shadow: inset 3px 0 var(--accent); }
  .active { font-weight: 600; color: var(--accent); }
</style>
