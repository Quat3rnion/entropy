<script>
  import Readiness from './Readiness.svelte';
  import RailNav from './RailNav.svelte';
  import Dialog from './Dialog.svelte';
  import {ui, cards, dispatchTick, projectFocusTarget, openProject, closeProject, selectCard, projectRows, activeTheme, themePair, useMode, projectLabel} from '../lib/store.svelte.js';
  import {tick} from 'svelte';
  import {shortId, relTime, liveSession, shortPath, remoteLabel, filterProjects} from '../lib/format.js';
  // `inert`: App sets it while the inspector is a full-screen sheet (760px and narrower).
  let {inert = false, narrow} = $props();
  const inWork = $derived(cards().filter(c => ['running', 'review', 'blocked', 'paused'].includes(c.status)));
  const pageSize = 30;
  let workPage = $state(0);
  const lastPage = $derived(Math.max(0, Math.ceil(inWork.length / pageSize) - 1));
  const start = $derived(Math.min(workPage, lastPage) * pageSize);
  const workRows = $derived(inWork.slice(start, start + pageSize));
  $effect(() => { ui.project; workPage = 0; });
  $effect(() => { if (workPage > lastPage) workPage = lastPage; });
  const live = $derived((ui.sessions ?? []).filter(liveSession));
  const railSessions = $derived([...(ui.sessions ?? [])].filter(s => !ui.archived.includes(s.id))
    .sort((a, b) => (ui.pinned.includes(b.id) - ui.pinned.includes(a.id)) || (liveSession(b) - liveSession(a)) || String(b.updated_at).localeCompare(String(a.updated_at))).slice(0, 8));
  const label = r => r.name || shortId(r.id);
  // SH-13: macOS uses Command+K (App.svelte accepts Ctrl and Meta).
  const mac = typeof navigator !== 'undefined' && /mac/i.test(navigator.userAgentData?.platform ?? navigator.platform ?? '');
  // Views that show NoProject, with its full Get started list, while no project is open.
  const NO_PROJECT_VIEWS = new Set(['board', 'chat', 'queue', 'activity', 'recipes', 'hosts', 'files', 'terminal', 'git', 'gitlab', 'knowledge', 'plans', 'conversations', 'workstations']);
  const plist = $derived(projectRows());
  let pq = $state(''), showArchived = $state(false), railEl = $state(), listEl = $state(), opened = false;
  const archivedCount = $derived(plist.rows.filter(r => ui.archivedProjects.includes(r.id)).length);
  const visibleProjects = $derived(showArchived ? plist.rows : plist.rows.filter(r => !ui.archivedProjects.includes(r.id) || r.id === ui.project));
  const shownProjects = $derived(filterProjects(visibleProjects, pq));
  const tabStop = $derived(shownProjects.some(r => r.id === ui.project) ? ui.project : shownProjects[0]?.id);
  function projectKeys(e) {
    const items = [...listEl.querySelectorAll('.proj-item')], i = items.indexOf(document.activeElement);
    const to = {ArrowDown: Math.min(items.length - 1, i + 1), ArrowUp: i - 1, Home: 0, End: items.length - 1}[e.key];
    if (to === undefined || i < 0) return;
    e.preventDefault();
    if (to < 0) document.getElementById('rail-project-search').focus(); else items[to].focus();
  }
  function searchKeys(e) {
    if (e.key === 'ArrowDown') { e.preventDefault(); listEl.querySelector('.proj-item')?.focus(); }
    else if (e.key === 'Enter' && !e.isComposing && shownProjects.length) { e.preventDefault(); choose(shownProjects[0]); }
    else if (e.key === 'Escape' && pq) { e.preventDefault(); e.stopPropagation(); pq = ''; }
  }
  // Below 761px the rail is a sheet. Wait for the rest of the shell to stop being inert before returning focus.
  $effect(() => {
    if (ui.rail) { opened = true; tick().then(() => setTimeout(() => { if (ui.rail && !railEl?.contains(document.activeElement)) (railEl.querySelector('.rn-item[tabindex="0"]') ?? railEl.querySelector('.rn-h') ?? projectFocusTarget())?.focus(); }, 200)); }
    else if (opened) { opened = false; if (railEl?.contains(document.activeElement) || document.activeElement === document.body) tick().then(() => document.querySelector('.foot .menu')?.focus()); }
  });
  // M7.36: create, enroll and clone live on the Projects page; the rail links there.
  function closeSwitcher() { ui.projectSwitcher = false; pq = ''; showArchived = false; }
  function choose(r) { openProject(r.id, r.name); closeSwitcher(); }
  function allProjects() { closeSwitcher(); ui.view = 'projects'; ui.rail = false; if (Array.isArray(ui.projects) && !ui.projects.length) ui.createOpen = true; }
  function openWork(id) { ui.view = 'board'; selectCard(id); ui.rail = false; }
  function openSession(id) { ui.view = 'sessions'; ui.session = id; ui.rail = false; }
  // 2.13: icons-only hides the rail panels, so the project actions get their own icon group there.
  const compact = $derived(ui.iconsOnly && !narrow);
  // Closing the project removes its button. Focus goes to the project switcher: the header one when the rail list is hidden.
  function close() {
    if (closeProject() === false) return;
    tick().then(() => (compact ? document.querySelector('.proj-now') : projectFocusTarget())?.focus());
  }
  // 2.13: below 761px the menu is a sheet taller than the screen. A cue at its bottom says more is below until the end is in view.
  let more = $state(false);
  $effect(() => {
    const el = railEl;
    if (!narrow || !ui.rail || !el) { more = false; return; }
    const check = () => (more = el.scrollTop + el.clientHeight < el.scrollHeight - 8);
    check();
    el.addEventListener('scroll', check, {passive: true});
    const ro = new ResizeObserver(check); ro.observe(el); for (const c of el.children) ro.observe(c);
    return () => { el.removeEventListener('scroll', check); ro.disconnect(); };
  });
</script>

{#snippet icon(d)}<svg width="18" height="18" viewBox="0 0 20 20" aria-hidden="true" focusable="false" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path {d} /></svg>{/snippet}

{#snippet projects()}
  <div class="stack tight" aria-labelledby="rail-projects">
    <div class="between">
      <span id="rail-projects" class="eyebrow">Projects {#if visibleProjects.length}<span class="count">{pq.trim() ? `${shownProjects.length} of ${visibleProjects.length}` : visibleProjects.length}</span>{/if}</span>
      <span class="cluster">
        {#if archivedCount}<button type="button" class="btn small ghost" aria-pressed={showArchived} onclick={() => (showArchived = !showArchived)}>{showArchived ? 'Hide archived' : `Show ${archivedCount} archived`}</button>{/if}
        <button id="rail-all-projects" data-autofocus={!visibleProjects.length ? '' : undefined} class="btn small ghost" aria-current={ui.view === 'projects' ? 'page' : undefined} onclick={allProjects}>All projects</button>
      </span>
    </div>
    {#if ui.projectsError}
      <p class="note bad" role="alert">Could not read projects from the controller: {ui.projectsError}{plist.source === 'browser' ? ' Showing projects remembered in this browser instead.' : ' Showing the last list received.'}</p>
    {:else if ui.projects === null}<p class="hint" style="padding: var(--s-2)">Loading projects...</p>{/if}
    {#if visibleProjects.length}
      <label class="search rail-search"><span class="sr">Search projects</span>
        <input id="rail-project-search" data-autofocus type="search" bind:value={pq} placeholder="Search projects" autocomplete="off" spellcheck="false" aria-controls="rail-project-list" onkeydown={searchKeys}></label>
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <ul class="plain proj-list" id="rail-project-list" aria-label="Projects" bind:this={listEl} onkeydown={projectKeys}>
        {#each shownProjects as r (r.id)}
          {@const folder = r.ssh_location?.directory ?? r.directory}
          <li><button class="proj-item" data-project={r.id} aria-current={r.id === ui.project ? 'true' : undefined} tabindex={r.id === tabStop ? 0 : -1} onclick={() => choose(r)}
            title={`${r.id}${folder ? '\n' + folder : '\nno directory'}${r.git_url ? '\n' + remoteLabel(r.git_url) : ''}`}>
            <span class="pi-top"><span class="pi-name">{label(r)}</span>{#if r.id === ui.project}<span class="badge pi-cur" data-tone="info"><span class="shape" aria-hidden="true"></span>Current</span>{/if}{#if ui.archivedProjects.includes(r.id)}<span class="badge plain xs">archived</span>{/if}</span>
            <span class="pi-sub truncate"><code>{shortId(r.id)}</code> <span class="mono">{r.ssh_location ? 'SSH ' : ''}{folder ? shortPath(folder, 30) : plist.source === 'controller' ? 'no directory' : 'location unknown'}</span></span>
            {#if r.git_url}<span class="pi-sub truncate">{remoteLabel(r.git_url)}</span>{/if}
          </button></li>
        {:else}<li class="hint" style="padding: var(--s-2)">No project matches "{pq}". <button class="link" onclick={() => (pq = '')}>Clear the search</button></li>{/each}
      </ul>
    {:else if plist.source === 'controller'}<p class="hint" style="padding: var(--s-2)">The controller has no projects yet. Choose All projects, then New or Import.</p>{/if}
  </div>
{/snippet}

{#if ui.projectSwitcher}
  <Dialog title="Switch project" onclose={closeSwitcher}>{@render projects()}</Dialog>
{/if}
<aside class="rail" id="workspace" class:open={ui.rail} aria-label="Workspace" bind:this={railEl} {inert}>
  <div class="rail-close show-s"><button type="button" class="btn small ghost" onclick={() => (ui.rail = false)} data-rail-close>Close navigation</button></div>
  <RailNav {narrow} {compact} />
  {#if compact}
    <div class="rail-actions" role="group" aria-label="Project actions">
      <button type="button" class="btn small ghost icon" aria-label="Dispatch" disabled={ui.busy || !ui.project} onclick={dispatchTick}
        title={ui.project ? 'Dispatch: start agent runs for eligible cards in this project' : 'Dispatch: open a project first'}>{@render icon('M6 4l10 6-10 6z')}</button>
      <button type="button" class="btn small ghost icon" aria-label="Commands" aria-keyshortcuts={mac ? 'Meta+K' : 'Control+K'} onclick={() => (ui.palette = true)}
        title="Commands: open the command palette ({mac ? 'Command+K' : 'Ctrl+K'})">{@render icon('M3 5h14v10H3z M6 8.5h.01 M10 8.5h.01 M14 8.5h.01 M6.5 12h7')}</button>
      {#if ui.project}<button type="button" class="btn small ghost icon" aria-label="Close project" onclick={close}
        title="Close project {projectLabel(ui.project)}">{@render icon('M2 5h6l2 2h8v10H2z M8 10l4 4 M12 10l-4 4')}</button>{/if}
    </div>
  {/if}

  <!-- SH-9: not shown while the main panel already shows the full list (NoProject). -->
  {#if !(!ui.project && NO_PROJECT_VIEWS.has(ui.view))}<Readiness variant="card" />{/if}

  <section class="panel" aria-labelledby="rail-work">
    <header><h2 id="rail-work" class="eyebrow">In work {#if ui.project}<span class="count">{inWork.length}</span>{/if}</h2>
      <button class="btn small primary" disabled={ui.busy || !ui.project} onclick={() => { dispatchTick(); ui.rail = false; }} title="Start agent runs for eligible cards in this project">Dispatch</button></header>
    <div class="body">
      {#if !ui.project}<p class="hint" style="padding: var(--s-2)">Open a project to see running cards.</p>
      {:else if !ui.board}<p class="hint" style="padding: var(--s-2)">Loading...</p>
      {:else if !inWork.length}<p class="hint" style="padding: var(--s-2)">No running, review, blocked or paused cards.</p>
      {:else}
        {#if lastPage}
          <div class="work-pages" role="group" aria-label="In work pages">
            <button class="btn small ghost" data-work-prev aria-label="Previous in work cards" disabled={!start} onclick={() => workPage--}>Previous</button>
            <span class="xs" role="status">{start + 1}–{start + workRows.length} of {inWork.length}</span>
            <button class="btn small ghost" data-work-next aria-label="Next in work cards" disabled={workPage >= lastPage} onclick={() => workPage++}>Next</button>
          </div>
        {/if}
        <ul class="plain">
          {#each workRows as c, i (c.id)}
            <li aria-posinset={start + i + 1} aria-setsize={inWork.length}><button class="rail-item" aria-current={c.id === ui.selected ? 'true' : undefined} onclick={() => openWork(c.id)} data-status={c.status}>
              <span class="shape" aria-hidden="true"></span><span class="grow truncate">{c.title}</span><span class="faint xs">{c.status}</span>
            </button></li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="rail-sessions">
    <header><h2 id="rail-sessions" class="eyebrow">Sessions {#if ui.sessions}<span class="count">{live.length} live</span>{/if}</h2></header>
    <div class="body">
      {#if ui.sessionsError}<p class="hint err" style="padding: var(--s-2)">{ui.sessionsError}</p>
      {:else if !ui.sessions}<p class="hint" style="padding: var(--s-2)">Loading...</p>
      {:else if !ui.sessions.length}<p class="hint" style="padding: var(--s-2)">No sessions recorded.</p>
      {:else}
        <ul class="plain">
          {#each railSessions as s (s.id)}
            <li><button class="rail-item two" aria-current={s.id === ui.session && ui.view === 'sessions' ? 'true' : undefined} onclick={() => openSession(s.id)} data-session={s.status}>
              <span class="shape" aria-hidden="true"></span>
              <span class="grow"><span class="truncate block">{#if ui.pinned.includes(s.id)}<span class="pinmark" title="Pinned in this browser">Pinned</span>{' '}{/if}{s.title || s.goal || s.agent}</span><span class="faint xs">{s.agent} | {s.status} | {relTime(s.updated_at, ui.now)}</span></span>
            </button></li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  <div class="rail-tools show-s" role="group" aria-label="Interface tools">
    <div class="seg" role="group" aria-label="Theme">
      <button aria-pressed={activeTheme().mode === 'dark'} onclick={() => useMode('dark')} title="Use {themePair().dark.name}">Dark</button>
      <button aria-pressed={activeTheme().mode === 'light'} onclick={() => useMode('light')} title="Use {themePair().light.name}">Light</button>
    </div>
  </div>
  <div class="cluster rail-foot">
    <button class="btn small ghost show-s" onclick={() => { ui.rail = false; ui.palette = true; }} aria-keyshortcuts={mac ? 'Meta+K' : 'Control+K'} title="Open the command palette ({mac ? 'Command+K' : 'Ctrl+K'})">Commands <kbd>{mac ? '\u2318K' : 'Ctrl K'}</kbd></button>
    {#if ui.project}<button class="btn small ghost" onclick={close}>Close project</button>{/if}
  </div>
  {#if narrow}<div class="rail-cue" data-rail-cue={more ? 'on' : 'off'} aria-hidden="true"><span>More below{@render icon('m5 8 5 5 5-5')}</span></div>{/if}
</aside>

<style>
  .work-pages { display: flex; align-items: center; justify-content: space-between; gap: var(--s-1); }
  .work-pages .btn { padding-inline: var(--s-1); }
  .work-pages .xs { text-align: center; font-variant-numeric: tabular-nums; }
  /* Icons only: style.css hides every rail child but the view list; these keep the project actions (2.13). */
  /* Sticky at the bottom edge, with bottom padding on the nav so the last icon is never clipped behind the sticky bar. */
  :global(.app.icons-only) .rail > :global(.rail-nav) { padding-bottom: 116px; }
  :global(.app.icons-only) .rail > .rail-actions { display: flex; flex-direction: column; align-items: center; gap: var(--s-1); position: sticky; bottom: calc(-1 * var(--s-3)); z-index: var(--z-sticky);
    margin: 0 calc(-1 * var(--s-2)) calc(-1 * var(--s-3)); padding: var(--s-2) var(--s-2) var(--s-3); border-top: 1px solid var(--line); background: var(--bg); }
  .rail-actions .btn { width: 100%; min-height: var(--ctl); padding: 0; color: var(--text-2); }
  .rail-actions .btn:hover:not(:disabled) { color: var(--text); background: var(--surface-2); }
  /* Phone menu: a zero-height sticky line at the end of the sheet. Its label hangs above it, pinned to the bottom edge while more is below. */
  .rail-cue { position: sticky; bottom: calc(-1 * var(--s-3)); height: 0; margin-top: calc(-1 * var(--s-3)); pointer-events: none; }
  .rail-cue > span { position: absolute; left: calc(-1 * var(--s-3)); right: calc(-1 * var(--s-3)); bottom: 0; display: flex; align-items: flex-end; justify-content: center; gap: var(--s-1);
    height: calc(var(--s-6) + var(--s-3)); padding-bottom: var(--s-2); background: linear-gradient(to bottom, transparent, var(--surface) 60%);
    color: var(--text-2); font-size: var(--fs-xs); font-weight: 600; opacity: 0; visibility: hidden; transition: opacity 150ms var(--ease), visibility 0s 150ms; }
  .rail-cue[data-rail-cue='on'] > span { opacity: 1; visibility: visible; transition: opacity 150ms var(--ease); }
  .rail-cue svg { width: 14px; height: 14px; }
</style>
