<script>
  import {ui, cards, selectCard} from '../lib/store.svelte.js';
  import InfoNote from './InfoNote.svelte';
  import {activeJobs, relTime, stallOf} from '../lib/format.js';
  const pending = $derived(Object.entries(ui.pending).filter(([, job]) => job.project === ui.project));
  // A card the controller lists as stalled (GET /api/projects/:id/stalled) is warning-toned and does not pulse, whatever the run list says.
  const jobs = $derived(activeJobs({cards: cards(), sessions: ui.sessions ?? [], runs: ui.runs}).map(j => {
    const st = j.kind === 'card' ? stallOf(j.id, ui.stalled) : null;
    return st ? {...j, orphan: true, live: false, stalled: true, sub: 'stalled: ' + st.reason} : j;
  }));
  function open(j) {
    if (j.kind === 'session') { ui.view = 'sessions'; ui.session = j.id; }
    else { ui.view = 'board'; selectCard(j.id); }
  }
</script>

{#if jobs.length || pending.length}
  <section class="jobs" aria-label="Active jobs">
    <span class="eyebrow">Active <span class="count">{jobs.length + pending.length}</span></span>
    {#if jobs.some(j => j.orphan)}<InfoNote topic="running cards without a run" data-orphan-note>A warning-toned card has status running and an open attempt, but no worker heartbeat: the controller lists it as stalled, or no run exists for it. Nothing works on it, and it still takes a capacity slot. The controller does not reclaim it by itself; open the card and release it to ready.</InfoNote>{/if}
    <div class="chips">
      {#each pending as [key, job] (key)}
        <span class="chip" data-tone="info" data-pending-action>
          <span class="truncate">{job.label}</span>
          <span class="faint xs nowrap" role="timer">{Math.max(0, Math.floor((ui.now - job.started) / 1000))} s</span>
        </span>
      {/each}
      {#each jobs as j (j.key)}
        <button class="chip" data-tone={j.orphan ? 'warn' : j.orphan === null ? 'unknown' : j.kind === 'session' ? 'info' : 'accent'} data-orphan={j.orphan === true ? '' : undefined} data-stalled-job={j.stalled ? '' : undefined} onclick={() => open(j)} title="Open {j.kind === 'session' ? 'session' : 'card'}">
          <span class="shape" aria-hidden="true" style={j.live ? 'animation: pulse 2s var(--ease) infinite' : undefined}></span>
          <span class="chip-kind">{j.kind === 'session' ? 'Session' : 'Card'}</span>
          <span class="truncate">{j.label}</span>
          <span class="faint xs nowrap">{j.sub}{j.heartbeat ? `, beat ${relTime(j.heartbeat, ui.now)}` : ''}</span>
        </button>
      {/each}
    </div>
  </section>
{/if}
