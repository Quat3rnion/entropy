<script>
  import {onMount} from 'svelte';
  import {api, enc, post} from '../lib/api.js';
  import {check, comparisonLink} from '../lib/experiment.js';
  import {clock, redactText} from '../lib/format.js';
  import {leaveDrafts} from '../lib/unsaved.js';
  import ConfirmButton from './ConfirmButton.svelte';
  import LazyView from './LazyView.svelte';

  let {project, card, actor, defaultBranch, workspace = false} = $props();
  const loadComparison = () => import('./ExperimentComparison.svelte');
  const path = $derived(`/projects/${enc(project)}/experiments`);
  let status = $state.raw(null), view = $state.raw(null), error = $state(''), failure = $state('');
  let hypothesis = $state(''), comment = $state(''), busy = $state(''), launching = $state('');
  let loading = $state(true), stopped = false, serial = 0, timer;
  let disconnected = $state('');
  const exp = $derived(view?.experiment);
  const last = $derived(view?.attempts.at(-1));
  const winner = $derived(view?.selection?.winner);
  const open = $derived(comparisonLink(location.href, project, card));

  function request(op, args = {}) {
    return post(path, {...args, op, card}, ['run','recover','agent_start'].includes(op) ? 7200000 : 30000);
  }
  async function refresh() {
    if (stopped) return;
    const token = ++serial;
    clearTimeout(timer);
    try {
      const access = await api(path);
      if (token !== serial) return;
      status = access; disconnected = '';
      if (!access.enabled || !access.role) {
        view = null; error = failure = comment = hypothesis = ''; return;
      }
      let next;
      try { next = await request('inspect'); }
      catch (e) {
        if (e.status !== 400 || e.message !== 'Missing hypothesis.') throw e;
        next = null;
      }
      if (token !== serial) return;
      if (next && next.card !== card) throw new Error('This response is for another card.');
      view = next; error = '';
      timer = setTimeout(refresh, workspace ? 3000 : 6000);
    } catch (e) {
      if (token !== serial) return;
      if (view && (!e.status || e.status >= 500)) {
        // Do not discard a patch on a transient network failure.
        disconnected = e.message;
        timer = setTimeout(refresh, 10000);
      } else {
        error = e.message; view = status = null;
      }
    } finally { if (token === serial) loading = false; }
  }
  onMount(() => {
    refresh();
    return () => { stopped = true; ++serial; clearTimeout(timer); };
  });
  // Long-running operations must not block live reads, comments or cancellation.
  async function send(op, args) {
    const long = ['run','recover','agent_start'].includes(op);
    if (stopped || disconnected || !status || busy || (long && launching)) return false;
    if (long) launching = op; else busy = op;
    failure = '';
    try {
      await request(op, args);
      await refresh();
      return !stopped;
    } catch (e) {
      failure = `${e.message}${long ? ' Check the history before you try again.' : ''}`;
      if (e.status === 403) await refresh();
      return false;
    } finally {
      if (long) launching = ''; else busy = '';
    }
  }
</script>

{#if disconnected}
  <div class="note warn between"><p role="alert">Live updates stopped. These results may be out of date. {disconnected}</p>
    <button class="btn small" onclick={refresh}>Retry</button></div>
{/if}
{#if loading}
  <p class="hint" role="status">Checking experiment access…</p>
{:else if error}
  <div class="note warn between"><span role="alert">Experiments unavailable: {error}</span>
    <button class="btn small" onclick={() => { loading = true; refresh(); }}>Retry</button></div>
{:else if status?.enabled && status.role}
  <section class={workspace ? 'panel' : 'item-card'} data-experiment-card aria-label="Experiment">
    <div class={workspace ? 'body' : 'stack tight'}>
      <div class="between">
        <h3>{workspace ? 'Hypothesis' : 'Experiment'}</h3>
        {#if exp && !workspace}
          <a class="btn primary small" data-experiment-open href={open} onclick={e => { if (!leaveDrafts()) e.preventDefault(); }}>Open comparison</a>
        {:else}<span class="hint">{status.role}</span>{/if}
      </div>
      {#if exp}
        <p class="pre-wrap">{redactText(exp.hypothesis)}</p>
        <div class="cluster">
          <span>{Object.keys(exp.variants).length} variants</span><span>{view.attempts.length} runs</span>
          <span>{exp.imports.length} replay-only imports</span>
          <span>Speedup: <b>{view.speedup ?? 'not_run'}</b></span>
        </div>
        {#if last}
          <p>Latest: <b>{last.variant}</b> · {last.state} · Validity: {check(last.result?.valid)} · Session: {check(last.result?.session_pass)}</p>
        {/if}
        {#if exp.decision}
          <p class="note info">Decision: {exp.decision.outcome} · {exp.decision.actor} {redactText(exp.decision.summary)}</p>
        {:else if winner}
          <p>Leading variant: <b>{winner.variant}</b>. Review the evidence and destination before you finish.</p>
        {:else if last?.state === 'unknown'}<p class="note warn">Recover the existing run. Do not start it again.</p>
        {:else if !Object.keys(exp.variants).length}<p class="hint">Review available evidence and add a variant to test the hypothesis.</p>
        {:else if !exp.contract}<p class="hint">An owner must approve a measurement contract before a run.</p>
        {:else}<p class="hint">Compare results or run a saved revision within the shared budget.</p>{/if}
        <details class="disclosure" open={workspace}>
          <summary>Comments ({exp.comments.length})</summary>
          <div class="dbody stack tight">
            {#each exp.comments as message}
              <div><p class="hint">{message.actor} · {clock(message.at)}</p><p class="pre-wrap">{redactText(message.text)}</p></div>
            {:else}<p class="hint">No comments yet.</p>{/each}
            {#if status.can_edit}
              <form class="form" onsubmit={async e => { e.preventDefault(); if (comment.trim() && await send('comment',{text:comment})) comment = ''; }}>
                <label class="field"><span>Experiment comment</span><textarea rows="2" maxlength="4096" bind:value={comment} disabled={!!busy}></textarea></label>
                <div><button class="btn small" disabled={!!busy || !!disconnected || !comment.trim()}>Add comment</button></div>
              </form>
            {/if}
          </div>
        </details>
      {:else if status.can_edit}
        <form class="form" onsubmit={e => { e.preventDefault(); if (hypothesis.trim()) send('create',{hypothesis}); }}>
          <label class="field"><span>Hypothesis</span><textarea rows="2" bind:value={hypothesis} disabled={!!busy}></textarea></label>
          <div><button class="btn small" disabled={!!busy || !hypothesis.trim()}>Create experiment</button></div>
        </form>
      {:else}<p class="hint">This card has no hypothesis.</p>{/if}
      {#if status.can_enable}
        <details class="disclosure"><summary>Project experiment settings</summary>
          <ConfirmButton small label="Disable experiments for this project" confirmLabel="Confirm disable" disabled={!!busy || !!launching || !!disconnected} onconfirm={() => send('enable',{enabled:false})} />
        </details>
      {/if}
    </div>
  </section>
{:else if !status?.enabled && status?.can_enable}
  <details class="disclosure" data-experiment-card><summary>Experiments</summary>
    <p class="hint">Enable experiments for all cards in this project. Runs still need approval.</p>
    <button class="btn small" disabled={!!busy} onclick={() => send('enable',{enabled:true})}>Enable experiments</button>
  </details>
{:else if workspace}
  <p class="note warn">{status?.enabled ? 'You do not have access to these experiments.' : 'Experiments are disabled for this project.'}</p>
{/if}
{#if failure}<p class="note bad" role="alert">{failure}</p>{/if}
{#if busy || launching}<p class="hint" role="status">{launching ? 'Waiting for the controller. Live history is still available.' : 'Saving…'}</p>{/if}
{#if workspace && exp && status?.enabled && status.role}
  <LazyView load={loadComparison} label="Comparison" {project} {view} {status} {actor} {defaultBranch} {request} {send} busy={!!busy || !!disconnected} launching={!!launching} />
{/if}
