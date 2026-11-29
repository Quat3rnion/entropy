<script>
  import {ui, cards, openProject, closeProject, createProject, selectCard, projectRows} from '../lib/store.svelte.js';
  import {shortId, relTime} from '../lib/format.js';
  let idInput = $state(''), name = $state('');
  const inWork = $derived(cards().filter(c => ['running', 'review', 'blocked', 'paused'].includes(c.status)));
  const live = $derived((ui.sessions ?? []).filter(s => s.status === 'running' || s.status === 'waiting'));
  const label = r => r.name || shortId(r.id);
  const plist = $derived(projectRows());
  function openWork(id) { ui.view = 'board'; selectCard(id); ui.rail = false; }
  function openSession(id) { ui.view = 'sessions'; ui.session = id; ui.rail = false; }
</script>

<nav class="rail" class:open={ui.rail} aria-label="Workspace">
  <div class="brand"><span class="logo" aria-hidden="true"></span><b>Entropy</b><span class="muted">operator</span></div>

  <section aria-labelledby="rail-projects">
    <h2 id="rail-projects" class="eyebrow">Projects</h2>
    {#if ui.projectsError}
      <p class="hint err" role="alert">Could not read projects from the controller: {ui.projectsError}{plist.source === 'browser' ? ' Showing projects remembered in this browser instead.' : ' Showing the last list received.'}</p>
    {:else if ui.projects === null}<p class="hint">Loading projects...</p>{/if}
    {#if plist.rows.length}
      <ul class="plain">
        {#each plist.rows as r (r.id)}
          <li><button class="item" aria-current={r.id === ui.project ? 'true' : undefined} onclick={() => openProject(r.id, r.name)} title={r.id}>
            <span class="grow ellipsis">{label(r)}</span>{#if r.name}<code class="faint">{shortId(r.id)}</code>{/if}
          </button></li>
        {/each}
      </ul>
    {:else if plist.source === 'controller'}<p class="hint">The controller has no projects yet. Create one below.</p>{/if}
    <details class="mini">
      <summary>Open or create</summary>
      <form onsubmit={e => { e.preventDefault(); openProject(idInput); idInput = ''; }}>
        <label class="field"><span>Open by project ID</span><input bind:value={idInput} required autocomplete="off" spellcheck="false"></label>
        <button class="btn small" disabled={ui.busy || !idInput.trim()}>Open</button>
      </form>
      <form onsubmit={async e => { e.preventDefault(); if (await createProject(name)) name = ''; }}>
        <label class="field"><span>New project name</span><input bind:value={name} required autocomplete="off"></label>
        <button class="btn small" disabled={ui.busy || !name.trim()}>Create</button>
      </form>
    </details>
  </section>

  <section aria-labelledby="rail-work">
    <h2 id="rail-work" class="eyebrow">In work {#if ui.project}<span class="count">{inWork.length}</span>{/if}</h2>
    {#if !ui.project}<p class="hint">Open a project to see running cards.</p>
    {:else if !ui.board}<p class="hint">Loading...</p>
    {:else if !inWork.length}<p class="hint">No running, review, blocked or paused cards.</p>
    {:else}
      <ul class="plain">
        {#each inWork as c (c.id)}
          <li><button class="item" aria-current={c.id === ui.selected ? 'true' : undefined} onclick={() => openWork(c.id)}>
            <span class="dot" data-status={c.status} aria-hidden="true"></span><span class="grow ellipsis">{c.title}</span><span class="sr">{c.status}</span>
          </button></li>
        {/each}
      </ul>
    {/if}
  </section>

  <section aria-labelledby="rail-sessions">
    <h2 id="rail-sessions" class="eyebrow">Sessions {#if ui.sessions}<span class="count">{live.length} live</span>{/if}</h2>
    {#if ui.sessionsError}<p class="hint err">{ui.sessionsError}</p>
    {:else if !ui.sessions}<p class="hint">Loading...</p>
    {:else if !ui.sessions.length}<p class="hint">No sessions recorded.</p>
    {:else}
      <ul class="plain">
        {#each ui.sessions.slice(0, 8) as s (s.id)}
          <li><button class="item two" aria-current={s.id === ui.session && ui.view === 'sessions' ? 'true' : undefined} onclick={() => openSession(s.id)}>
            <span class="dot" data-session={s.status} aria-hidden="true"></span>
            <span class="grow"><span class="ellipsis block">{s.goal || s.agent}</span><span class="faint small-t">{s.agent} | {s.status} | {relTime(s.updated_at)}</span></span>
          </button></li>
        {/each}
      </ul>
    {/if}
  </section>

  <div class="rail-foot">
    <button class="btn small" onclick={() => (ui.theme = ui.theme === 'dark' ? 'light' : 'dark')} aria-label="Switch to {ui.theme === 'dark' ? 'light' : 'dark'} theme">{ui.theme === 'dark' ? 'Light theme' : 'Dark theme'}</button>
    <button class="btn small" onclick={() => (ui.density = ui.density === 'compact' ? 'comfortable' : 'compact')} aria-label="Switch density">{ui.density === 'compact' ? 'Comfortable' : 'Compact'}</button>
    {#if ui.project}<button class="btn small ghost" onclick={closeProject}>Close project</button>{/if}
  </div>
</nav>
