<script>
  import {ui} from '../lib/store.svelte.js';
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
  <span class="item" data-tone={ctl} title="Round trip of GET /api/health. Green under {la} ms, amber under {lr} ms, red beyond or unreachable."><span class="shape" aria-hidden="true"></span>
    Controller {ui.health?.error ? 'unreachable' : ui.health?.ms != null ? `${ui.health.ms} ms` : 'checking'}</span>
  <span class="item" data-tone={fresh} title="Age of the last board read. Green under {ba} s, amber under {br} s, red beyond."><span class="shape" aria-hidden="true"></span>
    {ui.project ? (age === null ? 'Board not loaded' : `Board read ${age}s ago`) : 'No project open'}</span>
  <span class="item" data-tone={errors ? 'bad' : 'ok'}><span class="shape" aria-hidden="true"></span>{errors ? `${errors} visible ${errors === 1 ? 'error' : 'errors'}` : 'No errors'}</span>
  <span class="item hide-s" data-tone={live ? 'info' : 'unknown'}><span class="shape" aria-hidden="true"></span>{live} live {live === 1 ? 'session' : 'sessions'}</span>
  <span class="item hide-s" data-tone="unknown" title="Cache read tokens divided by input, cache read and cache write tokens, across all sessions."><span class="shape" aria-hidden="true"></span>
    {ui.usage ? (ui.usage.records ? `Cache read share ${pct(stats.cacheShare)} | output ${speed.state === 'known' ? speed.text + ' tok/s' : 'speed unknown'}` : 'No usage recorded') : ui.usageError ? 'Usage unavailable' : 'Usage loading'}</span>
  <span class="item lead hide-s" data-tone="info"><span class="shape" aria-hidden="true"></span>Trust is enforced by the controller. Logs are redacted here.</span>
</footer>
