<script>
  import ProjectLocation from './ProjectLocation.svelte';
  import Readiness from './Readiness.svelte';
  import RailNav from './RailNav.svelte';
  import Dialog from './Dialog.svelte';
  import {ui, cards, dispatchTick, projectFocusTarget, openProject, closeProject, selectCard, projectRows, activeTheme, themePair, useMode} from '../lib/store.svelte.js';
  import {tick} from 'svelte';
  import {shortId, relTime, liveSession, shortPath, remoteLabel, filterProjects} from '../lib/format.js';
  // `inert`: App sets it while the inspector is a full-screen sheet (760px and narrower).
  let {inert = false, narrow} = $props();
  const inWork = $derived(cards().filter(c => ['running', 'review', 'blocked', 'paused'].includes(c.status)));
  const live = $derived((ui.sessions ?? []).filter(liveSession));
  const railSessions = $derived([...(ui.sessions ?? [])].filter(s => !ui.archived.includes(s.id))
    .sort((a, b) => (ui.pinned.includes(b.id) - ui.pinned.includes(a.id)) || (liveSession(b) - liveSession(a)) || String(b.updated_at).localeCompare(String(a.updated_at))).slice(0, 8));
  const label = r => r.name || shortId(r.id);
  // SH-13: macOS uses Command+K (App.svelte accepts Ctrl and Meta).
  const mac = typeof navigator !== 'undefined' && /mac/i.test(navigator.userAgentData?.platform ?? navigator.platform ?? '');
  // Views that show NoProject, with its full Get started list, while no project is open.
  const NO_PROJECT_VIEWS = new Set(['board', 'chat', 'queue', 'activity', 'recipes', 'hosts', 'files', 'git', 'gitlab', 'knowledge', 'plans', 'conversations', 'workstations']);
  const plist = $derived(projectRows());
  const current = $derived(ui.projects?.find(r => r.id === ui.project));
  let pq = $state(''), railEl = $state(), listEl = $state(), opened = false;
  const shownProjects = $derived(filterProjects(plist.rows, pq));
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
  function closeSwitcher() { ui.projectSwitcher = false; pq = ''; }
  function choose(r) { openProject(r.id, r.name); closeSwitcher(); }
  function allProjects() { closeSwitcher(); ui.view = 'projects'; ui.rail = false; if (Array.isArray(ui.projects) && !ui.projects.length) ui.createOpen = true; }
  function openWork(id) { ui.view = 'board'; selectCard(id); ui.rail = false; }
  function openSession(id) { ui.view = 'sessions'; ui.session = id; ui.rail = false; }
</script>

{#snippet projects()}
  <section class="panel" aria-labelledby="rail-projects">
    <header><h2 id="rail-projects" class="eyebrow">Projects {#if plist.rows.length}<span class="count">{pq.trim() ? `${shownProjects.length} of ${plist.rows.length}` : plist.rows.length}</span>{/if}</h2>
      <button id="rail-all-projects" data-autofocus={!plist.rows.length ? '' : undefined} class="btn small ghost" aria-current={ui.view === 'projects' ? 'page' : undefined} onclick={allProjects}>All projects</button></header>
    <div class="body">
      {#if ui.projectsError}
        <p class="note bad" role="alert">Could not read projects from the controller: {ui.projectsError}{plist.source === 'browser' ? ' Showing projects remembered in this browser instead.' : ' Showing the last list received.'}</p>
      {:else if ui.projects === null}<p class="hint" style="padding: var(--s-2)">Loading projects...</p>{/if}
      {#if plist.rows.length}
        <label class="search rail-search"><span class="sr">Search projects</span>
          <input id="rail-project-search" data-autofocus type="search" bind:value={pq} placeholder="Search projects" autocomplete="off" spellcheck="false" aria-controls="rail-project-list" onkeydown={searchKeys}></label>
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <ul class="plain proj-list" id="rail-project-list" aria-label="Projects" bind:this={listEl} onkeydown={projectKeys}>
          {#each shownProjects as r (r.id)}
            <li><button class="proj-item" data-project={r.id} aria-current={r.id === ui.project ? 'true' : undefined} tabindex={r.id === tabStop ? 0 : -1} onclick={() => choose(r)}
              title={`${r.id}${r.directory ? '\n' + r.directory : '\nno directory enrolled'}${r.git_url ? '\n' + remoteLabel(r.git_url) : ''}`}>
              <span class="pi-top"><span class="pi-name">{label(r)}</span>{#if r.id === ui.project}<span class="badge pi-cur" data-tone="info"><span class="shape" aria-hidden="true"></span>Current</span>{/if}</span>
              <span class="pi-sub truncate"><code>{shortId(r.id)}</code> <span class="mono">{r.directory ? shortPath(r.directory, 30) : plist.source === 'controller' ? 'no directory' : 'location unknown'}</span></span>
              {#if r.git_url}<span class="pi-sub truncate">{remoteLabel(r.git_url)}</span>{/if}
            </button></li>
          {:else}<li class="hint" style="padding: var(--s-2)">No project matches "{pq}". <button class="link" onclick={() => (pq = '')}>Clear the search</button></li>{/each}
        </ul>
      {:else if plist.source === 'controller'}<p class="hint" style="padding: var(--s-2)">The controller has no projects yet. Create one on the Projects page: choose All projects.</p>{/if}
    </div>
  </section>
{/snippet}

{#if ui.projectSwitcher}
  <Dialog title="Switch project" onclose={closeSwitcher}>{@render projects()}</Dialog>
{/if}
<nav class="rail" id="workspace" class:open={ui.rail} aria-label="Workspace" bind:this={railEl} {inert}>
  <div class="rail-close show-s"><button type="button" class="btn small ghost" onclick={() => (ui.rail = false)} data-rail-close>Close navigation</button></div>
  <RailNav {narrow} compact={ui.iconsOnly && !narrow} />
  {#if !ui.projectSwitcher}{@render projects()}{/if}

  <!-- SH-9: below Projects, so the project list stays near the top; not shown while the main panel already shows the full list (NoProject). -->
  {#if !(!ui.project && NO_PROJECT_VIEWS.has(ui.view))}<Readiness variant="card" />{/if}

  {#if ui.project}
    <section class="panel" aria-labelledby="rail-loc">
      <header><h2 id="rail-loc" class="eyebrow">Location</h2><button class="btn small ghost" onclick={() => { ui.view = 'settings'; ui.cc = 'location'; ui.rail = false; }}>Details</button></header>
      <div class="body"><div style="padding: var(--s-2)"><ProjectLocation project={current} short /></div></div>
    </section>
  {/if}

  <section class="panel" aria-labelledby="rail-work">
    <header><h2 id="rail-work" class="eyebrow">In work {#if ui.project}<span class="count">{inWork.length}</span>{/if}</h2>
      <button class="btn small primary" disabled={ui.busy || !ui.project} onclick={() => { dispatchTick(); ui.rail = false; }} title="Start agent runs for eligible cards in this project">Dispatch</button></header>
    <div class="body">
      {#if !ui.project}<p class="hint" style="padding: var(--s-2)">Open a project to see running cards.</p>
      {:else if !ui.board}<p class="hint" style="padding: var(--s-2)">Loading...</p>
      {:else if !inWork.length}<p class="hint" style="padding: var(--s-2)">No running, review, blocked or paused cards.</p>
      {:else}
        <ul class="plain">
          {#each inWork as c (c.id)}
            <li><button class="rail-item" aria-current={c.id === ui.selected ? 'true' : undefined} onclick={() => openWork(c.id)} data-status={c.status}>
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
    <button class="btn small ghost" onclick={() => { ui.rail = false; ui.palette = true; }} aria-keyshortcuts={mac ? 'Meta+K' : 'Control+K'} title="Open the command palette ({mac ? 'Command+K' : 'Ctrl+K'})">Commands <kbd>{mac ? '\u2318K' : 'Ctrl K'}</kbd></button>
    {#if ui.project}<button class="btn small ghost" onclick={closeProject}>Close project</button>{/if}
  </div>
</nav>
