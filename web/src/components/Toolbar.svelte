<script>
  import {ui, dispatchTick, cards, openProject, projectRows, projectLabel} from '../lib/store.svelte.js';
  import {STATUSES, PRIORITY_FILTERS, activeFilterCount, shortId} from '../lib/format.js';
  const views = [['board', 'Board'], ['queue', 'Queue'], ['activity', 'Activity'], ['knowledge', 'Knowledge'], ['sessions', 'Sessions'], ['settings', 'Settings']];
  const filterable = $derived(['board', 'queue', 'activity'].includes(ui.view));
  const owners = $derived([...new Set(Object.values(ui.meta).map(m => (m.owner === undefined ? null : m.owner || 'unclaimed')).filter(Boolean))].sort());
  const n = $derived(activeFilterCount(ui.filters));
  const plist = $derived(projectRows());
  const current = $derived(plist.rows.find(r => r.id === ui.project));
  function toggleStatus(s) {
    const set = new Set(ui.filters.status);
    set.has(s) ? set.delete(s) : set.add(s);
    ui.filters.status = [...set];
  }
  function clear() { ui.filters = {status: [], owner: 'all', priority: 'all', search: ''}; }
  function go(e, i) {
    const d = {ArrowRight: 1, ArrowLeft: -1}[e.key]; if (!d) return;
    e.preventDefault(); const next = views[(i + d + views.length) % views.length][0];
    ui.view = next; queueMicrotask(() => document.getElementById('view-' + next)?.focus());
  }
</script>

<header class="toolbar">
  <div class="row1">
    <button class="btn icon menu" aria-label="Open navigation" aria-expanded={ui.rail} onclick={() => (ui.rail = !ui.rail)}>Menu</button>
    <label class="picker"><span class="sr">Project</span>
      <select value={ui.project} onchange={e => e.currentTarget.value && openProject(e.currentTarget.value, plist.rows.find(r => r.id === e.currentTarget.value)?.name)}>
        {#if !ui.project}<option value="">Select a project</option>{/if}
        {#if ui.project && !current}<option value={ui.project}>{projectLabel(ui.project)}</option>{/if}
        {#each plist.rows as r (r.id)}<option value={r.id}>{r.name || shortId(r.id)}</option>{/each}
      </select>
    </label>
    <div class="vtabs" role="tablist" aria-label="Views">
      {#each views as [id, label], i (id)}
        <button role="tab" id="view-{id}" aria-selected={ui.view === id} tabindex={ui.view === id ? 0 : -1} class:on={ui.view === id}
          onclick={() => (ui.view = id)} onkeydown={e => go(e, i)}>{label}</button>
      {/each}
    </div>
    <span class="grow"></span>
    <button class="btn" onclick={() => (ui.palette = true)} aria-label="Open command palette" aria-keyshortcuts="Control+K"><span class="show-s">Commands</span><kbd class="hide-s">Ctrl K</kbd></button>
    <button class="btn primary" disabled={ui.busy || !ui.project} onclick={dispatchTick} title="Ask the controller to reserve work for ready cards in this project">Dispatch</button>
  </div>

  {#if filterable}
    <div class="row2" role="search" aria-label="Filter cards">
      <label class="search"><span class="sr">Search cards</span>
        <input id="search" type="search" placeholder="Search title, id, description  ( / )" bind:value={ui.filters.search} autocomplete="off"></label>
      <details class="menu-pop">
        <summary class="btn">Status{#if ui.filters.status.length} <span class="count">{ui.filters.status.length}</span>{/if}</summary>
        <div class="pop" role="group" aria-label="Status filter">
          {#each STATUSES as s (s)}
            <label class="check"><input type="checkbox" checked={ui.filters.status.includes(s)} onchange={() => toggleStatus(s)}><span class="dot" data-status={s} aria-hidden="true"></span> {s}</label>
          {/each}
        </div>
      </details>
      <label class="sel"><span class="sr">Owner</span>
        <select bind:value={ui.filters.owner}>
          <option value="all">Any owner</option>
          {#each owners as o (o)}<option value={o}>{o}</option>{/each}
        </select></label>
      <label class="sel"><span class="sr">Priority</span>
        <select bind:value={ui.filters.priority}>{#each PRIORITY_FILTERS as p (p.id)}<option value={p.id}>{p.label}</option>{/each}</select></label>
      {#if ui.view === 'board'}
        <label class="check"><input type="checkbox" bind:checked={ui.grouped}> Group by status</label>
      {/if}
      {#if n}<button class="btn ghost small" onclick={clear}>Clear {n} {n === 1 ? 'filter' : 'filters'}</button>{/if}
      {#if ui.board}<span class="muted small-t">{cards().length} cards</span>{/if}
    </div>
  {/if}
</header>
