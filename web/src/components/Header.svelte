<script>
  import {ui, projectLabel, activeTheme, themePair, useMode} from '../lib/store.svelte.js';
  import {connection, shortId} from '../lib/format.js';
  import {viewLabel} from '../lib/nav.js';
  import UserMenu from './UserMenu.svelte';
  import Inbox from './Inbox.svelte';
  import {bridge, desktop, titlebar} from '../lib/desktop.svelte.js';
  import {desktopUpdate, desktopVersion, showUpdates} from '../lib/updates.svelte.js';
  // t_c5c14e97: in the desktop app the header is the title bar. The badge replaces the native update strip.
  const dupdate = $derived(bridge ? desktopUpdate() : null);
  const pname = $derived(ui.project ? projectLabel(ui.project) : '');
  const conn = $derived(connection(ui.health, ui.now));
  // M7.35: a quick switch between the dark and light theme of the pair chosen in Display settings.
  const cur = $derived(activeTheme()), pair = $derived(themePair());
  const mac = typeof navigator !== 'undefined' && /mac/i.test(navigator.userAgentData?.platform ?? navigator.platform ?? '');
</script>

<header class="topbar" data-titlebar={desktop.titleBar ? '' : undefined} use:titlebar>
  <span class="brand">
    <img src="./favicon.svg" width="26" height="26" alt="">
    <span class="hide-s">Entropy</span> <span class="muted hide-s">operator</span>
  </span>
  <button class="proj-now" onclick={() => (ui.projectSwitcher = true)} aria-haspopup="dialog" aria-expanded={ui.projectSwitcher} aria-label={ui.project ? `Current project: ${pname}. Switch project` : 'No project open. Switch project'} title={ui.project ? `${pname} (${shortId(ui.project)}) — Switch project` : 'Switch project'}>
    <span class="truncate pn">{ui.project ? pname : 'None open'}</span>{#if ui.project}<code class="faint xs">{shortId(ui.project)}</code>{/if}
    <svg aria-hidden="true" width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" style="flex:none"><path d="m4 6 4 4 4-4"/></svg>
  </button>
  <span class="view-name" data-view-name aria-hidden="true">{viewLabel(ui.view)}</span>
  <span class="grow"></span>
  {#if conn.tone !== 'ok'}
    <button type="button" class="conn hide-s conn-btn" data-tone={conn.tone} onclick={() => { ui.view = 'settings'; ui.cc = 'health'; }} title={ui.health?.error ? ui.health.error : 'Open controller health'}>
      <span class="shape" aria-hidden="true"></span><span class="conn-t">{conn.text}</span>{#if ui.health?.ms != null && !ui.health.error}<span class="faint num hide-s">{ui.health.ms} ms</span>{/if}
    </button>
  {/if}
  <button type="button" class="btn small ghost hide-s hdr-cmd" onclick={() => (ui.palette = true)} aria-keyshortcuts={mac ? 'Meta+K' : 'Control+K'} title="Open command palette ({mac ? 'Command+K' : 'Ctrl+K'})">
    Commands <kbd>{mac ? '\u2318K' : 'Ctrl K'}</kbd>
  </button>
  <div class="seg hide-s" role="group" aria-label="Theme" data-theme-switch title="Theme in use: {cur.name}{ui.themeFollow ? ' (follows the system)' : ''}">
    <button aria-pressed={cur.mode === 'dark'} onclick={() => useMode('dark')} title="Use {pair.dark.name}" aria-describedby="theme-now">Dark</button>
    <button aria-pressed={cur.mode === 'light'} onclick={() => useMode('light')} title="Use {pair.light.name}" aria-describedby="theme-now">Light</button>
    <span class="sr" id="theme-now">Theme in use: {cur.name}</span>
  </div>
  {#if dupdate?.newer}
    <button type="button" class="btn upd-badge" onclick={showUpdates} data-desktop-update
      aria-label="Desktop app update available: {dupdate.release.version}{dupdate.release.prerelease ? ' (pre-release)' : ''}. Installed: {desktopVersion}. Open update details"
      title="Desktop app {desktopVersion}: update available"><span class="shape" aria-hidden="true"></span><span class="upd-t">Update {dupdate.release.version}</span></button>
  {/if}
  <Inbox />
  <UserMenu />
</header>
