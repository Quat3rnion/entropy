<script>
  // A stacked bar or stacked area chart for the Stats view (M7.33). Inline SVG drawn in pixels at the measured width. Series use
  // --chart-1 .. --chart-6 (and --muted for "other"). The plot is one tab stop: Left and Right (Home, End) move between buckets, and the
  // tooltip shows the bucket on hover and on focus; a live region reads it. Marks show where the value is partial or unknown, by shape as
  // well as tone. The numbers are also in a data table under "Data table".
  import {stackSeries, niceTicks, fmtUSD} from '../lib/stats.js';
  import ApiEquivalentEstimate from './ApiEquivalentEstimate.svelte';
  let {title, desc = '', labels = [], ticks = [], series = [], kind = 'bar', fmt = v => String(v), axisFmt = fmt, notes = [], marks = [], markLegend = {}, tableLabel = 'Bucket', id = 'sc'} = $props();
  const H = 220, PAD = {l: 52, r: 10, t: 14, b: 26};
  let w = $state(0), active = $state(-1), focused = $state(false), hovered = $state(false), plot = $state();
  const W = $derived(Math.max(240, w || 320));
  const n = $derived(labels.length);
  const rows = $derived(Array.from({length: n}, (_, i) => Object.fromEntries(series.map(s => [s.key, s.values[i]]))));
  const st = $derived(stackSeries(rows, series.map(s => s.key)));
  // Ticks step evenly (1, 2 or 5 times a power of ten), so no two axis labels read the same.
  const yTicks = $derived(niceTicks(st.max).length ? niceTicks(st.max) : [0, 1]);
  const top = $derived(yTicks[yTicks.length - 1] || 1);
  const pw = $derived(W - PAD.l - PAD.r), ph = H - PAD.t - PAD.b;
  const band = $derived(n ? pw / n : pw);
  const y = v => PAD.t + ph - (v / (top || 1)) * ph;
  const cx = i => PAD.l + i * band + band / 2;
  const every = $derived(Math.max(1, Math.ceil((n * 56) / Math.max(pw, 1))));
  const colorOf = s => s.color ?? 'var(--chart-1)';
  // Area: one polygon per series between its lower and upper edge.
  const areas = $derived(kind !== 'area' || !n ? [] : series.map((s, si) => {
    const up = st.stacks.map((k, i) => `${cx(i).toFixed(1)},${y(k.parts[si].y1).toFixed(1)}`);
    const lo = st.stacks.map((k, i) => `${cx(i).toFixed(1)},${y(k.parts[si].y0).toFixed(1)}`).reverse();
    return {si, d: `M${up.join(' L')} L${lo.join(' L')} Z`, line: `M${up.join(' L')}`};
  }));
  const tip = $derived(active >= 0 && active < n ? {
    i: active, label: labels[active],
    lines: series.map((s, si) => ({name: s.name, color: colorOf(s), text: s.values[active] === null || s.values[active] === undefined ? 'unknown' : fmt(s.values[active]), estimate: s.estimates?.[active], si})).reverse(),
    total: series.length > 1 ? fmt(st.stacks[active].total) : '', note: notes[active] ?? ''
  } : null);
  const spokenLine = l => `${l.name} ${l.text}${Number.isFinite(l.estimate) ? `; subscription API-equivalent estimate ${fmtUSD(l.estimate)} (not charged)` : ''}`;
  const tipText = $derived(tip ? `${tip.label}: ${[...tip.lines].reverse().map(spokenLine).join(', ')}${tip.total ? `; total ${tip.total}` : ''}${tip.note ? `; ${tip.note}` : ''}` : '');
  const tipLeft = $derived(tip ? Math.max(0, Math.min(W - 200, cx(tip.i) + 12)) : 0);

  function pick(e) {
    const r = plot?.getBoundingClientRect(); if (!r || !n) return;
    const i = Math.floor((e.clientX - r.left - PAD.l) / band);
    active = Math.max(0, Math.min(n - 1, i)); hovered = true;
  }
  function key(e) {
    if (!n) return;
    const k = {ArrowRight: 1, ArrowLeft: -1}[e.key];
    if (k) active = Math.max(0, Math.min(n - 1, (active < 0 ? n - 1 : active) + k));
    else if (e.key === 'Home') active = 0;
    else if (e.key === 'End') active = n - 1;
    else if (e.key === 'Escape') { active = -1; return; }
    else return;
    e.preventDefault();
  }
  const legendMarks = $derived(Object.entries(markLegend).filter(([m]) => marks.includes(m)));
</script>

<figure class="sc" data-stats-chart={id}>
  <div class="sc-box" bind:clientWidth={w}>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
    <div class="sc-plot" bind:this={plot} tabindex="0" role="group" aria-roledescription="chart" aria-label={title} aria-describedby="{id}-desc" data-chart-plot
      onpointermove={pick} onpointerleave={() => { hovered = false; if (!focused) active = -1; }} onfocus={() => { focused = true; if (active < 0) active = n - 1; }} onblur={() => { focused = false; if (!hovered) active = -1; }} onkeydown={key}>
      <svg width={W} height={H} viewBox="0 0 {W} {H}" aria-hidden="true" focusable="false">
        {#each yTicks as tk, k (k)}
          <line x1={PAD.l} x2={W - PAD.r} y1={y(tk)} y2={y(tk)} class="oui-grid" data-zero={tk === 0 ? 'true' : undefined} />
          <text x={PAD.l - 6} y={y(tk) + 4} text-anchor="end" class="oui-axis">{axisFmt(tk)}</text>
        {/each}
        {#if active >= 0}<rect class="sc-hl" x={PAD.l + active * band} y={PAD.t} width={band} height={ph} />{/if}
        {#if kind === 'bar'}
          {#each st.stacks as k, i (i)}
            {#each k.parts as p, si (si)}{#if p.value > 0}<rect x={PAD.l + i * band + band * 0.14} width={Math.max(1, band * 0.72)} y={y(p.y1)} height={Math.max(0.5, y(p.y0) - y(p.y1))} fill={colorOf(series[si])} data-series={series[si].key} />{/if}{/each}
          {/each}
        {:else}
          {#each areas as a (a.si)}<path d={a.d} fill={colorOf(series[a.si])} fill-opacity="0.35" stroke="none" /><path d={a.line} fill="none" stroke={colorOf(series[a.si])} stroke-width="1.5" />{/each}
        {/if}
        {#each marks as m, i (i)}
          {#if m === 'partial'}<path class="sc-mark" data-mark="partial" d="M{cx(i) - 4},{y(st.stacks[i].total) - 3} l4,-6 l4,6 Z" />
          {:else if m === 'unknown'}<rect class="sc-mark" data-mark="unknown" x={PAD.l + i * band + band * 0.14} width={Math.max(2, band * 0.72)} y={PAD.t + ph - 8} height="8" fill="none" stroke-dasharray="2 2" />{/if}
        {/each}
        {#each labels as _, i (i)}
          {#if i % every === 0}<text x={cx(i)} y={H - 8} text-anchor="middle" class="oui-axis">{ticks[i] ?? ''}</text>{/if}
        {/each}
      </svg>
      {#if tip}
        <div class="sc-tip" style="left:{tipLeft}px" aria-hidden="true" data-chart-tip>
          <b>{tip.label}</b>
          {#each tip.lines as l (l.si)}
            <span class="sc-tl"><span class="oui-dot" style="background:{l.color}"></span>{l.name}<span class="num">{l.text}</span></span>
            <ApiEquivalentEstimate value={l.estimate} />
          {/each}
          {#if tip.total}<span class="sc-tl sc-tot">Total<span class="num">{tip.total}</span></span>{/if}
          {#if tip.note}<span class="sc-note">{tip.note}</span>{/if}
        </div>
      {/if}
    </div>
    <p class="sr" id="{id}-desc">{desc} Use the Left and Right arrow keys to read each bucket.</p>
    <p class="sr" aria-live="polite">{focused ? tipText : ''}</p>
  </div>
  <ul class="plain oui-legend" aria-label="Series">
    {#each series as s (s.key)}<li><span class="oui-dot" style="background:{colorOf(s)}" aria-hidden="true"></span>{s.name}</li>{/each}
    {#each legendMarks as [m, text] (m)}<li data-legend-mark={m}><svg width="12" height="10" aria-hidden="true">{#if m === 'partial'}<path class="sc-mark" d="M2,9 l4,-7 l4,7 Z" />{:else}<rect class="sc-mark" x="1" y="1" width="10" height="8" fill="none" stroke-dasharray="2 2" />{/if}</svg>{text}</li>{/each}
  </ul>
  <details class="disclosure flat oui-data" data-chart-table><summary>Data table</summary>
    <div class="dbody"><div class="table-wrap"><table class="data"><caption class="sr">{title}</caption>
      <thead><tr><th scope="col">{tableLabel}</th>{#each series as s (s.key)}<th scope="col" class="num">{s.name}</th>{/each}{#if series.length > 1}<th scope="col" class="num">Total</th>{/if}{#if notes.some(Boolean)}<th scope="col">Note</th>{/if}</tr></thead>
      <tbody>{#each labels as l, i (i)}<tr><td data-label={tableLabel}>{l}</td>{#each series as s (s.key)}<td data-label={s.name} class="num">{s.values[i] === null || s.values[i] === undefined ? 'unknown' : fmt(s.values[i])}<ApiEquivalentEstimate value={s.estimates?.[i]} /></td>{/each}{#if series.length > 1}<td data-label="Total" class="num">{fmt(st.stacks[i]?.total ?? 0)}</td>{/if}{#if notes.some(Boolean)}<td data-label="Note">{notes[i] || '—'}</td>{/if}</tr>{/each}</tbody>
    </table></div></div>
  </details>
</figure>
