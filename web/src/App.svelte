<script>
  import {onMount} from 'svelte';
  import Rail from './components/Rail.svelte';
  import Toolbar from './components/Toolbar.svelte';
  import BoardView from './components/BoardView.svelte';
  import QueueView from './components/QueueView.svelte';
  import ActivityView from './components/ActivityView.svelte';
  import KnowledgeView from './components/KnowledgeView.svelte';
  import SessionsView from './components/SessionsView.svelte';
  import SettingsView from './components/SettingsView.svelte';
  import Inspector from './components/Inspector.svelte';
  import Palette from './components/Palette.svelte';
  import {ui, startPolling, selectCard} from './lib/store.svelte.js';

  onMount(() => startPolling());
  const drawerOpen = $derived(!!ui.selected && ['board', 'queue', 'activity'].includes(ui.view));

  function typing(t) { return t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT' || t.isContentEditable); }
  function keydown(e) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); ui.palette = !ui.palette; return; }
    if (e.key === 'Escape' && !ui.palette) {
      if (ui.rail) { ui.rail = false; return; }
      if (drawerOpen && !typing(e.target)) selectCard('');
      return;
    }
    if (e.key === '/' && !typing(e.target) && !e.ctrlKey && !e.metaKey) {
      const s = document.getElementById('search'); if (s) { e.preventDefault(); s.focus(); }
    }
  }
</script>

<svelte:window onkeydown={keydown} />
<a class="skip" href="#main">Skip to content</a>

<div class="app" class:has-drawer={drawerOpen}>
  <Rail />
  {#if ui.rail}<!-- svelte-ignore a11y_click_events_have_key_events -->
    <div class="scrim rail-scrim" role="presentation" onclick={() => (ui.rail = false)}></div>{/if}
  <div class="main-col">
    <Toolbar />
    <div class="status-line" aria-live="polite" role="status">{#if ui.busy}Sending request...{:else}{ui.notice}{/if}</div>
    {#if ui.failure}<p class="alert" role="alert">{ui.failure}</p>{/if}
    <main id="main" tabindex="-1">
      {#if ui.view === 'board'}<BoardView />
      {:else if ui.view === 'queue'}<QueueView />
      {:else if ui.view === 'activity'}<ActivityView />
      {:else if ui.view === 'knowledge'}<KnowledgeView />
      {:else if ui.view === 'sessions'}<SessionsView />
      {:else}<SettingsView />{/if}
    </main>
  </div>
  {#if drawerOpen}
    <aside class="drawer" aria-label="Card inspector"><Inspector /></aside>
  {/if}
</div>
<Palette />
