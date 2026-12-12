<script>
  // Run automatically (M7.22): POST /api/cards/:id/auto-run {max_attempts}. The controller readies and reserves the card, runs the agent loop, verifies
  // and lands it on review, or blocks it; after max_attempts failed runs in a row its circuit breaker blocks the card. Not destructive, so no confirm.
  // The outcome is shown as the controller sent it; a check it did not report is not_run.
  import {tick} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import {ui, submit, refreshDetail, refreshBoard} from '../lib/store.svelte.js';
  import {post, enc} from '../lib/api.js';
  import {DEFAULT_ATTEMPTS, MAX_ATTEMPTS, attemptsProblem, attemptsPayload, autoRunView} from '../lib/autorun.js';
  import {shortId} from '../lib/format.js';
  let {card, onrunning = undefined} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let attempts = $state(String(DEFAULT_ATTEMPTS)), running = $state(false), view = $state(null), err = $state(''), forCard = '';
  let notice = $state('');
  $effect(() => { if (card.id !== forCard) { forCard = card.id; view = null; err = ''; attempts = String(DEFAULT_ATTEMPTS); } });
  const problem = $derived(attemptsProblem(attempts));

  async function run() {
    if (problem || running || ui.moving[card.id]) return; const id = card.id; running = true; onrunning?.(id, true); err = ''; view = null; notice = '';
    const ok = await submit(async () => {
      const r = await post(`/cards/${enc(id)}/auto-run`, attemptsPayload(attempts), 600000);
      if (id !== card.id) return r;
      view = autoRunView(r);
      notice = r?.checks?.notice || '';
      if (r?.card_state && ui.detail?.card?.id === id) ui.detail.card.status = r.card_state;
      refreshDetail(); refreshBoard(); ui.transcriptRev = (ui.transcriptRev ?? 0) + 1;
      return r;
    }, r => `Automatic run of ${card.title}: ${r?.status ?? 'no status'}.`, card.title);
    if (!ok && id === card.id) err = ui.failure;
    running = false; onrunning?.(id, false);
  }
  // M7.28: steps_summary names only the tools; Execution shows each call with its arguments and output.
  async function showTranscript() {
    ui.tab = 'attempts'; await tick();
    const el = document.getElementById('card-transcript'); if (!el) return;
    el.open = true; el.scrollIntoView({block: 'start', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth'}); el.querySelector('summary')?.focus({preventScroll: true});
  }
</script>

<div class="autorun" data-autorun={card.id}>
  <form class="autorun-form" onsubmit={e => { e.preventDefault(); run(); }} aria-label="Run this card automatically">
    <label class="field autorun-field" for="ar-{uid}"><span>Max attempts</span>
      <input id="ar-{uid}" type="number" min="1" max={MAX_ATTEMPTS} step="1" inputmode="numeric" bind:value={attempts} disabled={running}
        aria-invalid={problem ? 'true' : undefined} aria-describedby="ah-{uid}{problem ? ` ae-${uid}` : ''}" data-autorun-attempts></label>
    <button type="submit" class="btn" disabled={ui.busy || ui.moving[card.id] || running || !!problem} data-autorun-go>{running ? 'Running...' : 'Run automatically'}</button>
  </form>
  {#if problem}<p class="hint bad-t xs" id="ae-{uid}" data-problem>{problem}</p>{/if}
  <p class="hint xs">Failed runs in a row before the controller stops.<InfoNote topic="automatic runs" id="ah-{uid}" data-autorun-note>The controller runs the agent, verifies the result and moves the card to review, or blocks it. After this many failed runs in a row, it stops retrying.</InfoNote></p>
  {#if running}<p class="hint" aria-live="polite" data-autorun-running>The controller is running the card. This can take minutes.</p>{/if}
  {#if err}<p class="note bad" role="alert" data-autorun-error>{err}</p>
  {:else if view}
    <div class="note {view.tone === 'ok' ? 'ok' : view.tone === 'warn' ? 'warn' : view.tone === 'bad' ? 'bad' : 'info'}" role={view.role} data-autorun-result={view.tone}>
      <p><b data-autorun-title>{view.title}.</b> {view.text}</p>
      {#if notice}<p>{notice}</p>{/if}
      {#if view.error}<p data-autorun-controller-error><b>Controller:</b> {view.error}</p>{/if}
      <dl class="kv small-kv">
        <dt>Card state</dt><dd><code data-autorun-state>{view.state || 'not reported'}</code></dd>
        <dt>Steps</dt><dd>{view.steps ?? 'not reported'}{#if view.tools.length}{' '}<button type="button" class="link xs" data-autorun-transcript onclick={showTranscript}>Show the tool calls in the transcript</button>{/if}</dd>
        {#each view.checks as c (c.name)}<dt>{c.name === 'base' ? 'Base check' : 'Regression check'}</dt><dd><code class="state {c.state}" data-autorun-check={c.name}>{c.state}</code></dd>{/each}
        <dt>Candidate</dt><dd>{#if view.revision}<code title={view.revision}>{shortId(view.revision)}</code>{:else}<span class="muted">not reported</span>{/if}</dd>
      </dl>
    </div>
  {/if}
</div>
