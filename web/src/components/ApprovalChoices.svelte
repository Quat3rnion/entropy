<script>
  import {redactText} from '../lib/format.js';
  import {PERMISSION_FIELDS} from '../lib/orchestrator.js';
  let {resources = [], options = [], disabled = false, onapprove, confirm = false} = $props();
  let remember = $state('once'), armed = $state(false);
  const labels = {once: 'Once', session: 'This session', project: 'Always for this project'};
  const selected = $derived(options.includes(remember) ? remember : 'once');
  function approve() {
    if (confirm && !armed) { armed = true; return; }
    armed = false;
    onapprove(selected);
  }
</script>

{#if resources.some(r => PERMISSION_FIELDS.some(field => r[field]))}
  <ul class="plain stack tight" aria-label="Permission resources">
    {#each resources as resource}
      {#if PERMISSION_FIELDS.some(field => resource[field])}
        <li class="hint wrap-any">{PERMISSION_FIELDS.filter(field => resource[field]).map(field => `${field}: ${redactText(resource[field])}`).join(' · ')}</li>
      {/if}
    {/each}
  </ul>
{/if}
<div class="cluster">
  {#if options.length > 1}
    <label class="sel"><span class="sr">Approve for</span>
      <select {disabled} bind:value={remember} onchange={() => armed = false}>
        {#each options as option (option)}<option value={option}>{labels[option]}</option>{/each}
      </select>
    </label>
  {/if}
  <button type="button" class="btn small primary" data-approve {disabled} onclick={approve} onblur={() => armed = false}>{armed ? 'Confirm approve' : 'Approve'}</button>
</div>
