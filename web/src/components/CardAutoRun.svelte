<script>
  // Run automatically (M7.22): POST /api/cards/:id/auto-run {max_attempts}. The controller readies and reserves the card, runs the agent loop, verifies
  // and lands it on review, or blocks it; after max_attempts failed runs in a row its circuit breaker blocks the card. Not destructive, so no confirm.
  // The outcome is shown as the controller sent it; a check it did not report is not_run.
  import {tick} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import AcpModelPicker from './AcpModelPicker.svelte';
  import {blockOf} from '../lib/auth.js';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {ui, need, submit, isBusy, refreshDetail, refreshBoard} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {DEFAULT_ATTEMPTS, MAX_ATTEMPTS, attemptsProblem, attemptsPayload, autoRunView} from '../lib/autorun.js';
  import {shortId} from '../lib/format.js';
  import {autoRunOffered} from '../lib/boardText.js';
  let {card, onrunning = undefined} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let attempts = $state(String(DEFAULT_ATTEMPTS)), view = $state(null), err = $state('');
  let notice = $state('');
  const path = $derived(`/cards/${enc(card.id)}/auto-run`);
  const required = $derived(need('POST', path));
  const acpNeed = $derived(blockOf(ui.auth, 'POST', `/projects/${enc(card.project_id)}/acp/prompt`, {signedIn: true}));
  let external = $state(false), agent = $state(''), modelId = $state(''), blocked = $state(false);
  let agents = $state(null), registryError = $state('');
  const options = $derived((agents ?? []).map(a => ({value: a.name, label: a.name, sub: a.command})));
  const unsupported = $derived(card.recipe ? 'Recipe cards use the recipe runner, not ACP.'
    : card.plan && card.plan.state !== 'approved' ? 'Approve the plan before you run an ACP agent.'
    : !card.project_id ? 'ACP needs a project.' : '');
  $effect.pre(() => {
    agents = null;
    registryError = agent = modelId = '';
    blocked = false;
    if (!external || required || acpNeed || unsupported) return;
    let active = true;
    api('/acp/agents').then(rows => { if (active) agents = rows; })
      .catch(e => { if (active) registryError = e.message; });
    return () => { active = false; };
  });
  const problem = $derived(attemptsProblem(attempts));
  // 1.06: a run holds the card's own key, so a run on another card or another long action elsewhere does not block this one,
  // and a second press on this card (here or from the board) starts nothing.
  const running = $derived(isBusy(`card:${card.id}`));
  const offered = $derived(autoRunOffered(card.status));
  const disabled = $derived(!offered || running || ui.moving[card.id] || !!required || !!problem ||
    (external && (!!acpNeed || !!unsupported || blocked || !options.some(o => o.value === agent))));

  async function run() {
    const id = card.id, title = card.title, key = `card:${id}`;
    if (disabled) return;
    const body = attemptsPayload(attempts);
    if (external) body.acp = modelId ? {agent, model_id: modelId} : {agent};
    onrunning?.(id, true); err = ''; view = null; notice = '';
    let failure = 'This card already has an action in progress. Wait for it to finish.';
    const ok = await submit(async () => {
      failure = '';
      try {
        const r = await post(path, body, 600000);
        if (id !== card.id) return r;
        view = autoRunView(r);
        notice = r?.checks?.notice || '';
        if (r?.card_state && ui.detail?.card?.id === id) ui.detail.card.status = r.card_state;
        refreshDetail(); refreshBoard(); ui.transcriptRev = (ui.transcriptRev ?? 0) + 1;
        return r;
      } catch (e) { failure = e.message; throw e; }
    }, r => `Automatic run of ${title}: ${r?.status ?? 'no status'}.`, title, {key, label: `Running ${title}`});
    if (!ok && id === card.id) err = failure;
    onrunning?.(id, false);
  }
  // M7.28: steps_summary names only the tools; Execution shows each call with its arguments and output.
  async function showTranscript() {
    ui.tab = 'attempts'; await tick();
    const el = document.getElementById('card-transcript'); if (!el) return;
    el.open = true; el.scrollIntoView({block: 'start', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth'}); el.querySelector('summary')?.focus({preventScroll: true});
  }
</script>

<div class="autorun" data-autorun={card.id}>
  {#if offered}
  <label class="check"><input type="checkbox" bind:checked={external} disabled={running || !!required || (!!acpNeed && !external)}> Use an ACP agent</label>
  <RoleNeed need={acpNeed} role="operator" what="ACP card runs" />
  {#if external}
    {#if unsupported}<p class="hint" role="alert">{unsupported}</p>
    {:else}
      <div class="form acp-fields">
        <Combo label="ACP agent" bind:value={agent} {options} loading={!agents && !registryError} error={registryError}
          placeholder="Search registered agents" empty="No ACP agents registered." disabled={running || !!required} />
        {#if agent}
          <AcpModelPicker project={card.project_id} {agent} profile={card.owner_profile}
            disabled={running || !!required} bind:modelId bind:blocked />
        {/if}
      </div>
    {/if}
  {/if}
  <form class="autorun-form" onsubmit={e => { e.preventDefault(); run(); }} aria-label="Run this card automatically">
    <label class="field autorun-field" for="ar-{uid}"><span>Max attempts</span>
      <input id="ar-{uid}" type="number" min="1" max={MAX_ATTEMPTS} step="1" inputmode="numeric" bind:value={attempts} disabled={running}
        aria-invalid={problem ? 'true' : undefined} aria-describedby="ah-{uid}{problem ? ` ae-${uid}` : ''}" data-autorun-attempts></label>
    <button type="submit" class="btn" {disabled} data-autorun-go>{running ? 'Running...' : 'Run automatically'}</button>
    <RoleNeed need={required} what="automatic runs" />
  </form>
  {#if problem}<p class="hint bad-t xs" id="ae-{uid}" data-problem>{problem}</p>{/if}
  <p class="hint xs">Failed runs in a row before the controller stops.<InfoNote topic="automatic runs" id="ah-{uid}" data-autorun-note>The controller runs the agent, verifies the result and moves the card to review, or blocks it. After this many failed runs in a row, it stops retrying.</InfoNote></p>
  {/if}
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
        {#each view.checks as c (c.name)}<dt>{c.label} check</dt><dd><code class="state {c.state}" data-autorun-check={c.name}>{c.state}</code></dd>{/each}
        <dt>Candidate</dt><dd>{#if view.revision}<code title={view.revision}>{shortId(view.revision)}</code>{:else}<span class="muted">not reported</span>{/if}</dd>
      </dl>
      {#if view.checksHint}<p data-shared-tree-hint>{view.checksHint}</p>{/if}
    </div>
  {/if}
</div>

<style>
  .acp-fields { margin-block: var(--s-2) var(--s-3); grid-template-columns: minmax(0, 1fr); }
</style>
