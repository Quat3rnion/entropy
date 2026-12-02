<script>
  // A compact sortable table for the Stats view (M7.33). Columns: {key, label, num?, sort?(row) -> value, first?: 'asc'|'desc'}. Each header
  // is a button; aria-sort tells the order. Unknown values sort last in both directions (lib/stats.js sortRows). The `cell` snippet renders
  // a cell; without it the cell shows row[key]. Below 640px the table reflows to labelled rows (DESIGN.md), so it never widens the page.
  import {sortRows, nextSort} from '../lib/stats.js';
  let {columns, rows = [], caption, sort = $bindable(null), rowKey = (r, i) => i, cell, id = 'st'} = $props();
  const col = $derived(columns.find(c => c.key === sort?.key));
  const sorted = $derived(col ? sortRows(rows, col.sort ?? col.key, sort.dir) : rows);
</script>

<div class="table-wrap free" data-stats-table={id}>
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
