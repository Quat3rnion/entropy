<script>
  import {tick} from 'svelte';
  import {api} from '../lib/api.js';
  import {redactText} from '../lib/format.js';
  import {PERMISSION_FIELDS} from '../lib/orchestrator.js';
  import {bindRequest, grantSentence, grantTarget, sameRequest} from '../lib/approvalGrant.js';
  import {projectLabel} from '../lib/store.svelte.js';
  // 1.09: with requestId and tool, "Always for this project" opens a confirmation that names the tool, agent, project and
  // duration, read from the pending request. PermissionsView also confirms short-lived decisions.
  let {resources = [], options = [], disabled = false, onapprove, confirm = false, requestId = '', tool = ''} = $props();
  let remember = $state('once'), armed = $state(false);
  let grant = $state(null), approveButton = $state(null), grantPanel = $state(null), lookup = 0;
  const labels = {once: 'Once', session: 'This session', project: 'Always for this project'};
  const selected = $derived(options.includes(remember) ? remember : 'once');
  const uid = 'gr-' + Math.random().toString(36).slice(2, 8);

  // t_f72b10cd: the open confirmation, the scope choice and an armed press belong to one request. When the row shows another
  // request (a transcript row keyed by position), they are dropped, so a confirmation never approves a request it did not name.
  let boundTo = null;
  $effect(() => {
    const next = bindRequest(requestId, tool), changed = boundTo && (boundTo.requestId !== next.requestId || boundTo.tool !== next.tool);
    boundTo = next;
    if (changed) { lookup++; grant = null; armed = false; remember = 'once'; }
  });
  async function openGrant() {
    const my = ++lookup;
    grant = {state: 'loading', target: null, bound: bindRequest(requestId, tool)};
    await tick(); grantPanel?.focus();
    try {
      const target = grantTarget(await api('/permissions/pending', {cache: 'no-store'}), requestId, tool);
      if (my !== lookup || !grant || !sameRequest(grant.bound, requestId, tool)) return;
      grant = target ? {...grant, state: 'ready', target} : {...grant, state: 'missing', target: null};
    } catch {
      if (my === lookup && grant) grant = {...grant, state: 'error', target: null};
    }
  }
  async function closeGrant(focus = true) {
    lookup++; grant = null;
    if (focus) { await tick(); approveButton?.focus(); }
  }
  function approve() {
    if (disabled) return;
    if (selected === 'project') { armed = false; if (requestId && tool) void openGrant(); return; }
    if (confirm && !armed) { armed = true; return; }
    armed = false;
    onapprove(selected, bindRequest(requestId, tool));
  }
  function confirmGrant() {
    if (disabled || grant?.state !== 'ready' || selected !== 'project') return;
    const bound = grant.bound;
    lookup++; grant = null;
    if (!sameRequest(bound, requestId, tool)) return;
    onapprove('project', bound);
  }
  $effect(() => { if (disabled && grant) void closeGrant(false); });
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
      <select {disabled} bind:value={remember} onchange={() => { armed = false; if (grant) void closeGrant(false); }}>
        {#each options as option (option)}<option value={option}>{labels[option]}</option>{/each}
      </select>
    </label>
  {/if}
  <button type="button" class="btn small primary" data-approve {disabled} bind:this={approveButton} aria-expanded={selected === 'project' && requestId ? !!grant : undefined}
    aria-controls={grant ? uid : undefined} onclick={approve} onblur={() => armed = false}>{armed ? 'Confirm approve' : 'Approve'}</button>
</div>
{#if grant}
  <!-- Escape from a button inside the group cancels the grant; the group itself is a focus target, not a control. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div class="note warn slim stack tight grant" id={uid} role="group" aria-labelledby="{uid}-h" tabindex="-1" data-grant-confirm={grant.state}
    bind:this={grantPanel} onkeydown={e => { if (e.key === 'Escape') { e.stopPropagation(); void closeGrant(); } }}>
    <b id="{uid}-h">Always allow for this project?</b>
    {#if grant.state === 'loading'}<p class="hint" role="status">Reading the project of this request...</p>
    {:else if grant.state === 'ready'}
      <p class="wrap-any" data-grant-text>{grantSentence({tool, agent: grant.target?.agent, project: grant.target ? projectLabel(grant.target.project) : ''})}</p>
    {:else}
      <p class="wrap-any" role="alert">{grant.state === 'missing'
        ? 'This request no longer offers a project grant. It may have been decided or expired.'
        : 'The project of this request could not be read.'} Choose Once or This session, or try again later.</p>
    {/if}
    <div class="cluster">
      <button type="button" class="btn small primary" data-grant-confirm-btn disabled={disabled || grant.state !== 'ready'} onclick={confirmGrant}>Confirm approve for this project</button>
      <button type="button" class="btn small ghost" onclick={() => closeGrant()}>Cancel</button>
    </div>
  </div>
{/if}

<style>
  .grant { margin: 0; }
  .grant:focus { outline: none; }
  .grant:focus-visible { outline: 2px solid var(--focus); outline-offset: 2px; }
  .grant p { margin: 0; }
</style>
