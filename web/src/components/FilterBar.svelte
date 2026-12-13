<script module>
  import {ui} from '../lib/store.svelte.js';
  import {activeFilterCount} from '../lib/format.js';
  import {clearedFilters} from '../lib/boardText.js';
  // 2.06: the board (resetArchived) also counts and clears "Show archived"; the queue keeps that choice.
  export const filterCount = resetArchived => activeFilterCount(ui.filters) + (resetArchived && ui.filters.showArchived ? 1 : 0);
  // The Clear buttons disappear once the filters are clear, so focus moves to a control that stays: the Filters toggle, else the search box.
  export function clearFilters(resetArchived) {
    ui.filters = clearedFilters(ui.filters, resetArchived);
    (document.getElementById('filter-toggle') ?? document.getElementById('search'))?.focus();
  }
</script>

<script>
  import {cards} from '../lib/store.svelte.js';
  import {STATUSES, PRIORITY_FILTERS} from '../lib/format.js';
  import {ownerOptions} from '../lib/boardMeta.js';
  import {statusCounts} from '../lib/boardText.js';
  // pool: the cards this view can show (the queue passes only its rows), so the counts match the list. noun names the rows.
  let {showGroup = false, shown = null, search, pool = null, noun = 'cards'} = $props();
  let expanded = $state(false);
  const all = $derived(pool ?? cards());
  const n = $derived(filterCount(!!search));
  const includesArchived = $derived(ui.filters.showArchived || ui.filters.status.includes('archived'));
  const tally = $derived(statusCounts(all, includesArchived));
  const archivedCount = $derived(tally.archived);
  const counts = $derived(tally.by);
  // 3.01: every owner of the project comes from one summary read. While it is loading or unavailable, the select says so.
  const owners = $derived(ownerOptions(ui.meta, ui.filters.owner, ui.metaState));
  const metaState = $derived(ui.metaState?.state ?? 'idle');
  function toggleStatus(s) {
    const set = new Set(ui.filters.status);
    set.has(s) ? set.delete(s) : set.add(s);
    ui.filters.status = [...set];
  }
  const clear = () => clearFilters(!!search);
  const total = $derived(tally.all);
</script>

<div class="toolbar" role="search" aria-label="Filter cards">
  {#if search}
    <div class="board-search">{@render search()}</div>
    <button class="btn" id="filter-toggle" aria-expanded={expanded} aria-controls="board-filters" onclick={() => expanded = !expanded}>
      Filters{#if n}<span class="count">{n}</span>{/if}
    </button>
    {#if n}<button class="btn ghost" aria-label="Clear {n} {n === 1 ? 'filter' : 'filters'}" onclick={clear}>Clear</button>{/if}
  {:else}
    <label class="search"><span class="sr">Search cards</span>
    <input id="search" type="search" placeholder="Search title, id, description  ( / )" bind:value={ui.filters.search} autocomplete="off"></label>
  {/if}
  <div id={search ? 'board-filters' : undefined} class="filters" hidden={search && !expanded}>
  <label class="sel"><span class="sr">Owner</span>
    <select id="owner-filter" bind:value={ui.filters.owner} data-owner-state={metaState}>
      <option value="all">{metaState === 'unavailable' ? 'Any owner (owners unavailable)' : metaState === 'ready' ? 'Any owner' : 'Any owner (reading owners)'}</option>
      {#each owners as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
    </select></label>
  <label class="sel"><span class="sr">Priority</span>
    <select bind:value={ui.filters.priority}>{#each PRIORITY_FILTERS as p (p.id)}<option value={p.id}>{p.label}</option>{/each}</select></label>
  <label class="check"><input type="checkbox" bind:checked={ui.filters.showArchived}> Show archived{#if archivedCount && !includesArchived} <span class="faint xs">({archivedCount} hidden)</span>{/if}</label>
  {#if showGroup}<label class="check"><input type="checkbox" bind:checked={ui.grouped}> Group by status</label>{/if}
  {#if !search && n}<button class="btn ghost small" onclick={clear}>Clear {n} {n === 1 ? 'filter' : 'filters'}</button>{/if}
  {#if ui.board}<span class="faint small" data-filter-total>{shown ?? total} of {total} {noun}</span>{/if}
  <div class="seg scroll fill" role="group" aria-label="Status filter">
    <button aria-pressed={!ui.filters.status.length} onclick={() => (ui.filters.status = [])}>All<span class="count">{total}</span></button>
    {#each STATUSES as s (s)}
      <button aria-pressed={ui.filters.status.includes(s)} onclick={() => toggleStatus(s)} disabled={!counts[s] && !ui.filters.status.includes(s)} data-status={s}>
        <span class="shape" aria-hidden="true"></span>{s}<span class="count">{counts[s]}</span></button>
    {/each}
  </div>
  </div>
</div>

<style>
  .board-search { flex: 1; min-width: 0; }
  .filters:not([hidden]) { display: contents; }
  #board-filters:not([hidden]) { display: flex; flex-wrap: wrap; align-items: center; gap: var(--gap-in); width: 100%; }
  #board-filters .seg { flex-wrap: wrap; }
  #filter-toggle[aria-expanded=true], #filter-toggle .count { background: var(--accent-soft); color: var(--accent); }
  .toolbar:has(.board-search) { gap: var(--gap-in); padding: var(--s-2) var(--s-3); background: var(--surface); }
</style>
