<script>
  import {ui, cards, selectCard} from '../lib/store.svelte.js';
  import {activeJobs, relTime} from '../lib/format.js';
  const jobs = $derived(activeJobs({cards: cards(), sessions: ui.sessions ?? [], runs: ui.runs ?? []}));
  function open(j) {
    if (j.kind === 'session') { ui.view = 'sessions'; ui.session = j.id; }
    else { ui.view = 'board'; selectCard(j.id); }
  }
</script>

{#if jobs.length}
  <section class="jobs" aria-label="Active jobs">
    <span class="eyebrow">Active <span class="count">{jobs.length}</span></span>
    <div class="chips">
      {#each jobs as j (j.key)}
        <button class="chip" data-tone={j.kind === 'session' ? 'info' : 'accent'} onclick={() => open(j)} title="Open {j.kind === 'session' ? 'session' : 'card'}">
          <span class="shape" aria-hidden="true" style="animation: pulse 2s var(--ease) infinite"></span>
          <span class="truncate">{j.label}</span>
          <span class="faint xs nowrap">{j.sub}{j.heartbeat ? `, beat ${relTime(j.heartbeat, ui.now)}` : ''}</span>
        </button>
      {/each}
    </div>
  </section>
{/if}
