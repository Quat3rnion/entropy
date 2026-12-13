<script>
  import {enc, post} from '../lib/api.js';
  import {approvalFor, toneOf} from '../lib/hosts.js';
  import {redactText} from '../lib/format.js';
  import {goTo, refreshBoard, selectCard, submit, ui} from '../lib/store.svelte.js';
  import Dialog from './Dialog.svelte';

  let {host, role, reload} = $props();
  let gate = $state(null), challenge = $state(''), pending = $state(false), rowError = $state({}), focusTarget = $state();
  const recent = $derived(host.runs.filter(run => !host.pending.some(row => row.card_id === run.card_id)));
  const canAct = $derived(!role && !ui.busy && !pending);
  let expiredAtClick = $state(false);
  const gateExpired = $derived(gate && gate.action !== 'rollback/confirm' && (expiredAtClick || !approvalFor(gate.run, ui.now)));
  function openCard(id) { goTo('board'); selectCard(id); }
  function close(restore = false) {
    gate = null; challenge = ''; expiredAtClick = false;
    if (restore) requestAnimationFrame(() => focusTarget?.focus());
  }

  async function operate(run, action, body = {}) {
    const id = run.card_id;
    rowError = {...rowError, [id]: ''};
    pending = true;
    try {
      const response = await submit(async () => {
        const result = await post(`/runbooks/${enc(id)}/${action}`, body, 480000);
        if (action === 'rollback/prepare') { challenge = result.challenge; gate = {run, action: 'rollback/confirm'}; }
        else { close(true); await refreshBoard(); }
        await reload();
        return result;
      }, result => result.run ? 'Review the recorded rollback.' : `Run: ${result.state.replaceAll('_', ' ')}.`, host.name);
      if (!response) {
        rowError = {...rowError, [id]: ui.failure};
        await reload();
      }
    } finally {
      pending = false;
    }
  }
  function confirmGate() {
    const {run, action} = gate;
    if (action === 'rollback/confirm') return operate(run, action, {challenge});
    const approval = approvalFor(run, Date.now());
    if (!approval) { expiredAtClick = true; return; }
    operate(run, action, action === 'approve' ? approval : {});
  }
</script>

{#snippet plan(run)}
  {#if run.dry_run?.plan}
    {@const p = run.dry_run.plan}
    <dl class="kv small-kv" data-dry-run-plan>
      {#if p.type === 'apt'}
        <dt>Package changes</dt><dd>
          {#if p.upgrades.length}<ul class="plain">
            {#each p.upgrades as item (item.package)}<li class="wrap-any"><b>{item.package}</b> {item.from} → {item.to}</li>{/each}
          </ul>{:else}No package updates.{/if}
        </dd>
      {:else if p.type === 'compose'}
        <dt>Service</dt><dd class="wrap-any">{p.service} in <code>{p.directory}</code></dd>
        <dt>Image</dt><dd class="wrap-any">{p.image}</dd>
        <dt>New digest</dt><dd class="wrap-any"><code>{p.candidate_digest}</code></dd>
        <dt>Effect</dt><dd>{p.recreate ? 'Pull the image and recreate the service.' : 'The service already uses this digest.'}</dd>
      {/if}
      <dt>Dry-run hash</dt><dd class="wrap-any"><code>{run.dry_run.hash}</code></dd>
      <dt>Target fingerprint</dt><dd class="wrap-any"><code>{run.dry_run.fingerprint}</code></dd>
      <dt>Expires</dt><dd>{new Date(run.dry_run.expires_at).toLocaleString()}</dd>
    </dl>
  {/if}
{/snippet}

{#snippet row(run, controls)}
  {@const expired = ['awaiting_approval', 'approved'].includes(run.state) && !approvalFor(run, ui.now)}
  <li class="item-card stack tight" data-host-run={run.state}>
    <div class="between"><b class="wrap-any">{redactText(run.name)}</b>
      <span class="badge" data-tone={toneOf(expired ? 'stale' : run.state)}>{expired ? 'expired' : run.state.replaceAll('_', ' ')}</span>
    </div>
    {#if run.reason}<p class="note warn wrap-any" role="status">{redactText(run.reason)}</p>{/if}
    {#if expired}<p class="note warn" role="status">Start a new dry run. This result can no longer be used.</p>{/if}
    {#if controls && run.dry_run}
      <details class="disclosure flat"><summary>Dry-run plan</summary><div class="dbody">{@render plan(run)}</div></details>
    {/if}
    {#if rowError[run.card_id]}<p class="note bad wrap-any" role="alert" data-row-error>{rowError[run.card_id]}</p>{/if}
    <div class="cluster row-acts">
      <button class="btn small" onclick={() => openCard(run.card_id)}>Open card evidence</button>
      {#if controls && !expired}
        {#if run.state === 'awaiting_approval'}<button class="btn small primary" disabled={!canAct} onclick={() => gate = {run, action: 'approve'}}>Review approval</button>
        {:else if run.state === 'approved'}<button class="btn small primary" disabled={!canAct} onclick={() => gate = {run, action: 'apply'}}>Apply changes</button>
        {:else if ['rollback_offered', 'rollback_armed'].includes(run.state)}<button class="btn small" disabled={!canAct} onclick={() => operate(run, 'rollback/prepare')}>Prepare rollback</button>{/if}
      {/if}
    </div>
  </li>
{/snippet}

<section class="panel"><header><h2>Pending approvals and decisions</h2></header><div class="body">
  {#if !host.pending.length}<p class="hint">No pending approvals or decisions.</p>
  {:else}<ul class="plain stack tight">{#each host.pending as run (run.card_id)}{@render row(run, true)}{/each}</ul>{/if}
</div></section>
<section class="panel"><header><h2>Recent runs</h2></header><div class="body">
  {#if !recent.length}<p class="hint">No other recent runs.</p>
  {:else}<ul class="plain stack tight">{#each recent as run (run.card_id)}{@render row(run, false)}{/each}</ul>{/if}
  <button class="btn small" bind:this={focusTarget} onclick={reload}>Refresh run status</button>
</div></section>

{#if gate}
  {@const title = gate.action === 'approve' ? 'Approve this dry run?' : gate.action === 'apply' ? 'Apply these changes?' : 'Confirm rollback?'}
  <Dialog {title} onclose={() => close()} label="Cancel">
    <p class="wrap-any"><b>{redactText(host.name)}</b> · {redactText(gate.run.name)}</p>
    {#if gateExpired}<p class="note warn" role="alert">Approval expired. Start a new dry run to review the current plan.</p>
    {:else if gate.action === 'approve'}<p class="note info">This approves the exact plan below. It does not apply changes.</p>
    {:else if gate.action === 'apply'}<p class="note warn">The controller checks target state again. If it still matches, the controller applies the approved changes and checks health.</p>
    {:else}<p class="note warn">The controller runs the rollback recorded for this failed change. Review the original changes below.</p>{/if}
    {#if rowError[gate.run.card_id]}<p class="note bad wrap-any" role="alert">{rowError[gate.run.card_id]}</p>{/if}
    {@render plan(gate.run)}
    {#snippet foot()}
      <button class="btn primary" disabled={!canAct || gateExpired} onclick={confirmGate}>{gate.action === 'approve' ? 'Approve dry run' : gate.action === 'apply' ? 'Confirm apply' : 'Confirm rollback'}</button>
      <button class="btn" data-autofocus onclick={() => close()}>Cancel</button>
    {/snippet}
  </Dialog>
{/if}
