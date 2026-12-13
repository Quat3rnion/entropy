<script>
  // Daily activity calendar (M7.33): one column per Monday week, one row per weekday, UTC days. The grid is one tab stop: arrow keys move a
  // day (Up, Down) or a week (Left, Right), Home and End jump to the first and last day; the tooltip shows the focused or hovered day, and the
  // button's name says the same. Choosing a day inspects it; filtering is a separate action.
  import {heatmapLayout, WEEKDAYS, dayLabel, fmtInt, fmtTokens, fmtUSD, costText} from '../lib/stats.js';
  import ApiEquivalentEstimate from './ApiEquivalentEstimate.svelte';
  let {rows = [], from = '', to = '', metric = 'requests', onpick} = $props();
  const lay = $derived(heatmapLayout(rows, {from, to, metric}));
  const cells = $derived(lay.weeks.flat().filter(Boolean));
  let cur = $state(''), hover = $state(''), box = $state(), scroller = $state(), bw = $state(0);
  // A range with few weeks fills the panel: cells grow from 12px up to 28px with the free width (28px day labels, 3px gaps).
  const cell = $derived(lay.weeks.length ? Math.max(12, Math.min(28, Math.floor((bw - 34 - 3 * lay.weeks.length) / lay.weeks.length))) : 12);
  const focusDate = $derived(cells.some(c => c.date === cur) ? cur : cells[cells.length - 1]?.date ?? '');
  const cellOf = d => cells.find(c => c.date === d);
  const textOf = c => {
    const r = c.row;
    const estimate = Number.isFinite(r?.api_equivalent_cost) ? `; subscription API-equivalent estimate ${fmtUSD(r.api_equivalent_cost)} (not charged)` : '';
    const cost = r && !Number.isFinite(r.cost) ? 'cost unknown' : `known cost ${costText(r?.cost ?? 0)}`;
    return `${dayLabel(c.date)}: ${fmtInt(r?.requests ?? 0)} requests, ${fmtTokens(r?.tokens ?? 0)} tokens, ${cost}${estimate}`;
  };
  const months = $derived(lay.weeks.map((w, i) => { const c = w.find(Boolean); if (!c) return ''; const m = c.date.slice(5, 7); const prev = lay.weeks[i - 1]?.find(Boolean); return !prev || prev.date.slice(5, 7) !== m ? new Date(c.date + 'T00:00:00Z').toLocaleString('en-GB', {month: 'short', timeZone: 'UTC'}) : ''; }));
  let tipPos = $state('');
  function place(date) {
    const el = box?.querySelector(`[data-date="${date}"]`); if (!el || !box) return;
    const r = el.getBoundingClientRect(), b = box.getBoundingClientRect();
    const left = Math.max(0, Math.min(b.width - 220, r.left - b.left - 100));
    // Days in the lower half get the tooltip above them, so it does not cover the legend.
    const g = scroller?.getBoundingClientRect(), low = g && r.top - g.top > g.height / 2;
    tipPos = low ? `left:${left}px;bottom:${b.bottom - r.top + 6}px` : `left:${left}px;top:${r.bottom - b.top + 6}px`;
  }
  $effect(() => { if (hover) place(hover); });
  // Show the latest weeks first: the calendar scrolls to its end once laid out.
  $effect(() => { lay.weeks.length; if (scroller) scroller.scrollLeft = scroller.scrollWidth; });
  function key(e) {
    const order = lay.weeks.flatMap((w, wi) => w.map((c, di) => (c ? {d: c.date, wi, di} : null))).filter(Boolean);
    const at = order.findIndex(o => o.d === focusDate); if (at < 0) return;
    const step = {ArrowUp: -1, ArrowDown: 1, ArrowLeft: -7, ArrowRight: 7}[e.key];
    let to = -1;
    if (step) { const d = new Date(focusDate + 'T00:00:00Z'); d.setUTCDate(d.getUTCDate() + step); const s = d.toISOString().slice(0, 10); to = order.findIndex(o => o.d === s); }
    else if (e.key === 'Home') to = 0; else if (e.key === 'End') to = order.length - 1; else return;
    e.preventDefault(); if (to < 0) return;
    cur = order[to].d; box?.querySelector(`[data-date="${cur}"]`)?.focus();
  }
  const unit = $derived(metric === 'tokens' ? 'tokens' : 'requests');
</script>

<div class="hm" bind:this={box} bind:clientWidth={bw} data-heatmap data-metric={metric}>
  {#if !lay.days}<p class="hint">No days in this range.</p>
  {:else}
    <div class="hm-scroll" bind:this={scroller}>
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
       <div class="hm-grid" role="group" aria-label="Daily activity, {unit} per UTC day. Arrow keys move between days. Choose a day to inspect it." onkeydown={key} style="--weeks:{lay.weeks.length};--cell:{cell}px" data-cell={cell}>
        <span class="hm-corner" aria-hidden="true"></span>
        {#each months as m, i (i)}<span class="hm-month" aria-hidden="true" style="grid-column:{i + 2}">{m}</span>{/each}
        {#each WEEKDAYS as wd, di (wd)}
          <span class="hm-wd" aria-hidden="true" style="grid-row:{di + 2}">{di % 2 === 0 ? wd : ''}</span>
          {#each lay.weeks as w, wi (wi)}
            {@const c = w[di]}
            {#if c}<button type="button" class="hm-cell" data-date={c.date} data-level={c.level} style="grid-column:{wi + 2};grid-row:{di + 2}" tabindex={c.date === focusDate ? 0 : -1}
              aria-label={textOf(c)} aria-pressed={cur === c.date} onfocus={() => { cur = c.date; hover = ''; }} onpointerenter={e => { if (e.pointerType === 'mouse') hover = c.date; }} onpointerleave={() => (hover = '')} onclick={() => { cur = c.date; hover = ''; }}></button>
            {:else}<span class="hm-pad" style="grid-column:{wi + 2};grid-row:{di + 2}" aria-hidden="true"></span>{/if}
          {/each}
        {/each}
      </div>
    </div>
    {#if hover && cellOf(hover)}<div class="hm-tip" style={tipPos} aria-hidden="true" data-heatmap-tip>{textOf(cellOf(hover))}</div>{/if}
    <div class="hm-legend" aria-label="Legend">
      <span>Less</span>{#each [0, 1, 2, 3, 4] as l (l)}<span class="hm-cell hm-key" data-level={l} aria-hidden="true"></span>{/each}<span>More</span>
      <span class="faint">· {lay.max ? `the darkest is ${metric === 'tokens' ? fmtTokens(lay.max) : fmtInt(lay.max)} ${unit} in a day` : `no ${unit} in this range`} · {lay.days} days, UTC</span>
    </div>
    {#if cellOf(cur)}
      <div class="cluster" data-day-inspect>
        <p class="hint">{textOf(cellOf(cur))}</p>
        <button type="button" class="btn" onclick={() => onpick?.(cur)}>Filter to this day</button>
      </div>
    {:else}<p class="hint">Choose a day to see its activity.</p>{/if}
    <details class="disclosure flat oui-data" data-chart-table><summary>Data table</summary>
      <div class="dbody"><div class="table-wrap"><table class="data"><caption class="sr">Daily activity, days with requests</caption>
        <thead><tr><th scope="col">Day (UTC)</th><th scope="col" class="num">Requests</th><th scope="col" class="num">Tokens</th><th scope="col" class="num">Cost</th></tr></thead>
        <tbody>{#each cells.filter(c => c.row && c.row.requests) as c (c.date)}<tr><td data-label="Day (UTC)">{dayLabel(c.date)}</td><td data-label="Requests" class="num">{fmtInt(c.row.requests)}</td><td data-label="Tokens" class="num">{fmtTokens(c.row.tokens)}</td><td data-label="Cost" class="num">{costText(c.row.cost)}<ApiEquivalentEstimate value={c.row.api_equivalent_cost} /></td></tr>
        {:else}<tr><td data-label="Day (UTC)" colspan="4">No requests on any day in this range.</td></tr>{/each}</tbody>
      </table></div></div>
    </details>
  {/if}
</div>

<style>
  .hm-grid { grid-template-columns: 28px repeat(var(--weeks), var(--cell, 12px)); grid-template-rows: 14px repeat(7, var(--cell, 12px)); }
  .hm-grid .hm-cell { width: var(--cell, 12px); height: var(--cell, 12px); }
  .hm-grid .hm-wd { line-height: var(--cell, 12px); }
  .hm-grid .hm-cell[aria-pressed="true"] { outline: 2px solid var(--text); outline-offset: -3px; }
  @media (any-pointer: coarse) {
    .hm-grid { --target: max(40px, var(--ctl)); grid-template-columns: 28px repeat(var(--weeks), var(--target)); grid-template-rows: 14px repeat(7, var(--target)); }
    .hm-grid .hm-cell { width: var(--target); height: var(--target); }
    .hm-grid .hm-wd { line-height: var(--target); }
  }
</style>
