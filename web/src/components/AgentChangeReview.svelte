<script>
  import {ui} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {exactAgentOrInstallReview} from '../lib/agentChangeReview.js';

  let {row, requestId, tool, actions} = $props();
  const install = $derived(tool === 'request_install');
  const subject = $derived(install ? 'install proposal' : 'agent change');
  let attempt = $state(0);
  const role = $derived(ui.auth.principal?.role);
  const operator = $derived(!!ui.auth.principal?.id && ['operator', 'admin', 'owner'].includes(role));
  // Chat stream arguments are not an exact review. Fetch only after sign-in;
  // do not copy the response into the transcript or browser storage.
  const pending = $derived.by(() => {
    attempt;
    const principal = ui.auth.principal?.id;
    if (operator && principal && requestId && row === undefined)
      return api('/permissions/pending', {cache: 'no-store'}).then(rows => rows.find(r => r.id === requestId));
  });
</script>

{#snippet reviewed(review)}
  {#if review}
    <div class="stack tight" class:install>
      {#if install}
        <h3 class="wrap-any">Install {review.name} {review.version} from {review.source}?</h3>
        <p class="wrap-any"><b>{review.agent}</b> asks: {review.reason}</p>
        <p class="wrap-any">Project: <b>{review.project}</b><br />Workstation: <code>{review.workstation}</code></p>
        <p>This install persists only on this project workstation. It does not install anything on the host or grant general network access.</p>
        {#if review.registry}
          <p class="note warn slim">The installer resolves dependencies from the public registry at install time.{review.source === 'crates.io' ? ' Crate build scripts run in an isolated sandbox.' : ''}</p>
        {/if}
        <p class="hint">Approval applies once. If the request expires, the agent must ask again.</p>
        <details>
          <summary>Exact install proposal and source details</summary>
          <!-- svelte-ignore a11y_no_noninteractive_tabindex (The bounded preview scrolls with the arrow keys.) -->
          <pre role="region" tabindex="0" aria-label="Exact install proposal">{review.text}</pre>
        </details>
      {:else if review.policy}
        <h3 class="wrap-any">Replace tool policy: {review.name}</h3>
        <p class="note warn slim">This policy applies to every definition named <b class="wrap-any">{review.name}</b>, across all projects. Only a signed-in Admin or Owner can approve this change, and only once.</p>
      {:else}
        <h3 class="wrap-any">{tool === 'agent_edit' ? 'Edit' : 'Delete'} {review.scope} agent: {review.name}</h3>
      {/if}
      {#if !install}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex (The bounded preview scrolls with the arrow keys.) -->
        <pre role="region" tabindex="0" aria-label="Exact agent change">{review.text}</pre>
      {/if}
    </div>
  {:else}
    <p class="note warn slim">Approval is unavailable. The controller did not provide a complete proposal and review hash.</p>
  {/if}
  {#key review?.hash}{@render actions(review?.policy && !['admin', 'owner'].includes(role) ? undefined : review?.hash, review)}{/key}
{/snippet}
{#if !operator}
  <p class="note warn slim">Sign in as an Operator, Admin, or Owner to review this {subject}.</p>
  {@render actions()}
{:else if pending}
  {#await pending}
    <p class="hint" role="status">Loading the {subject} for review...</p>
    {@render actions()}
  {:then result}
    {#if result === undefined}
      <p class="note warn slim" role="status" data-not-pending>This request is no longer pending. It was decided or expired in another place, for example in Control Center, Permissions.</p>
      {@render actions()}
    {:else}{@render reviewed(exactAgentOrInstallReview(result, requestId, tool))}{/if}
  {:catch}
    <p class="note warn slim" role="alert">Could not load the {subject}. <button type="button" class="link" onclick={() => attempt++}>Retry</button></p>
    {@render actions()}
  {/await}
{:else}
  {@render reviewed(exactAgentOrInstallReview(row, requestId, tool))}
{/if}

<style>
  .install { color: var(--text); }
</style>
