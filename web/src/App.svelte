<script>
  import {onMount} from 'svelte';
  import Rail from './components/Rail.svelte';
  import Header from './components/Header.svelte';
  import JobStrip from './components/JobStrip.svelte';
  import HealthFooter from './components/HealthFooter.svelte';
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
  $effect(() => { ui.view; ui.notice = ''; });
  let chromeH = $state(56), footH = $state(34);
  $effect(() => {
    document.documentElement.style.setProperty('--chrome-h', chromeH + 'px');
    document.documentElement.style.setProperty('--foot-h', footH + 'px');
  });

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

<div class="chrome" bind:clientHeight={chromeH}>
  <Header />
  <JobStrip />
</div>

<div class="app" class:has-drawer={drawerOpen}>
  <Rail />
  {#if ui.rail}<!-- svelte-ignore a11y_click_events_have_key_events -->
    <div class="scrim rail-scrim" role="presentation" onclick={() => (ui.rail = false)}></div>{/if}
  <main id="main" class="main" tabindex="-1">
    <div class="stack" id="view-panel" role="tabpanel" aria-labelledby="view-{ui.view}">
      <div class="live" aria-live="polite" role="status">
        {#if ui.busy}<p class="note info">Sending request...</p>
        {:else if ui.notice}<p class="note ok"><b>Accepted.</b> {ui.notice} <button class="btn ghost small" onclick={() => (ui.notice = '')}>Dismiss</button></p>{/if}
      </div>
      {#if ui.failure}<p class="note bad" role="alert"><b>Request failed.</b> {ui.failure} <button class="btn ghost small" onclick={() => (ui.failure = '')}>Dismiss</button></p>{/if}
      {#if ui.view === 'board'}<BoardView />
      {:else if ui.view === 'queue'}<QueueView />
      {:else if ui.view === 'activity'}<ActivityView />
      {:else if ui.view === 'knowledge'}<KnowledgeView />
      {:else if ui.view === 'sessions'}<SessionsView />
      {:else}<SettingsView />{/if}
    </div>
  </main>
  {#if drawerOpen}
    <aside class="drawer" aria-label="Card inspector"><Inspector /></aside>
  {/if}
</div>
<HealthFooter bind:height={footH} />
<Palette />
