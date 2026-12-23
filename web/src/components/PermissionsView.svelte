<script>
  // Per-agent tool permissions (GET and PUT /api/permissions/:agent) and the approvals waiting for an operator decision.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import {leaveDrafts} from '../lib/unsaved.js';
  import Combo from './Combo.svelte';
  import AgentPermissionEditor from './AgentPermissionEditor.svelte';
  import ApprovalChoices from './ApprovalChoices.svelte';
  import AgentChangeReview from './AgentChangeReview.svelte';
  import ExtensionChangeReview from './ExtensionChangeReview.svelte';
  import {approvalBody, isAgentOrInstall, requiresExactReview as exactReview} from '../lib/agentChangeReview.js';
  import {isExtensionChange} from '../lib/extensionChangeReview.js';
  import {ui, submit, refreshAgents, projectLabel} from '../lib/store.svelte.js';
  import {api, post, enc, outcomeUnknown} from '../lib/api.js';
  import {relTime, clock, shortId} from '../lib/format.js';
  import {permissionAgents, PERMISSION_FIELDS} from '../lib/orchestrator.js';
  import {approvalScope} from '../lib/approvalScope.js';
  // CC-11: the pending list carries no argument preview. Say so, and point to the resources when the controller sent them.
  const hasResources = r => !exactReview(r.tool) && (r.resources ?? []).some(x => PERMISSION_FIELDS.some(f => x[f]));
  let agent = $state(''), editor = $state(), dirty = $state(false);
  let pending = $state(null), pendErr = $state(''), decideErr = $state(''), decided = $state(''), filter = $state('all'), cleared = $state('');
  const choices = $derived(permissionAgents({orchestrator: ui.agentsGlobal?.name ?? 'orchestrator', agents: ui.agents ?? []}));
  // 1.03: a filter whose agent has nothing left falls back to all agents, so no request hides behind an unreachable selector.
  const scope = $derived(approvalScope(pending, filter));

  async function loadPending() {
    try {
      const rows = await api('/permissions/pending'), next = approvalScope(rows, filter);
      pending = rows; pendErr = '';
      if (next.cleared) { filter = 'all'; cleared = rows.length ? next.cleared : ''; }
    } catch (e) { pendErr = e.message; }
  }
  onMount(() => { refreshAgents(); loadPending(); const t = setInterval(() => !document.hidden && !ui.busy && loadPending(), 5000); return () => clearInterval(t); });
  const decide = (r, verb, remember, reviewedHash) => submit(async () => {
    const body = approvalBody(r.tool, verb, r.remember_options?.length && remember, reviewedHash);
    await post(`/permissions/approvals/${enc(r.id)}/${verb}`, body);
  }, `${verb === 'approve' ? 'Approved' : 'Denied'} ${r.tool} for ${r.agent}.`, r.agent).then(async ok => {
    decideErr = ok ? '' : ui.failure; decided = `${verb === 'approve' ? 'Approve' : 'Deny'} ${r.tool} for ${r.agent}`;
    if ((ok || outcomeUnknown(decideErr)) && remember === 'project' && agent === r.agent && !dirty) await editor?.reload();
    await loadPending(); return ok;
  });
</script>

<div class="stack">
  <p class="hint"><b>The controller enforces tool permissions.</b><InfoNote topic="tool permissions"><b>The controller enforces tool permissions.</b> This page edits the policy and records your decisions. An agent that has no saved policy is denied everything, and a saved policy that denies everything denies the same way, so this page asks the controller which one it is.</InfoNote></p>

  <section class="panel" aria-labelledby="tp-h">
    <header><h2 id="tp-h">Tool permissions</h2></header>
    <div class="body">
      <Combo label="Agent" bind:value={() => agent, v => { if (v === agent || leaveDrafts('policy')) agent = v; }} options={choices} loading={ui.agents === null && !ui.agentsError} error={ui.agentsError}
        empty="No agent is defined. Define one in Agents first." placeholder="Search agents by name" hint="Permissions are kept per agent name. The list shows the orchestrator and every defined agent." />
      <AgentPermissionEditor {agent} bind:this={editor} ondirty={value => dirty = value} />
    </div>
  </section>

  <section class="panel" aria-labelledby="pa-h">
    <header><h2 id="pa-h">Pending approvals {#if pending}{#if scope.filter === 'all'}<span class="count">{scope.total}</span>{:else}<span class="count" aria-label="{scope.shown.length} shown of {scope.total} pending">{scope.shown.length} of {scope.total}</span>{/if}{/if}</h2>
      <div class="cluster">
        {#if scope.selectable}<label class="sel"><span class="sr">Show agent</span><select bind:value={filter} onchange={() => cleared = ''}><option value="all">All agents</option>{#each scope.agents as a (a)}<option value={a}>{a}</option>{/each}</select></label>{/if}
        <button class="btn small" onclick={loadPending}>Refresh</button></div></header>
    <div class="body">
      <p class="hint">To decide an agent creation request, open its approval card in Chat and review the proposed definition.</p>
      {#if pendErr}<p class="note bad" role="alert">{pendErr.includes('(404)') ? 'This controller has no approvals endpoint (HTTP 404). ' : 'Approvals could not be read. '}{pendErr}</p>
      {:else if !pending}<p class="hint">Loading approvals...</p>
      {:else if !pending.length}<div class="empty left"><h3>Nothing is waiting</h3><p>An agent asks here when its policy says <code>ask</code> for a tool. Approved and denied requests leave this list.</p></div>
      {:else}
        {#if cleared && scope.filter === 'all' && !scope.agents.includes(cleared)}<p class="hint" role="status" data-filter-cleared>No request from <b class="wrap-any">{cleared}</b> is waiting. Showing all agents.</p>{/if}
        <ul class="plain stack tight" aria-label="Pending approvals, oldest first">
          {#each scope.shown as r (r.id)}
            <li class="item-card" data-approval={r.id}>
              <div class="between"><span class="cluster"><span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>pending</span><b>{r.agent}</b> asks to run <code>{r.tool}</code></span>
                <time class="faint xs" datetime={r.created_at} title={clock(r.created_at)}>{relTime(r.created_at, ui.now)}</time></div>
              <dl class="kv small-kv">
                {#if r.project}<dt>Project</dt><dd>{projectLabel(r.project)}</dd>{/if}
                {#if r.session}<dt>Session</dt><dd><code class="faint" title={r.session}>{shortId(r.session)}</code></dd>{/if}
                <dt>Arguments</dt><dd data-approval-args>
                  {#if isExtensionChange(r.tool) || r.tool === 'request_install'}The exact proposal is reviewed below; the decision binds to its hash.
                  {:else}{#if hasResources(r)}The resources below come from the arguments. {/if}<span class="muted">The controller does not send the arguments, only their hash.</span>{/if}
                </dd>
                <dt>Arguments hash</dt><dd><code class="wrap-any">{r.arguments_hash || 'none'}</code></dd><dt>Request</dt><dd><code class="faint">{shortId(r.id)}</code></dd>
              </dl>
              {#snippet actions(reviewedHash)}
                <div class="cluster">
                  <ApprovalChoices requestId={r.id} tool={r.tool} resources={exactReview(r.tool) ? [] : r.resources} options={exactReview(r.tool) ? [] : r.remember_options} disabled={ui.busy || (exactReview(r.tool) && !reviewedHash)} confirm onapprove={remember => decide(r, 'approve', remember, reviewedHash)} />
                  <button class="btn small danger" disabled={ui.busy} onclick={() => decide(r, 'deny')} aria-label="Deny {r.tool} for {r.agent}">Deny</button></div>
              {/snippet}
              {#if isAgentOrInstall(r.tool)}<AgentChangeReview row={r} requestId={r.id} tool={r.tool} {actions} />
              {:else if isExtensionChange(r.tool)}<ExtensionChangeReview row={r} requestId={r.id} tool={r.tool} {actions} />
              {:else}{@render actions()}{/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if outcomeUnknown(decideErr)}<p class="note warn wrap-any" role="alert" data-decide-error><b>Result not known.</b> {decided}: {decideErr} {pendErr ? 'The list could not be read again.' : 'The list was read again: a request that is still in it has no recorded decision yet.'}</p>
      {:else if decideErr}<p class="note bad" role="alert" data-decide-error>The decision was not recorded: {decideErr}</p>{/if}
    </div>
  </section>
</div>
