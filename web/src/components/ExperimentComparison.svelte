<script>
  import {check, evidenceChoices} from '../lib/experiment.js';
  import {clock, redactDeep} from '../lib/format.js';
  import ExperimentEditor from './ExperimentEditor.svelte';
  import ExperimentAgents from './ExperimentAgents.svelte';
  import ExperimentEvidence from './ExperimentEvidence.svelte';
  import ExperimentDecision from './ExperimentDecision.svelte';
  import ExperimentHandbook from './ExperimentHandbook.svelte';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import GitDiff from './GitDiff.svelte';

  let {project, view, status, actor, defaultBranch, request, send, busy, launching} = $props();
  const exp = $derived(view.experiment);
  const contract = $derived(exp.contract);
  const editable = $derived(status.can_edit && !exp.decision);
  const choices = $derived(evidenceChoices(view));
  let id = $state(''), name = $state('');
  const selected = $derived(choices.find(row => row.value === id) ?? choices[0]);
  const run = $derived(selected?.attempt);
  function choose(value) {
    id = value;
    const variant = choices.find(row => row.value === value)?.attempt?.variant;
    if (variant) name = variant;
  }
  $effect(() => {
    if (!name) name = Object.keys(exp.variants)[0] ?? '';
    if (!id && choices.length) choose(choices[0].value);
  });
  const charged = $derived(view.attempts.reduce((total,a) => total + a.gpu_seconds, 0));
  const reserved = $derived(view.agents.reduce((total,a) => total + a.reserved_or_spent_micros, 0));
  const approval = $derived(JSON.stringify([view.selection?.winner,exp.decision,contract,exp.policy_pin,exp.refresh_branch,view.attempts.map(a => a.state)]));
</script>

<div class="stack" data-experiment-workspace>
  <nav aria-label="Experiment sections" class="cluster">
    <a href="#evidence">Evidence</a><a href="#variants">Variants</a><a href="#agents">Agent history and shell</a>
    <a href="#handbook">Handbook</a><a href="#decision">Decision</a>
  </nav>
  <section class="panel" id="evidence">
    <header><h3>Evidence</h3><span class="hint">Live history · {view.attempts.length} runs</span></header>
    <div class="body">
      <Combo label="Attempt or import" options={choices} value={selected?.value ?? ''} onchange={choose} empty="No attempts or imports yet." />
      {#if run}
        <div class="between">
          <p><b>{run.variant}</b> · {run.state} · Validity: {check(run.result?.valid)} · Session: {check(run.result?.session_pass)}</p>
          {#key run.id}
            {#if run.state === 'unknown' && status.can_approve}
              <button class="btn small" disabled={busy || launching} onclick={() => send('recover',{id:run.id})}>Recover run</button>
            {:else if !run.result && status.can_edit && (actor === run.actor || status.can_enable)}
              <ConfirmButton small label={run.cancel_requested ? 'Cancel requested' : 'Cancel run'} confirmLabel="Confirm cancel" disabled={busy || run.cancel_requested} onconfirm={() => send('cancel',{id:run.id})} />
            {/if}
          {/key}
        </div>
        <dl class="kv">
          <dt>Baseline</dt><dd><code>{run.contract.baseline}</code></dd>
          <dt>Revision</dt><dd><code>{run.revision}</code></dd>
          <dt>Workload</dt><dd>{run.contract.workload} · {run.contract.worker}</dd>
          <dt>GPU charge</dt><dd>{run.gpu_seconds} s</dd>
        </dl>
        {#key run.id}
          <details class="disclosure"><summary>Tested source diff</summary><GitDiff patch={run.patch} /></details>
          <details class="disclosure"><summary>Run diagnostics</summary>
            {#if run.result}<pre>{JSON.stringify(redactDeep(run.result),null,2)}</pre>{:else}<p class="hint">No final result yet.</p>{/if}
          </details>
        {/key}
      {:else if selected}
        <p class="note warn">Replay only. Imported measurements cannot qualify a patch for publication.</p>
      {/if}
      {#if selected && (!run || run.result)}
        {#key selected.value}
          <ExperimentEvidence {project} card={view.card} {request} id={selected.value} replay={!run} />
        {/key}
      {/if}
      {#if choices.length}
        <details class="disclosure"><summary>All attempts and imports ({choices.length})</summary>
          <ol class="stack tight">
            {#each choices as row (row.value)}
              <li><button class="link" aria-current={row.value === selected.value ? 'true' : undefined} onclick={() => choose(row.value)}>{row.label}</button></li>
            {/each}
          </ol>
        </details>
      {/if}
    </div>
  </section>
  <div class="columns">
    <div id="variants" class="stack">
      <ExperimentEditor {exp} {actor} {send} {busy} {launching} {editable} bind:name />
      <section class="panel">
        <header><h3>Shared budget</h3></header>
        <div class="body">
          {#if contract}
            <dl class="kv">
              <dt>Baseline</dt><dd><code>{contract.baseline}</code></dd>
              <dt>Workload</dt><dd>{contract.workload} · {contract.worker}</dd>
              <dt>Attempts</dt><dd>{view.attempts.length} / {contract.max_attempts}</dd>
              <dt>GPU</dt><dd>{charged} / {contract.max_gpu_seconds} s</dd>
              <dt>Model</dt><dd>{reserved} / {contract.model_budget_micros} µUSD reserved or spent</dd>
              <dt>Deadline</dt><dd>{clock(contract.deadline * 1000)}</dd>
            </dl>
            <details class="disclosure"><summary>Approved contract</summary><pre>{JSON.stringify(contract,null,2)}</pre></details>
            {#if exp.refresh_branch}
              <p>Approved fast-forward branch: <code>{exp.refresh_branch}</code></p>
            {/if}
            {#if status.can_approve && (!exp.decision || (exp.decision.outcome === 'winner' && exp.refresh_branch))}
              {#key JSON.stringify([contract,defaultBranch,exp.refresh_branch])}
                <details class="disclosure">
                  <summary>Baseline refresh</summary>
                  <div class="dbody stack tight">
                    <p>Keep the original deadline and budget. Approval or refresh cancels unused agent approvals. No run starts automatically.</p>
                    {#if exp.refresh_branch}
                      <p>Refresh the baseline on <code>{exp.refresh_branch}</code>. This clears any previous winner. Recheck every contender before selecting a winner.</p>
                      <div><ConfirmButton small label="Refresh baseline" confirmLabel="Confirm refresh" disabled={busy || launching}
                        onconfirm={() => send('refresh',{})} /></div>
                    {:else if defaultBranch}
                      <p>Reapprove the contract above with the current worker and policy. Allow a later fast-forward refresh on <code>{defaultBranch}</code> only.</p>
                      <div><ConfirmButton small label="Approve fast-forward refresh" confirmLabel="Confirm approval" disabled={busy || launching}
                        onconfirm={() => send('approve',{contract,refresh_branch:defaultBranch})} /></div>
                    {:else}<p class="hint">Project default branch unavailable. Refresh cannot be approved.</p>{/if}
                  </div>
                </details>
              {/key}
            {/if}
          {:else}<p class="hint">No measurement contract. Ask the project owner to approve the baseline, worker and limits with the experiment CLI.</p>{/if}
        </div>
      </section>
    </div>
    <div class="stack" id="agents">
      {#key JSON.stringify([name,exp.variants[name]?.snapshots?.at(-1)?.revision,contract,status.role,status.can_approve])}
        <ExperimentAgents {view} {actor} {name} {status} {request} {send} {busy} {launching} />
      {/key}
      {#key approval}
        <div id="decision"><ExperimentDecision {view} {status} {send} {request} {busy} /></div>
      {/key}
    </div>
  </div>
  {#key selected?.value}
    <ExperimentHandbook {request} snapshot={run?.contract.handbook} />
  {/key}
</div>

<style>
  .columns { display:grid; gap:var(--gap-section); grid-template-columns:repeat(auto-fit,minmax(min(100%,26rem),1fr)); }
</style>
