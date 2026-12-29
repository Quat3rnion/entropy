<script>
  import StateArt from './StateArt.svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  // M7.36: every project in one list. One GET /api/projects/summary for the rows; the 7-day cost is one GET /api/stats per project, loaded
  // only when its row is on screen, at most three at a time. Unknown counts stay "unknown"; the archived mark is kept in this browser only.
  import {onMount, untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import ProjectEnroll from './ProjectEnroll.svelte';
  import ProjectRepoMap from './ProjectRepoMap.svelte';
  import {ui, openProject, refreshProjects} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import {polledRead} from '../lib/poll.js';
  import {revealEditor} from '../lib/reveal.js';
  import {relTime, clock, shortId, shortPath, remoteLabel} from '../lib/format.js';
  import {summaryRows, viewRows, costOf, costPath, costLoader, sandboxText, toggleArchived, SORTS, SHOW} from '../lib/projects.js';

  let summary = $state(null), sumErr = $state(''), sumAbsent = $state(false), q = $state(''), sort = $state('activity'), show = $state('active');
  let costs = $state({}), createOpen = $state(false), listEl = $state();
  let mapProject = $state(null);
  const locations = $derived(new Map((ui.projects ?? []).filter(p => p.ssh_location).map(p => [p.id, p.ssh_location.directory])));
  const rows = $derived(summaryRows(sumAbsent ? null : summary, sumAbsent ? ui.projects : null));
  const shown = $derived(viewRows(rows, {q, sort, show, archived: ui.archivedProjects, costs}));
  const archivedCount = $derived(rows.filter(r => ui.archivedProjects.includes(r.id)).length);
  const loaded = $derived(summary !== null || (sumAbsent && Array.isArray(ui.projects)));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('projects', () => ({show, sort, search: q, matches: loaded ? shown.length : null}));

  let tok = 0;
  const load = polledRead(async () => {
    const t = ++tok;
    try { const r = await api('/projects/summary'); if (t !== tok) return; summary = r; sumErr = ''; sumAbsent = false; }
    catch (e) { if (t !== tok) return; if (/\(404\)/.test(e.message)) { sumAbsent = true; sumErr = ''; } else sumErr = e.message; }
  });

  // Lazy cost reads: a row asks once while it is on screen; three requests at most run together. The observer stays connected, so
  // Refresh reads every row still on screen again and keeps the last value until the new answer arrives.
  const loader = costLoader({fetch: id => api(costPath(id, Date.now(), enc)), set: (id, v) => { costs[id] = v; }, limit: 3});
  function visible(node, id) {
    if (typeof IntersectionObserver === 'undefined') { loader.show(id); return {destroy: () => loader.hide(id)}; }
    const io = new IntersectionObserver(es => { const e = es.at(-1); if (e?.isIntersecting) loader.show(id); else if (e) loader.hide(id); });
    io.observe(node);
    return {destroy: () => { io.disconnect(); loader.hide(id); }};
  }
  function refresh() { loader.refresh(); load(); refreshProjects(); }

  onMount(() => {
    load();
    const t = setInterval(() => { if (!document.hidden) load.tick(); }, 15000);
    return () => { clearInterval(t); loader.stop(); };
  });
  // A project created or enrolled here (or elsewhere) changes the controller list: read the summary again.
  $effect(() => { ui.projects?.length; untrack(() => { if (summary !== null || sumErr) load(); }); });
  $effect(() => { if (ui.createOpen) { createOpen = true; ui.createOpen = false; } });
  $effect(() => { if (loaded && !rows.length) untrack(() => { createOpen = true; }); });

  function openBoard(r, status = '') {
    openProject(r.id, r.name);
    if (status) ui.filters = {...ui.filters, status: [status], showArchived: status === 'archived' ? true : ui.filters.showArchived};
    ui.view = 'board';
  }
  // 2.03: the create form is below every project. Add project, at the top of the list, opens it and focuses its first field.
  function addProject() { createOpen = true; revealEditor('pj-create'); }
  function rowClick(e, r) { if (e.target.closest('button, a, input, select, label, summary')) return; openBoard(r); }
  const n = v => (v === null || v === undefined ? 'unknown' : String(v));
  const label = r => r.name || shortId(r.id);
</script>

<div class="stack" data-projects>
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Projects</h2><InfoNote topic="the Projects page">Every project the controller knows, with its cards, sessions, requests that wait for you and the cost of the last 7 days. Choose a project to open its board; a status chip opens the board with only that status. Counts the controller could not read show as <b>unknown</b>, never as 0.</InfoNote></div>

  <section class="panel" aria-labelledby="pj-h">
    <header><h2 id="pj-h">All projects {#if loaded}<span class="count">{shown.length !== rows.length ? `${shown.length} of ${rows.length}` : rows.length}</span>{/if}</h2>
      <div class="cluster"><button class="btn small" onclick={refresh} disabled={ui.busy}>Refresh</button>
        <button type="button" class="btn small primary" aria-controls="pj-create" onclick={addProject} data-pj-add>Add project</button></div></header>
    <div class="toolbar pj-filters">
      <label class="field pj-search"><span>Search</span><input id="pj-q" type="search" bind:value={q} placeholder="Name, folder, branch or id" autocomplete="off" spellcheck="false"></label>
      <div class="field"><span id="pj-sort-l">Sort</span><div class="seg scroll" role="group" aria-labelledby="pj-sort-l" data-pj-sort>
        {#each SORTS as [id, l] (id)}<button type="button" aria-pressed={sort === id} onclick={() => (sort = id)}>{l}</button>{/each}</div></div>
      <div class="field"><span id="pj-show-l">Show <InfoNote topic="archived projects">The controller has no project archive. Archive here only hides a project in this browser; nothing changes on the controller.</InfoNote></span><div class="seg scroll" role="group" aria-labelledby="pj-show-l" data-pj-show>
        {#each SHOW as [id, l] (id)}<button type="button" aria-pressed={show === id} onclick={() => (show = id)}>{l}{#if id === 'archived'}<span class="count">{archivedCount}</span>{/if}</button>{/each}</div></div>
    </div>
    <div class="body">
      {#if sumAbsent}<p class="note warn" role="status" data-pj-absent>This controller has no project summary (GET /api/projects/summary answers 404). Names and folders come from the project list; every count is unknown.</p>{/if}
      {#if sumErr}<div class="note bad" role="alert" data-pj-error><p>Could not read the project summary: {sumErr}</p><button type="button" class="btn small" onclick={load}>Retry</button></div>{/if}
      {#if !loaded && !sumErr}<PanelSkeleton label="Loading projects..." />
      {:else if loaded && !rows.length}<div class="empty left" data-pj-empty><StateArt name="beacon" /><h3>No projects yet</h3><p>Choose New to start a project or Import to use an existing one.</p></div>
      {:else if loaded && !shown.length}<div class="empty left" data-pj-nomatch><StateArt name="search" /><h3>No project matches</h3><p>{show === 'archived' && !archivedCount ? 'No project is archived in this browser.' : 'Change the search or choose All.'}</p>
        {#if q}<button type="button" class="btn small" onclick={() => (q = '')}>Clear the search</button>{/if}</div>
      {:else if loaded}
        <ul class="plain pj-list divided-list" aria-label="Projects" bind:this={listEl}>
          {#each shown as r (r.id)}
            {@const c = costOf(costs[r.id])}{@const sb = sandboxText(r.sandbox)}
            <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
            <li class="item-card pj-row" class:cur={r.id === ui.project} data-project-row={r.id} use:visible={r.id} onclick={e => rowClick(e, r)}>
              <div class="between pj-top">
                <div class="grow">
                  <button type="button" class="cell-title pj-name" data-open-project aria-label="Open {label(r)} on the board" onclick={() => openBoard(r)}>{label(r)}</button>
                  <span class="cell-sub mono wrap-any" title={locations.get(r.id) ?? r.directory ?? ''}>{locations.has(r.id) ? `SSH ${shortPath(locations.get(r.id), 60)}` : r.directory ? shortPath(r.directory, 60) : r.fallback ? 'folder unknown' : 'no directory'}</span>
                </div>
                <span class="badges">
                  {#if r.id === ui.project}<span class="badge" data-tone="info"><span class="shape" aria-hidden="true"></span>Current</span>{/if}
                  {#if r.archived}<span class="badge plain">archived here</span>{/if}
                  {#if r.repo}<span class="badge plain wrap" data-pj-branch title="Branch of the checkout">{r.repo.branch ?? 'detached HEAD'}</span>
                    {#if r.repo.dirty === true}<span class="badge" data-tone="warn" data-pj-dirty title="{r.repo.changed ?? 'Some'} changed files"><span class="shape" aria-hidden="true"></span>dirty{r.repo.changed ? ` · ${r.repo.changed}` : ''}</span>
                    {:else if r.repo.dirty === false}<span class="badge" data-tone="ok" data-pj-clean><span class="shape" aria-hidden="true"></span>clean</span>{/if}
                  {:else if r.directory}<span class="badge" data-tone="unknown" data-pj-repo-unknown title={r.repoError ?? ''}><span class="shape" aria-hidden="true"></span>repo unknown</span>{/if}
                </span>
              </div>
              {#if r.gitUrl}<p class="faint xs wrap-any">{remoteLabel(r.gitUrl)}</p>{/if}
              <div class="badges pj-chips" data-pj-counts>
                {#if r.counts === null}<span class="faint xs">Cards: unknown{r.errors.cards ? ` (${r.errors.cards})` : ''}</span>
                {:else if !r.counts.length}<span class="faint xs">No cards</span>
                {:else}{#each r.counts as k (k.status)}<button type="button" class="badge pj-chip" data-status={k.status} aria-label="{k.n} {k.status}: open the board filtered by {k.status}" onclick={() => openBoard(r, k.status)}><span class="shape" aria-hidden="true"></span>{k.status} <span class="num">{k.n}</span></button>{/each}{/if}
              </div>
              <dl class="kv small-kv pj-facts">
                <dt>Running</dt><dd class="num" data-pj-running>{n(r.running)}</dd>
                <dt>Stalled</dt><dd class="num" data-pj-stalled class:warn-t={r.stalled > 0}>{n(r.stalled)}</dd>
                <dt>Active sessions</dt><dd class="num" data-pj-sessions>{n(r.sessionsActive)}</dd>
                <dt>Waiting for you</dt><dd class="num" data-pj-interactions class:warn-t={r.interactionsPending > 0}>{n(r.interactionsPending)}</dd>
                <dt>Last activity</dt><dd data-pj-activity>{#if r.lastActivity}<time datetime={r.lastActivity} title={clock(r.lastActivity)}>{relTime(r.lastActivity, ui.now)}</time>{:else}<span class="faint">{r.fallback ? 'unknown' : 'none recorded'}</span>{/if}</dd>
                <dt>7-day cost</dt><dd data-pj-cost data-state={c.state} title={c.error ?? ''}>{#if c.state === 'loading'}<span class="faint">loading...</span>{:else if c.state === 'error'}<span class="warn-t">unavailable</span>{:else}{c.text}{#if c.requests}{' '}<span class="faint xs">· {c.requests} {c.requests === 1 ? 'request' : 'requests'}</span>{/if}{/if}</dd>
                <dt>Saved sandbox</dt><dd data-pj-sandbox>{#if sb}{sb.mode} · {sb.net}
                  {#if sb.detail}<div>{sb.detail}</div>{/if}
                {:else}<span class="faint">unknown</span>{/if}</dd>
              </dl>
              {#if Object.keys(r.errors).filter(k => k !== 'repo' && k !== 'cards').length}<p class="hint xs warn-t" data-pj-part-errors>Not read: {Object.entries(r.errors).filter(([k]) => k !== 'repo' && k !== 'cards').map(([k, v]) => `${k} (${v})`).join('; ')}</p>{/if}
              <div class="cluster row-acts">
                <button type="button" class="btn small primary" onclick={() => openBoard(r)}>Open board</button>
                <button type="button" class="btn small" onclick={() => (mapProject = r)}>Repository map</button>
                <button type="button" class="btn small ghost" aria-label="{r.archived ? 'Restore' : 'Archive'} project {label(r)} in this browser" title="Saved in this browser only" onclick={() => (ui.archivedProjects = toggleArchived(ui.archivedProjects, r.id))}>{r.archived ? 'Restore' : 'Archive'}</button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  <section class="panel" id="pj-create" aria-labelledby="pj-create-h" data-pj-create>
    <header><h2 id="pj-create-h">Create or import a project</h2></header>
    <div class="body">
      <details class="disclosure flat" bind:open={createOpen}>
        <summary id="proj-create-summary">{createOpen ? 'Hide the form' : 'Show the form'}</summary>
        <div class="dbody"><ProjectEnroll active={createOpen} /></div>
      </details>
    </div>
  </section>
</div>

{#if mapProject}<ProjectRepoMap project={mapProject.id} label={label(mapProject)} now={ui.now} onclose={() => (mapProject = null)} />{/if}

<style>
  /* The counts list sits one stack step below the status chips. */
  .pj-chips + .pj-facts { margin-top: var(--s-2); }
</style>
