<script>
  import ProjectLocation from './ProjectLocation.svelte';
  import ProjectEnroll from './ProjectEnroll.svelte';
  import {ui, cards, openProject, closeProject, selectCard, projectRows} from '../lib/store.svelte.js';
  import {shortId, relTime, liveSession, shortPath, remoteLabel} from '../lib/format.js';
  const inWork = $derived(cards().filter(c => ['running', 'review', 'blocked', 'paused'].includes(c.status)));
  const live = $derived((ui.sessions ?? []).filter(liveSession));
  const railSessions = $derived([...(ui.sessions ?? [])].filter(s => !ui.archived.includes(s.id))
    .sort((a, b) => (ui.pinned.includes(b.id) - ui.pinned.includes(a.id)) || (liveSession(b) - liveSession(a)) || String(b.updated_at).localeCompare(String(a.updated_at))).slice(0, 8));
  const label = r => r.name || shortId(r.id);
  const plist = $derived(projectRows());
  const current = $derived(plist.rows.find(r => r.id === ui.project));
  function openWork(id) { ui.view = 'board'; selectCard(id); ui.rail = false; }
  function openSession(id) { ui.view = 'sessions'; ui.session = id; ui.rail = false; }
</script>

<nav class="rail" class:open={ui.rail} aria-label="Workspace">
  <section class="panel" aria-labelledby="rail-projects">
    <header><h2 id="rail-projects" class="eyebrow">Projects</h2></header>
    <div class="body">
      {#if ui.projectsError}
        <p class="note bad" role="alert">Could not read projects from the controller: {ui.projectsError}{plist.source === 'browser' ? ' Showing projects remembered in this browser instead.' : ' Showing the last list received.'}</p>
      {:else if ui.projects === null}<p class="hint" style="padding: var(--s-2)">Loading projects...</p>{/if}
      {#if plist.rows.length}
        <ul class="plain">
          {#each plist.rows as r (r.id)}
            <li><button class="rail-item two" aria-current={r.id === ui.project ? 'true' : undefined} onclick={() => openProject(r.id, r.name)}
              title={`${r.id}${r.directory ? '\n' + r.directory : '\nno directory enrolled'}${r.git_url ? '\n' + remoteLabel(r.git_url) : ''}`}>
              <span class="grow"><span class="truncate block">{label(r)}</span>
                <span class="faint xs truncate block mono">{r.directory ? shortPath(r.directory, 28) : plist.source === 'controller' ? 'no directory' : 'location unknown'}</span></span>
              {#if r.name}<code class="faint xs">{shortId(r.id)}</code>{/if}
            </button></li>
          {/each}
        </ul>
      {:else if plist.source === 'controller'}<p class="hint" style="padding: var(--s-2)">The controller has no projects yet. Create one below.</p>{/if}
      <details class="mini">
        <summary>Create, enroll or clone</summary>
        <ProjectEnroll />
      </details>
    </div>
  </section>

  {#if ui.project}
    <section class="panel" aria-labelledby="rail-loc">
      <header><h2 id="rail-loc" class="eyebrow">Location</h2><button class="btn small ghost" onclick={() => { ui.view = 'settings'; ui.cc = 'location'; ui.rail = false; }}>Details</button></header>
      <div class="body"><div style="padding: var(--s-2)"><ProjectLocation project={current} short /></div></div>
    </section>
  {/if}

  <section class="panel" aria-labelledby="rail-work">
    <header><h2 id="rail-work" class="eyebrow">In work {#if ui.project}<span class="count">{inWork.length}</span>{/if}</h2></header>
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
              <span class="grow"><span class="truncate block">{#if ui.pinned.includes(s.id)}<span class="pinmark" title="Pinned in this browser">Pinned</span>{' '}{/if}{s.goal || s.agent}</span><span class="faint xs">{s.agent} | {s.status} | {relTime(s.updated_at, ui.now)}</span></span>
            </button></li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  <div class="rail-tools show-s" role="group" aria-label="Interface tools">
    <div class="seg" role="group" aria-label="Theme">
      <button aria-pressed={ui.theme === 'dark'} onclick={() => (ui.theme = 'dark')}>Dark</button>
      <button aria-pressed={ui.theme === 'light'} onclick={() => (ui.theme = 'light')}>Light</button>
    </div>
    <button class="btn small" onclick={() => { ui.rail = false; ui.palette = true; }}>Commands</button>
  </div>
  {#if ui.project}<div><button class="btn small ghost" onclick={closeProject}>Close project</button></div>{/if}
</nav>
