<script>
  import {ui} from '../lib/store.svelte.js';
  import ViewIcon from './ViewIcon.svelte';
  import {viewLabel} from '../lib/nav.js';
  const quick = ['board', 'chat', 'activity'];
  import {level, THRESHOLDS, usageStats, pct, liveSession, outputSpeed} from '../lib/format.js';
  let {el = $bindable()} = $props();
  const [la, lr] = THRESHOLDS.latencyMs, [ba, br] = THRESHOLDS.boardAgeS;
  const ctl = $derived(ui.health?.error ? 'bad' : level(ui.health?.ms, THRESHOLDS.latencyMs));
  const age = $derived(ui.loadedAt ? Math.max(0, Math.round((ui.now - ui.loadedAt) / 1000)) : null);
  const fresh = $derived(!ui.project ? 'unknown' : level(age, THRESHOLDS.boardAgeS));
  const errors = $derived(ui.boardErrors.length + (ui.failure ? 1 : 0) + (ui.sessionsError ? 1 : 0) + (ui.projectsError ? 1 : 0));
  const live = $derived((ui.sessions ?? []).filter(liveSession).length);
  const stats = $derived(usageStats(ui.usage));
  const speed = $derived(outputSpeed(ui.usage));
</script>

<footer class="foot" aria-label="Health" bind:this={el}>
  <button type="button" class="item foot-btn" data-tone={ctl} onclick={() => { ui.view = 'settings'; ui.cc = 'health'; }} title="Round trip of GET /api/health. Green under {la} ms, amber under {lr} ms, red beyond or unreachable. Open Health settings"><span class="shape" aria-hidden="true"></span>
    Controller {ui.health?.error ? 'unreachable' : ui.health?.ms != null ? `${ui.health.ms} ms` : 'checking'}</button>
  <span class="item" data-tone={fresh} title="Age of the last board read. Green under {ba} s, amber under {br} s, red beyond."><span class="shape" aria-hidden="true"></span>
    {ui.project ? (age === null ? 'Board not loaded' : `Board read ${age}s ago`) : 'No project open'}</span>
  <span class="item" data-tone={errors ? 'bad' : 'ok'}><span class="shape" aria-hidden="true"></span>{errors ? `${errors} visible ${errors === 1 ? 'error' : 'errors'}` : 'No errors'}</span>
  <button type="button" class="item foot-btn hide-s" data-tone={live ? 'info' : 'unknown'} onclick={() => (ui.view = 'sessions')}><span class="shape" aria-hidden="true"></span>{live} live {live === 1 ? 'session' : 'sessions'}</button>
  <button type="button" class="item foot-btn lead hide-s" data-tone="unknown" onclick={() => (ui.view = 'stats')} title="Cache read tokens divided by input, cache read and cache write tokens, across all sessions. Open Stats"><span class="shape" aria-hidden="true"></span>
    {ui.usage ? (ui.usage.records ? `Cache read share ${pct(stats.cacheShare)} | output ${speed.state === 'known' ? speed.text + ' tok/s' : 'speed unknown'}` : 'No usage recorded') : ui.usageError ? 'Usage unavailable' : 'Usage loading'}</button>
  <nav class="quick" aria-label="Quick navigation">
    {#each quick as id (id)}
      <button aria-current={ui.view === id ? 'page' : undefined} onclick={() => { ui.view = id; window.scrollTo({top: 0, behavior: 'instant'}); }}>
        <ViewIcon name={id} />{viewLabel(id)}
      </button>
    {/each}
    <button class="menu" aria-label="More" aria-expanded={ui.rail} aria-controls="workspace" class:active={!quick.includes(ui.view)} onclick={() => (ui.rail = true)}>
      <ViewIcon name="more" />More
    </button>
  </nav>
</footer>

<style>
  .foot-btn { border: 0; background: none; padding: 2px 4px; border-radius: var(--r-sm); font: inherit; cursor: pointer; }
  .foot-btn:hover { background: var(--surface-2); color: var(--text); }
  .quick { display: none; }
  @media (max-width: 760px) {
    .foot { min-height: 0; padding: var(--s-1) var(--s-2) max(var(--s-1), env(safe-area-inset-bottom)); gap: var(--s-1) var(--s-2); justify-content: space-around; }
    .foot .item { gap: var(--s-1); }
    .quick { flex-basis: 100%; display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: var(--s-1); }
    .quick button { display: flex; flex-direction: column; justify-content: center; align-items: center; min-height: calc(var(--ctl) + var(--s-1)); border-radius: var(--r-md); border: none; background: transparent; color: var(--text-2); font-size: var(--fs-xs); font-weight: 600; cursor: pointer; }
    .quick button:hover { background: var(--surface-2); }
    .quick button:is([aria-current], .active, :active) { background: var(--accent-soft); color: var(--accent); }
  }
</style>
