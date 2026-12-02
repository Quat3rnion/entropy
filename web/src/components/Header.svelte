<script>
  import {ui, focusProjects, projectLabel, activeTheme, themePair, useMode} from '../lib/store.svelte.js';
  import {connection, shortId} from '../lib/format.js';
  import {viewLabel} from '../lib/nav.js';
  import UserMenu from './UserMenu.svelte';
  import Inbox from './Inbox.svelte';
  const pname = $derived(ui.project ? projectLabel(ui.project) : '');
  const conn = $derived(connection(ui.health, ui.now));
  // M7.35: a quick switch between the dark and light theme of the pair chosen in Display settings.
  const cur = $derived(activeTheme()), pair = $derived(themePair());
</script>

<header class="topbar">
  <button class="btn icon menu" aria-label="Open navigation" aria-expanded={ui.rail} aria-controls="workspace" onclick={() => (ui.rail = !ui.rail)}>Menu</button>
  <span class="brand">
    <svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true" focusable="false"><rect x="1" y="1" width="20" height="20" rx="5" fill="var(--accent-soft)" stroke="var(--accent)" stroke-width="1.4"/><rect x="5" y="5" width="12" height="2.6" rx="1.3" fill="var(--accent)"/><rect x="5" y="9.7" width="8" height="2.6" rx="1.3" fill="var(--accent)" opacity=".8"/><rect x="5" y="14.4" width="4" height="2.6" rx="1.3" fill="var(--accent)" opacity=".55"/></svg>
    <span class="hide-s">Entropy</span> <span class="muted hide-s">operator</span>
  </span>
  <button class="proj-now" onclick={focusProjects} aria-label={ui.project ? `Current project: ${pname}. Go to the project list` : 'No project open. Go to the project list'} title="Projects are listed in the left sidebar">
    <span class="truncate pn">{ui.project ? pname : 'None open'}</span>{#if ui.project}<code class="faint xs">{shortId(ui.project)}</code>{/if}
  </button>
  <span class="view-name" data-view-name aria-hidden="true">{viewLabel(ui.view)}</span>
  <span class="grow"></span>
  <span class="conn hide-s" data-tone={conn.tone} title={ui.health?.error ? ui.health.error : 'Measured by this browser: GET /api/health'}>
    <span class="shape" aria-hidden="true"></span><span class="conn-t">{conn.text}</span>{#if ui.health?.ms != null && !ui.health.error}<span class="faint num hide-s">{ui.health.ms} ms</span>{/if}
  </span>
  <div class="seg hide-s" role="group" aria-label="Theme" data-theme-switch title="Theme in use: {cur.name}{ui.themeFollow ? ' (follows the system)' : ''}">
    <button aria-pressed={cur.mode === 'dark'} onclick={() => useMode('dark')} title="Use {pair.dark.name}" aria-describedby="theme-now">Dark</button>
    <button aria-pressed={cur.mode === 'light'} onclick={() => useMode('light')} title="Use {pair.light.name}" aria-describedby="theme-now">Light</button>
    <span class="sr" id="theme-now">Theme in use: {cur.name}</span>
  </div>
  <Inbox />
  <UserMenu />
</header>
