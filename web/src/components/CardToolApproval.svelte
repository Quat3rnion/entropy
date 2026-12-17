<script>
  import {post} from '../lib/api.js';
  import {approvalPath} from '../lib/chatstream.js';
  import {approvalBody, isAgentOrInstall} from '../lib/agentChangeReview.js';
  import {isExtensionChange} from '../lib/extensionChangeReview.js';
  import {need, submit, ui} from '../lib/store.svelte.js';
  import {bindRequest, sameRequest} from '../lib/approvalGrant.js';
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
  const change = $derived(isAgentOrInstall(part.name));
  const extension = $derived(isExtensionChange(part.name));
  const exact = $derived(change || extension);
  const creation = $derived(part.name === 'agent_create');
  // t_f72b10cd: transcript rows are keyed by position, so this component can be handed another request. Local decision state,
  // errors and a confirmation belong to the request they were made for; a different request starts clean.
  let boundTo = null;
  $effect(() => {
    const next = bindRequest(part.requestId, part.name), changed = boundTo && (boundTo.requestId !== next.requestId || boundTo.tool !== next.tool);
    boundTo = next;
    if (changed) { local = null; error = ''; }
  });
  const mine = $derived(local && sameRequest(local.bound, part.requestId, part.name) ? local : null);
  const state = $derived(['approved', 'denied', 'expired'].includes(part.decision) ? part.decision : mine?.state);
  const disabled = $derived(readOnly || !part.requestId || sending || !!need('POST', '/permissions/approvals/id/approve')
    || (creation && !['operator', 'admin', 'owner'].includes(ui.auth.principal?.role)));

  async function decide(verb, remember, hash, reviewed, chosen) {
    const bound = bindRequest(part.requestId, part.name);
    if (disabled || state || (chosen && !sameRequest(chosen, bound.requestId, bound.tool))) return;
    const principal = ui.auth.principal;
    sending = true; error = '';
    const ok = await submit(() => post(approvalPath(bound.requestId, verb), approvalBody(bound.tool, verb, remember, hash)),
      `Approval ${verb === 'approve' ? 'granted' : 'denied'}.`, bound.tool, {concurrent: true});
    sending = false;
    if (!sameRequest(bound, part.requestId, part.name)) return;
    if (ok) local = {bound, state: verb === 'approve' ? 'approved' : 'denied', remembered: verb === 'approve' && remember === 'project', reviewed: principal === ui.auth.principal ? reviewed : undefined};
    else error = ui.failure;
  }
</script>

<div class:appr={!state} data-card-approval={part.requestId}>
  {#if state}
    <ApprovalDisclosure name={part.name} args={part.args} {state} remembered={part.remembered || mine?.remembered} {cardTitle}>
      <ApprovalDetails {part} {cardTitle} reviewed={ui.auth.principal ? mine?.reviewed : undefined} />
    </ApprovalDisclosure>
  {:else}
    <ApprovalDetails {part} {cardTitle} pending />
    {#if live && part.orphan}<p class="hint">The tool is no longer waiting here.</p>
    {:else}
      {#snippet actions(hash, reviewed)}
        <div class="cluster">
          <ApprovalChoices resources={exact ? [] : part.resources} options={exact ? [] : part.options} disabled={disabled || (exact && !hash)} requestId={part.requestId} tool={part.name} onapprove={(remember, chosen) => decide('approve', remember, hash, reviewed, chosen)} />
          <button type="button" class="btn small danger" {disabled} onclick={() => decide('deny', undefined, undefined, reviewed, bindRequest(part.requestId, part.name))}>Deny</button>
        </div>
      {/snippet}
      {#if change}<AgentChangeReview requestId={part.requestId} tool={part.name} {actions} />
      {:else if extension}<ExtensionChangeReview requestId={part.requestId} tool={part.name} {actions} />
      {:else}{@render actions()}{/if}
      {#if error}<p class="note bad slim" role="alert">{error}</p>{/if}
    {/if}
  {/if}
</div>
