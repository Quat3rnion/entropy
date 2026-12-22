<script>
  import {redactDeep} from '../lib/format.js';
  import {finishRequest} from '../lib/experiment.js';
  import ConfirmButton from './ConfirmButton.svelte';
  import GitDiff from './GitDiff.svelte';
  let {view, status, send, request, busy} = $props();
  const winner = $derived(view.selection?.winner);
  const decision = $derived(view.experiment.decision);
  const percentage = value => Number.isFinite(value) ? `${(100 * value).toFixed(2)}%` : 'Unavailable';
  let preview = $state.raw(null), error = $state(''), loading = $state(false), summary = $state('');
  const finish = $derived(finishRequest(winner,preview));
  async function review() {
    loading = true; error = ''; preview = null;
    try {
      const result = await request('preview');
      if (result.winner?.revision !== winner.revision || result.winner.variant !== winner.variant || result.winner.baseline !== winner.baseline) {
        throw new Error('The leading revision changed. Check the updated evidence.');
      }
      preview = result;
    } catch (e) { error = e.message; }
    finally { loading = false; }
  }
</script>

<section class="panel">
  <header><h3>Decision</h3></header>
  <div class="body">
    {#if decision}<pre>{JSON.stringify(redactDeep(decision),null,2)}</pre>{/if}
    {#if winner}
      <h4>Leading variant · {winner.variant}</h4>
      <p>Weaker session: {percentage(winner.weaker_improvement)} improvement. Worst guard regression: {percentage(winner.worst_guard_regression)}.</p>
      <p class="hint">Rank does not grant publication approval.</p>
      <dl class="kv">
        <dt>Baseline</dt><dd><code>{winner.baseline}</code></dd>
        <dt>Revision</dt><dd><code>{winner.revision}</code></dd>
        <dt>Attempts</dt><dd>{winner.attempts.join(', ')}</dd>
      </dl>
      <button class="btn small" onclick={review} disabled={loading}>{loading ? 'Checking…' : 'Preview publication'}</button>
      {#if error}<p class="note bad" role="alert">{error}</p>{/if}
      {#if preview}
        <div class="stack tight" data-experiment-preview>
          <h4>Publication preview · {preview.eligible ? 'Eligible' : 'Not eligible'}</h4>
          {#if preview.reason}<p>{preview.reason}</p>{/if}
          <p>Destination</p><pre>{JSON.stringify(redactDeep(preview.destination ?? 'Unavailable'),null,2)}</pre>
          <p>Policy</p><pre>{JSON.stringify(redactDeep(preview.policy ?? 'Unavailable'),null,2)}</pre>
          {#if preview.verified_candidate}
            <p>Verified Git commit: <code>{preview.verified_candidate}</code>. Review and approve it on the card.</p>
          {:else}
            <p class="hint">No verified Git commit is bound to this preview. A speedup does not replace project checks.</p>
          {/if}
          <h4>Tested patch</h4><GitDiff patch={preview.patch} />
          {#if !decision && status.can_approve}
            <p>Finish the search and record the winner. This does not publish the patch.</p>
            <div><ConfirmButton small danger={false} label="Finish search" confirmLabel="Confirm winner" disabled={busy || !finish}
              onconfirm={() => finish && send('finish',finish)} /></div>
          {/if}
        </div>
      {/if}
    {:else if !decision}
      <p>No confirmed winner. Speedup: {view.speedup ?? 'not_run'}.</p>
      {#if status.can_approve && view.attempts.length}
        <details class="disclosure">
          <summary>Record no improvement</summary>
          <div class="dbody stack tight">
            <p>A negative decision ends the search. It cannot pass the speedup check.</p>
            <label class="field"><span>Decision summary</span><textarea rows="3" bind:value={summary}></textarea></label>
            <div><ConfirmButton small label="Record negative result" confirmLabel="Confirm decision" disabled={busy || !summary.trim()} onconfirm={() => send('negative',{summary})} /></div>
          </div>
        </details>
      {/if}
    {/if}
    {#if view.selection}
      <details class="disclosure"><summary>Contenders and pending results</summary>
        <pre>{JSON.stringify(redactDeep({contenders:view.selection.contenders,pending:view.selection.pending}),null,2)}</pre>
      </details>
    {/if}
  </div>
</section>
