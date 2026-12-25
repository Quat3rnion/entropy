<script>
  import {ui, cards, selectCard} from '../lib/store.svelte.js';
  import InfoNote from './InfoNote.svelte';
  import {activeJobs, relTime, stallOf} from '../lib/format.js';
  // quiet: Chat on a phone has the same strip in Chat options, so only a job that needs attention shows here.
  let {quiet = false} = $props();
  const pending = $derived(Object.entries(ui.pending).filter(([, job]) => job.project === ui.project));
  // A card the controller lists as stalled (GET /api/projects/:id/stalled) is warning-toned and does not pulse, whatever the run list says.
  const jobs = $derived(activeJobs({cards: cards(), sessions: ui.sessions ?? [], runs: ui.runs}).map(j => {
    const st = j.kind === 'card' ? stallOf(j.id, ui.stalled) : null;
    return st ? {...j, orphan: true, live: false, stalled: true, sub: 'stalled: ' + st.reason} : j;
  }));
  // Pending actions and active jobs share the same strip and page budget.
  const pageSize = 30;
  let page = $state(0), chips = $state();
  const total = $derived(pending.length + jobs.length);
  const lastPage = $derived(Math.max(0, Math.ceil(total / pageSize) - 1));
  const start = $derived(Math.min(page, lastPage) * pageSize);
  const end = $derived(Math.min(start + pageSize, total));
  const pendingPage = $derived(pending.slice(start, end));
  const jobPage = $derived(jobs.slice(Math.max(0, start - pending.length), Math.max(0, end - pending.length)));
  $effect(() => { ui.project; page = 0; });
  $effect(() => { if (page > lastPage) page = lastPage; });
  $effect(() => { start; if (chips) chips.scrollLeft = 0; });
  function open(j) {
    if (j.kind === 'session') { ui.view = 'sessions'; ui.session = j.id; }
    else { ui.view = 'board'; selectCard(j.id); }
  }
</script>

{#if quiet ? jobs.some(j => j.orphan) : jobs.length || pending.length}
  <section class="jobs" aria-label="Active jobs">
    <span class="eyebrow">Active <span class="count">{total}</span></span>
    {#if jobs.some(j => j.orphan)}<InfoNote topic="running cards without a run" data-orphan-note>A warning-toned card has status running and an open attempt, but no worker heartbeat: the controller lists it as stalled, or no run exists for it. Nothing works on it, and it still takes a capacity slot. The controller does not reclaim it by itself; open the card and release it to ready.</InfoNote>{/if}
    {#if lastPage}
      <div class="job-pages" role="group" aria-label="Active job pages">
        <button class="btn small ghost" data-jobs-prev aria-label="Previous active jobs" disabled={!start} onclick={() => page--}>
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path d="M10 3 5 8l5 5" /></svg>
        </button>
        <span class="xs" role="status">{start + 1}–{end}<span class="sr"> of {total}</span></span>
        <button class="btn small ghost" data-jobs-next aria-label="Next active jobs" disabled={page >= lastPage} onclick={() => page++}>
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path d="m6 3 5 5-5 5" /></svg>
        </button>
      </div>
    {/if}
    <div class="chips" bind:this={chips}>
      {#each pendingPage as [key, job] (key)}
        <span class="chip" data-tone="info" data-pending-action>
          <span class="truncate">{job.label}</span>
          <span class="faint xs nowrap" role="timer">{Math.max(0, Math.floor((ui.now - job.started) / 1000))} s</span>
        </span>
      {/each}
      {#each jobPage as j (j.key)}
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

<style>
  .job-pages { display: flex; align-items: center; flex: none; gap: var(--s-1); font-variant-numeric: tabular-nums; }
  .job-pages .btn { padding-inline: var(--s-1); }
  .job-pages svg { fill: none; stroke: currentColor; stroke-width: 1.5; }
  @media (max-width: 640px) {
    .jobs:has(.job-pages) { flex-wrap: wrap; gap: var(--s-1); }
    .job-pages { margin-left: auto; }
    .job-pages + .chips { flex-basis: 100%; }
  }
</style>
