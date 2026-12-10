<script>
  import {post} from '../lib/api.js';
  import {approvalPath} from '../lib/chatstream.js';
  import {approvalBody, isAgentChange} from '../lib/agentChangeReview.js';
  import {isExtensionChange} from '../lib/extensionChangeReview.js';
  import {need, submit, ui} from '../lib/store.svelte.js';
  import AgentChangeReview from './AgentChangeReview.svelte';
  import ExtensionChangeReview from './ExtensionChangeReview.svelte';
  import ApprovalChoices from './ApprovalChoices.svelte';
  import ApprovalDetails from './ApprovalDetails.svelte';
  import ApprovalDisclosure from './ApprovalDisclosure.svelte';

  let {part, cardTitle, live = false, readOnly = false} = $props();
  let local = $state(null), sending = $state(false), error = $state('');
  let lastPrincipal;
  $effect(() => {
    const principal = ui.auth.principal;
    const current = principal ? `${principal.id}:${principal.role}` : '';
    if (current !== lastPrincipal) {
      lastPrincipal = current;
      if (local?.reviewed) delete local.reviewed;
    }
  });
  const change = $derived(isAgentChange(part.name));
  const extension = $derived(isExtensionChange(part.name));
  const exact = $derived(change || extension);
  const creation = $derived(part.name === 'agent_create');
  const state = $derived(['approved', 'denied', 'expired'].includes(part.decision) ? part.decision : local?.state);
  const disabled = $derived(readOnly || !part.requestId || sending || !!need('POST', '/permissions/approvals/id/approve')
    || (creation && !['operator', 'admin', 'owner'].includes(ui.auth.principal?.role)));

  async function decide(verb, remember, hash, reviewed) {
    if (disabled || state) return;
    const principal = ui.auth.principal;
    sending = true; error = '';
    const ok = await submit(() => post(approvalPath(part.requestId, verb), approvalBody(part.name, verb, remember, hash)),
      `Approval ${verb === 'approve' ? 'granted' : 'denied'}.`, part.name, {concurrent: true});
    if (ok) local = {state: verb === 'approve' ? 'approved' : 'denied', remembered: verb === 'approve' && remember === 'project', reviewed: principal === ui.auth.principal ? reviewed : undefined};
    else error = ui.failure;
    sending = false;
  }
</script>

<div class:appr={!state} data-card-approval={part.requestId}>
  {#if state}
    <ApprovalDisclosure name={part.name} args={part.args} {state} remembered={part.remembered || local?.remembered} {cardTitle}>
      <ApprovalDetails {part} {cardTitle} reviewed={ui.auth.principal ? local?.reviewed : undefined} />
    </ApprovalDisclosure>
  {:else}
    <ApprovalDetails {part} {cardTitle} pending />
    {#if live && part.orphan}<p class="hint">The tool is no longer waiting here.</p>
    {:else}
      {#snippet actions(hash, reviewed)}
        <div class="cluster">
          <ApprovalChoices resources={exact ? [] : part.resources} options={exact ? [] : part.options} disabled={disabled || (exact && !hash)} onapprove={remember => decide('approve', remember, hash, reviewed)} />
          <button type="button" class="btn small danger" {disabled} onclick={() => decide('deny', undefined, undefined, reviewed)}>Deny</button>
        </div>
      {/snippet}
      {#if change}<AgentChangeReview requestId={part.requestId} tool={part.name} {actions} />
      {:else if extension}<ExtensionChangeReview requestId={part.requestId} tool={part.name} {actions} />
      {:else}{@render actions()}{/if}
      {#if error}<p class="note bad slim" role="alert">{error}</p>{/if}
    {/if}
  {/if}
</div>
