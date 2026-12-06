<script>
  // A compact sortable table for the Stats view (M7.33). Columns: {key, label, num?, sort?(row) -> value, first?: 'asc'|'desc'}. Each header
  // is a button; aria-sort tells the order. Unknown values sort last in both directions (lib/stats.js sortRows). The `cell` snippet renders
  // a cell; without it the cell shows row[key]. A wide table scrolls sideways inside its box, so it never widens the page; an edge fade and a
  // note show that more columns are to the right.
  import {sortRows, nextSort} from '../lib/stats.js';
  let {columns, rows = [], caption, sort = $bindable(null), rowKey = (r, i) => i, cell, id = 'st'} = $props();
  const col = $derived(columns.find(c => c.key === sort?.key));
  const sorted = $derived(col ? sortRows(rows, col.sort ?? col.key, sort.dir) : rows);
  let wrap = $state(), more = $state(false), cw = $state(0);
  const measure = () => { more = !!wrap && wrap.scrollLeft + wrap.clientWidth < wrap.scrollWidth - 2; };
  $effect(() => { cw; sorted; columns; measure(); });
</script>

<div class="st-scroll" class:more data-more={more || undefined}>
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="table-wrap free" data-stats-table={id} bind:this={wrap} bind:clientWidth={cw} onscroll={measure} tabindex={more ? 0 : undefined} role={more ? 'region' : undefined} aria-label={more ? `${caption}, scrolls sideways` : undefined}>
  <table class="data st-table">
    <caption class="sr">{caption}</caption>
    <thead><tr>
      {#each columns as c (c.key)}
        <th scope="col" class:num={c.num} aria-sort={sort?.key === c.key ? (sort.dir === 'asc' ? 'ascending' : 'descending') : undefined}>
          <button type="button" class="th-sort" data-sort-key={c.key} onclick={() => (sort = nextSort(sort, c.key, c.first ?? (c.num ? 'desc' : 'asc')))}>
            {c.label}<span class="th-dir" aria-hidden="true">{sort?.key === c.key ? (sort.dir === 'asc' ? '▲' : '▼') : '↕'}</span>
          </button>
        </th>
      {/each}
    </tr></thead>
    <tbody>
      {#each sorted as r, i (rowKey(r, i))}
        <tr data-row={rowKey(r, i)}>
          {#each columns as c (c.key)}<td data-label={c.label} class:num={c.num} class:wrap={c.wrap}>{#if cell}{@render cell(r, c)}{:else}{r[c.key] ?? 'unknown'}{/if}</td>{/each}
        </tr>
      {/each}
    </tbody>
  </table>
</div>
{#if more}<p class="hint xs st-more" data-scroll-cue>Scroll sideways for more columns.</p>{/if}
</div>

<style>
  .st-scroll { position: relative; min-width: 0; }
  .st-scroll.more::after { content: ''; position: absolute; top: 0; right: 0; bottom: 0; width: 32px; pointer-events: none; background: linear-gradient(to right, transparent, var(--surface)); }
  .st-scroll.more:has(.st-more)::after { bottom: 1.6em; }
  .st-more { margin: 0; padding: var(--s-1) var(--s-3); text-align: right; }
</style>
