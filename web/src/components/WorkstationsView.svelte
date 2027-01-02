<script>
  import {tick} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import StateArt from './StateArt.svelte';
  import ViewIcon from './ViewIcon.svelte';
  import WorkstationDetail from './WorkstationDetail.svelte';
  import {api} from '../lib/api.js';
  import {ui, projectLabel} from '../lib/store.svelte.js';
  import {mapWorkstations, workstationsPath, inventoryRows, pctText, fmtBytes} from '../lib/workstations.js';

  let list = $state(null), err = $state(''), absent = $state(false), loading = $state(false);
  let selected = $state(''), query = $state(''), order = $state('name'), drilling = $state(false);
  let inventory = $state(), back = $state(), search = $state(), refresh = $state();
  let revision = $state(0), request = 0;
  const rows = $derived(inventoryRows(list ?? [], query, order));
  const current = $derived(rows.find(w => w.agent === selected) ?? rows[0]);
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('workstations', () => ({agent: current?.agent, search: query, order}));

  async function load() {
    const id = ++request, project = ui.project;
    loading = true;
    try {
      const data = await api(workstationsPath(project));
      if (id !== request) return;
      list = mapWorkstations(data).filter(w => !w.project || w.project === project);
      if (!list.some(w => w.agent === selected)) {
        if (drilling) refresh?.focus();
        drilling = false;
        selected = rows[0]?.agent ?? '';
      }
      revision++;
      err = ''; absent = false;
    } catch (e) {
      if (id !== request) return;
      absent = e.status === 404;
      err = absent ? '' : e.message;
      drilling = false;
    } finally { if (id === request) loading = false; }
  }

  $effect(() => {
    const project = ui.project;
    list = null; err = ''; absent = false; selected = ''; query = ''; order = 'name'; drilling = false;
    if (project) load();
    return () => { request++; };
  });

  async function choose(agent) {
    selected = agent;
    drilling = true;
    await tick();
    if (back?.offsetWidth) back.focus();
  }
  async function returnToList() {
    drilling = false;
    await tick();
    inventory?.querySelector('[aria-current=true]')?.focus();
  }
</script>

<div class="stack" data-workstations>
  <div class="between">
    <div class="cluster">
      <h2 id="ws-h">Agent workstations{#if list}<span class="count">{list.length}</span>{/if}</h2>
      <InfoNote topic="workstations">Each agent has one workstation per project. Its home, overlay and named terminals persist across sessions and card runs. The controller sets the quota.</InfoNote>
    </div>
    {#if ui.project}
      <div class="cluster context">
        <span class="cluster hint"><ViewIcon name="projects" />{projectLabel(ui.project)}</span>
        <button class="btn small" bind:this={refresh} aria-disabled={loading} onclick={() => !loading && load()}>{loading ? 'Refreshing…' : 'Refresh'}</button>
      </div>
    {/if}
  </div>
  {#if !ui.project}<NoProject text="Workstations belong to a project." />
  {:else if absent}<p class="note warn" role="status" data-ws-absent>This controller has no workstations endpoint (404).</p>
  {:else if err}<div class="note bad" role="alert" data-ws-error><p>Could not read workstations: {err}</p><button class="btn small" disabled={loading} onclick={load}>Retry</button></div>
  {:else if !list}<p class="hint" role="status">Loading workstations…</p>
  {:else if !list.length}
    <div class="panel empty" data-ws-empty>
      <StateArt name="sessions" />
      <h3>No workstations</h3>
      <p>No agent has used a workstation in this project yet.</p>
      <p>Workstations appear here when agents use them in a session or card run.</p>
    </div>
  {:else}
    <div class="ws-console panel" class:drilling aria-busy={loading}>
      <section class="inventory" aria-label="Workstation inventory" bind:this={inventory}>
        <div class="filters stack tight">
          <div class="between">
            <h3>Inventory</h3>
            <select aria-label="Sort agents" bind:value={order}>
              <option value="name">Agent A–Z</option>
              <option value="disk">Disk use ↓</option>
              <option value="terminals">Terminals ↓</option>
            </select>
          </div>
          <input bind:this={search} type="search" aria-label="Search agents" placeholder="Search agents" bind:value={query} />
        </div>
        <ul class="plain">
          {#each rows as w (w.agent)}
            <li>
              <button class="machine" data-workstation={w.agent} aria-current={w === current ? 'true' : undefined}
                data-quota-tone={w.q.tone} onclick={() => choose(w.agent)}>
                <span class="cluster"><ViewIcon name="workstations" /><strong>{w.agent}</strong></span>
                <span class="hint num">{w.terminalCount ?? 'Unknown'} {w.terminalCount === 1 ? 'terminal' : 'terminals'}</span>
                <span class="bar ws-bar" data-tone={w.q.tone} aria-hidden="true">
                  {#if w.q.pct !== null}<i style:width="{Math.min(100, w.q.pct)}%"></i>{/if}
                </span>
                <span class="num xs" data-quota-pct>{w.q.pct !== null ? pctText(w.q.pct) : fmtBytes(w.q.used)} disk</span>
                {#if w.overlay_available === false}<span class="xs warn-t">Sandbox fallback</span>{/if}
              </button>
            </li>
          {:else}
            <li class="empty"><h3>No matching agents</h3><button class="link" onclick={() => { query = ''; search.focus(); }}>Clear search</button></li>
          {/each}
        </ul>
      </section>
      {#if current}
        <div class="detail">
          <button class="btn small back" bind:this={back} onclick={returnToList}>Back to list</button>
          {#key JSON.stringify([ui.project, current.agent])}
            <WorkstationDetail w={current} project={ui.project} {revision} {load} />
          {/key}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  [data-workstations] { container-type: inline-size; overflow-wrap: anywhere; }
  h2 { font-size: var(--fs-lg); }
  [aria-disabled="true"] { cursor: progress; color: var(--text-2); }
  .context { flex: 1 1 auto; justify-content: end; }
  .context span { flex: 1; justify-content: end; color: var(--text-2); }
  .ws-console { display: grid; grid-template-columns: clamp(16rem, 28%, 22rem) minmax(0, 1fr); }
  .inventory { border-right: 1px solid var(--line); min-width: 0; }
  .filters { padding: var(--pad-card); }
  .filters select { width: auto; font-size: var(--fs-sm); }
  ul { max-height: 60dvh; overflow-y: auto; }
  .machine {
    display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center;
    gap: var(--s-2) var(--s-3); width: 100%; text-align: start; cursor: pointer;
    background: transparent; border: none; border-top: 1px solid var(--line);
    border-inline-start: var(--s-1) solid transparent; padding: var(--pad-card);
  }
  .machine strong { min-width: 0; flex: 1; }
  .machine .num { text-align: end; color: var(--text-2); }
  .machine .warn-t { grid-column: 1 / -1; }
  .machine:hover { background: var(--surface-2); }
  .machine[aria-current], .machine:active { border-inline-start-color: var(--accent); background: var(--accent-soft); }
  .machine[aria-current] .cluster { color: var(--accent); }
  .machine:focus-visible { outline-offset: -2px; }
  .detail { min-width: 0; padding: var(--pad-panel); }
  .back { display: none; }
  @container (max-width: 45rem) {
    .ws-console { grid-template-columns: minmax(0, 1fr); }
    .inventory { border: none; }
    ul { max-height: none; }
    .drilling .inventory, .ws-console:not(.drilling) .detail { display: none; }
    .back { display: inline-flex; margin-bottom: var(--gap-block); }
    .context span { justify-content: start; }
    .detail { padding: var(--pad-card); }
  }
</style>
