<script>
  import {accounts} from '../lib/experiment.js';
  import {clock, redactDeep} from '../lib/format.js';
  import Combo from './Combo.svelte';
  import {modelLabel} from '../lib/routing.js';
  import ConfirmButton from './ConfirmButton.svelte';
  let {view, actor, name, status, request, send, busy, launching} = $props();
  const exp = $derived(view.experiment);
  const contract = $derived(exp.contract);
  const variant = $derived(Object.hasOwn(exp.variants,name) ? exp.variants[name] : null);
  const revision = $derived(variant?.snapshots.at(-1)?.revision);
  let providers = $state.raw(null), loading = $state(false), error = $state('');
  let provider = $state(''), protocol = $state('direct'), account = $state(''), policy = $state('');
  let turns = $state(), micros = $state(), seconds = $state();
  const current = $derived(providers?.find(p => p.provider === provider));
  const options = $derived(accounts(current,protocol,variant?.author === actor));
  const login = $derived(options.find(o => o.value === account));
  async function load() {
    loading = true; error = ''; provider = account = policy = '';
    try { providers = (await request('providers_view')).providers; }
    catch (e) { error = e.message; }
    finally { loading = false; }
  }
  async function approve(event) {
    event.preventDefault();
    if (!login || !revision || busy) return;
    const limits = {provider,scope:login.scope,turns,micros,deadline:Math.min(contract.deadline,Math.floor(Date.now()/1000)+seconds)};
    if (protocol !== 'direct') limits.bridge = {protocol,account,policy};
    if (await send('agent_approve',{variant:name,revision,limits})) {
      providers = null; account = provider = policy = '';
    }
  }
</script>

<section class="panel" data-experiment-agents>
  <header><h3>Agent history</h3><span class="hint">{view.agents.length} tasks</span></header>
  <div class="body">
    {#each [...view.agents].reverse() as task (task.id)}
      <article class="stack tight">
        <div class="between"><b>{task.variant} · {task.state}</b><span>{task.turns} / {task.limits.turns} turns</span></div>
        <p class="hint">{task.limits.provider} · {task.limits.scope} · {task.limits.bridge?.protocol ?? 'Direct'} · {task.actor}</p>
        <p>{task.cost_status === 'unavailable' ? 'Cost unavailable. ' : ''}{task.reserved_or_spent_micros} µUSD reserved or spent</p>
        <details class="disclosure">
          <summary>Task, limits and output</summary>
          <p>Task <code>{task.id}</code> · Revision <code>{task.revision}</code></p>
          <p>Heartbeat: {task.heartbeat ? clock(task.heartbeat*1000) : 'Unavailable'}</p>
          <pre>{JSON.stringify(redactDeep({limits:task.limits,result:task.result}),null,2)}</pre>
        </details>
        {#if task.state === 'unknown'}
          <p class="note warn">Outcome unknown. Do not restart. Ask the owner to verify the outcome and reconcile the task.</p>
        {:else if status.can_edit && ['approved','running'].includes(task.state)}
          <div class="cluster">
            {#if task.state === 'approved' && actor === task.actor && !exp.decision}
              <ConfirmButton small danger={false} label="Start agent" confirmLabel="Confirm start" disabled={busy || launching || task.cancel_requested}
                onconfirm={() => send('agent_start',{id:task.id})} />
            {/if}
            {#if actor === task.actor || status.can_enable}
              <ConfirmButton small label={task.cancel_requested ? 'Cancel requested' : 'Cancel agent'} confirmLabel="Confirm cancel" disabled={busy || task.cancel_requested}
                onconfirm={() => send('agent_cancel',{id:task.id})} />
            {/if}
          </div>
        {/if}
      </article>
    {:else}<p class="hint">No agent tasks.</p>{/each}
    {#if status.can_approve && !exp.decision && contract?.tools.includes('agent') && revision}
      <div class="stack tight">
        <h4>Agent approval · {name}</h4>
        <p class="mono">{revision}</p>
        <button class="btn small" disabled={loading || busy} onclick={load}>{loading ? 'Loading…' : providers ? 'Refresh accounts' : 'Select provider and account'}</button>
        {#if error}<p class="note bad" role="alert">{error}</p>{/if}
        {#if providers}
          <form class="form" onsubmit={approve}>
            <Combo label="Agent provider" options={providers.filter(p => p.enabled && p.configured).map(p => ({value:p.provider,label:modelLabel(p.name, p.model),model:p.model,provider:p.name}))}
              value={provider} onchange={value => { provider = value; account = policy = ''; }} empty="No enabled providers in this project’s allowlist." />
            <label class="field"><span>Connection</span>
              <select bind:value={protocol} onchange={() => { account = policy = ''; }}>
                <option value="direct">Direct</option><option value="codex">Codex app-server</option><option value="acp">Antigravity ACP</option>
              </select>
            </label>
            <Combo label="Agent account" {options} value={account} onchange={value => { account = value; policy = ''; }}
              empty={current ? 'No matching account. Configure credentials with the protected CLI.' : 'Select a provider.'} />
            {#if protocol !== 'direct'}
              <label class="field"><span>Billing safeguard</span>
                <select bind:value={policy} required>
                  <option value="">Select a safeguard</option><option value="flat_rate_no_overage">Flat rate, no overages</option><option value="hard_cap">Enforced spending cap</option>
                </select>
              </label>
            {/if}
            <label class="field"><span>Maximum turns</span><input type="number" min="1" step="1" required bind:value={turns} /></label>
            <label class="field"><span>Maximum cost (µUSD)</span><input type="number" min="1" max={contract.model_budget_micros} step="1" required bind:value={micros} /></label>
            <label class="field"><span>Time limit (seconds, capped at the contract deadline)</span><input type="number" min="1" step="1" required bind:value={seconds} /></label>
            <button class="btn small" disabled={!login || busy || loading || (protocol !== 'direct' && !policy)}>Approve agent task</button>
          </form>
        {/if}
      </div>
    {/if}
    <details class="disclosure">
      <summary>Shell access</summary>
      <p>There is no interactive experiment shell in this panel. Host access requires a separate, time-limited grant. Check the task output for recorded commands.</p>
    </details>
  </div>
</section>
