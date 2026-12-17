<script>
  import {redactText} from '../lib/format.js';
  import {summaryText, toolSummary} from '../lib/toolfmt.js';
  import {isAgentChange} from '../lib/agentChangeReview.js';
  import {isExtensionChange} from '../lib/extensionChangeReview.js';

  let {name, args, state: decision, remembered = false, cardTitle, children} = $props();
  let open = $state(false);
  // Exact-approval tools keep a fixed honest line: the streamed arguments are
  // display-only, and the reviewed proposal is what the details show.
  const summary = $derived(name === 'request_install' ? 'Install on the agent workstation' : isAgentChange(name)
    ? (name === 'agent_edit' ? 'Edit agent definition or policy' : 'Delete agent definition')
    : isExtensionChange(name)
      ? 'Propose an extension change'
      : redactText(summaryText(toolSummary(name, args, {cardTitle}))));
</script>

<details class="approval-line" data-approval-disclosure bind:open>
  <summary aria-label="Approval: {name}, {decision}{remembered ? ', remembered' : ''}: {summary}">
    <span class="badge" data-tone={decision === 'approved' ? 'ok' : 'warn'}>approval</span>
    <code class="truncate">{name}</code>
    <span class="truncate hint xs" title={summary}>{summary}</span>
    <span class="xs result" role="status" data-decision>{decision}{remembered ? ' · remembered' : ''}</span>
  </summary>
  {#if open}{@render children?.()}{/if}
</details>

<style>
  .approval-line { min-width: 0; }
  summary { display: grid; align-items: center; grid-template-columns: auto minmax(0, max-content) minmax(0, 1fr) auto; gap: .4rem; cursor: pointer; padding: .25rem 0; }
  summary::-webkit-details-marker { display: none; }
  .result { white-space: nowrap; }
  .result::after { content: ' ▸'; }
  details[open] .result::after { content: ' ▾'; }
</style>
