<script>
  import {redactText} from '../lib/format.js';
  import {summaryText, toolSummary} from '../lib/toolfmt.js';
  import {argsJson} from '../lib/chatstream.js';
  import {exactAgentOrInstallReview, isAgentOrInstall} from '../lib/agentChangeReview.js';
  import {exactExtensionReview, isExtensionChange} from '../lib/extensionChangeReview.js';
  import {ui} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import InfoNote from './InfoNote.svelte';

  let {part, cardTitle, reviewed, pending = false} = $props();
  let raw = $state(false);
  const change = $derived(isAgentOrInstall(part.name));
  const install = $derived(part.name === 'request_install');
  const extension = $derived(isExtensionChange(part.name));
  const reviewLabel = $derived(install ? 'Exact install proposal' : extension ? 'Exact extension proposal' : 'Exact agent change');
  const creation = $derived(part.name === 'agent_create');
  const canReview = $derived(!!ui.auth.principal?.id && ['operator', 'admin', 'owner'].includes(ui.auth.principal.role));
  const historical = $derived.by(() => {
    const user = ui.auth.principal?.id;
    if (!user || !canReview || pending || (!change && !extension) || reviewed || !part.transcriptSession || !part.requestId) return null;
    const id = part.requestId, name = part.name;
    return api(`/sessions/${enc(part.transcriptSession)}/approvals/${enc(id)}/review`, {cache: 'no-store'})
      .then(row => change
        ? exactAgentOrInstallReview(row, id, name, {decided: true})
        : exactExtensionReview(row, id, name, {decided: true}));
  });
</script>

{#if pending}
  <div class="between"><span class="cluster"><span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>approval</span><b>Allow <code>{part.name}</code>?</b></span>
    <InfoNote topic="tool approvals">{#if install}Approval covers only this install. If the request expires, the agent must ask again.{:else if change || creation}Approve the exact proposal before the wait ends. Chat normally waits up to 10 minutes for agent changes. If the request expires, the agent must call the tool again.{:else if extension}Approve the exact proposal before the wait ends. Chat normally waits up to 10 minutes for extension proposals. If the request expires, the agent must call the tool again.{:else}The controller waits about 45 seconds before it reports that the tool awaits approval.{/if}</InfoNote></div>
{/if}
{#if !change && !extension}
  <p class="tc-s" data-approval-summary>{redactText(summaryText(toolSummary(part.name, part.args, {cardTitle})))}</p>
  {#if typeof part.args?.command === 'string'}<pre class="tc-cmd" aria-label="Command">{redactText(part.args.command)}</pre>{/if}
{/if}
{#if creation}
  {#if typeof part.args?.system_prompt === 'string'}<p class="eyebrow">System prompt</p><pre class="tc-cmd" aria-label="System prompt">{redactText(part.args.system_prompt)}</pre>{/if}
  {#if part.args?.soul_md}<p class="eyebrow">SOUL.md</p><pre class="tc-cmd" aria-label="SOUL.md">{redactText(part.args.soul_md)}</pre>{/if}
  <p class="hint">Approval saves this definition only. It does not start the agent or grant tool access.</p>
{/if}
{#if !change && !extension}
  <div class="tc-raw-bar"><button type="button" class="btn small ghost" aria-pressed={raw} data-raw-toggle onclick={() => (raw = !raw)}>Raw</button></div>
  {#if raw}<pre aria-label="Arguments of {part.name}, exact" data-raw-args>{redactText(argsJson(part.args))}</pre>{/if}
{:else if !pending}
  {#if canReview && reviewed}
    <pre role="region" aria-label={reviewLabel}>{reviewed.text}</pre>
  {:else if canReview && historical}
    {#await historical}
      <p class="hint" role="status">Loading the exact proposal...</p>
    {:then exact}
      {#if exact}<pre role="region" aria-label={reviewLabel}>{exact.text}</pre>
      {:else}<p class="hint">The exact proposal is not available in this view.</p>{/if}
    {:catch}
      <p class="hint">The exact proposal could not be read.</p>
    {/await}
  {:else}
    <p class="hint">The exact proposal is not available in this view.</p>
  {/if}
{/if}
{#if !pending && !change && !extension && part.resources?.length}
  <pre aria-label="Permission resources">{redactText(argsJson(part.resources))}</pre>
{/if}
