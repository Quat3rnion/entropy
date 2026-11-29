<script>
  import {ui, cards} from '../lib/store.svelte.js';
  import {STATUSES, PRIORITY_FILTERS, activeFilterCount} from '../lib/format.js';
  let {showGroup = false, shown = null} = $props();
  const all = $derived(cards());
  const n = $derived(activeFilterCount(ui.filters));
  const archivedCount = $derived(all.filter(c => c.status === 'archived').length);
  const counts = $derived(Object.fromEntries(STATUSES.map(s => [s, all.filter(c => c.status === s).length])));
  const owners = $derived([...new Set(Object.values(ui.meta).map(m => (m.owner === undefined ? null : m.owner || 'unclaimed')).filter(Boolean))].sort());
  function toggleStatus(s) {
    const set = new Set(ui.filters.status);
    set.has(s) ? set.delete(s) : set.add(s);
    ui.filters.status = [...set];
  }
  const clear = () => { ui.filters = {status: [], owner: 'all', priority: 'all', search: '', showArchived: ui.filters.showArchived}; };
</script>

<div class="toolbar" role="search" aria-label="Filter cards">
  <label class="search"><span class="sr">Search cards</span>
    <input id="search" type="search" placeholder="Search title, id, description  ( / )" bind:value={ui.filters.search} autocomplete="off"></label>
  <label class="sel"><span class="sr">Owner</span>
    <select bind:value={ui.filters.owner}>
      <option value="all">Any owner</option>
      {#each owners as o (o)}<option value={o}>{o}</option>{/each}
    </select></label>
  <label class="sel"><span class="sr">Priority</span>
    <select bind:value={ui.filters.priority}>{#each PRIORITY_FILTERS as p (p.id)}<option value={p.id}>{p.label}</option>{/each}</select></label>
  <label class="check"><input type="checkbox" bind:checked={ui.filters.showArchived}> Show archived{#if archivedCount && !ui.filters.showArchived} <span class="faint xs">({archivedCount} hidden)</span>{/if}</label>
  {#if showGroup}<label class="check"><input type="checkbox" bind:checked={ui.grouped}> Group by status</label>{/if}
  {#if n}<button class="btn ghost small" onclick={clear}>Clear {n} {n === 1 ? 'filter' : 'filters'}</button>{/if}
  {#if ui.board}<span class="faint small">{shown ?? all.length} of {ui.filters.showArchived ? all.length : all.length - archivedCount} cards</span>{/if}
  <div class="seg scroll fill" role="group" aria-label="Status filter">
    <button aria-pressed={!ui.filters.status.length} onclick={() => (ui.filters.status = [])}>All<span class="count">{ui.filters.showArchived ? all.length : all.length - archivedCount}</span></button>
    {#each STATUSES as s (s)}
      <button aria-pressed={ui.filters.status.includes(s)} onclick={() => toggleStatus(s)} disabled={!counts[s] && !ui.filters.status.includes(s)} data-status={s}>
        <span class="shape" aria-hidden="true"></span>{s}<span class="count">{counts[s]}</span></button>
    {/each}
  </div>
</div>
