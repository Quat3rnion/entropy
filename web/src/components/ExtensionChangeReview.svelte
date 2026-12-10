<script>
  // Honest review of an agent-proposed extension change (skill, MCP
  // registration, plugin) in the pending-approvals surface. The controller
  // already keeps secrets out of the preview (MCP stdio carries env NAMES
  // only); this renders what the proposal binds and offers the exact preview.
  import {ui} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {exactExtensionReview, sourceLines} from '../lib/extensionChangeReview.js';
  import {toolExact} from '../lib/tool-text.js';

  let {row, requestId, tool, actions} = $props();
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

  const DOMAIN_LABEL = {skill: 'skill', mcp: 'MCP server', plugin: 'plugin'};

  // What approval stages, in this domain's words. Staged records stay inert:
  // nothing is enabled, connected, trusted, granted, built or run.
  function stagedNote(review) {
    if (review.action === 'remove')
      return `Approving removes that exact record. Removal is refused while it is still in use.`;
    if (review.domain === 'plugin')
      return 'Approving stages the package DISABLED and untrusted: no build, no connect, nothing runs.';
    if (review.domain === 'mcp')
      return 'Approving stages the registration untrusted and not connected: no secret, no process, no request.';
    return 'Approving stages the skill untrusted and not enabled: nothing runs, connects or is granted.';
  }
</script>

{#snippet reviewed(review)}
  {#if review}
    <div class="stack tight">
      <h3 class="wrap-any">{review.action === 'remove' ? 'Remove' : 'Proposed'} {review.scope === 'project' ? 'project' : 'global'} {DOMAIN_LABEL[review.domain]}: {review.name}</h3>
      <p class="note warn slim">{stagedNote(review)}</p>
      <dl class="kv small-kv" data-extension-review>
        <dt>Kind</dt><dd>{DOMAIN_LABEL[review.domain]} · {review.action === 'remove' ? 'removal' : 'staging'}</dd>
        <dt>Scope</dt><dd>{review.scope === 'project' ? `project ${toolExact(review.projectId)}` : 'global (every project)'}</dd>
        {#each sourceLines(review.source) as line (line.label)}
          <dt>{line.label}</dt><dd class="wrap-any">{line.value}</dd>
        {/each}
        {#if review.action === 'add'}
          <dt>Content digest</dt><dd><code class="wrap-any">{review.contentDigest}</code></dd>
        {:else}
          <dt>Stored record digest</dt><dd><code class="wrap-any">{review.beforeRevision}</code></dd>
        {/if}
        {#if review.plugin}
          <dt>Manifest id</dt><dd class="wrap-any">{review.plugin.id}</dd>
          <dt>Manifest scope</dt><dd>{review.plugin.scope}</dd>
          <dt>Runtime</dt><dd>{review.plugin.runtime}</dd>
        {/if}
      </dl>
      <details data-extension-exact>
        <summary>Exact preview the approval binds to</summary>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex (The bounded preview scrolls with the arrow keys.) -->
        <pre role="region" tabindex="0" aria-label="Exact extension proposal">{review.text}</pre>
      </details>
    </div>
  {:else}
    <p class="note warn slim">Approval is unavailable. The controller did not provide a complete extension proposal and review hash.</p>
  {/if}
  {#key review?.hash}{@render actions(review?.hash, review)}{/key}
{/snippet}

{#if !operator}
  <p class="note warn slim">Sign in as an Operator, Admin, or Owner to review this extension proposal.</p>
  {@render actions()}
{:else if pending}
  {#await pending}
    <p class="hint" role="status">Loading the extension proposal for review...</p>
    {@render actions()}
  {:then result}
    {#if result === undefined}
      <p class="note warn slim" role="status" data-not-pending>This request is no longer pending. It was decided or expired in another place, for example in Control Center, Permissions.</p>
      {@render actions()}
    {:else}{@render reviewed(exactExtensionReview(result, requestId, tool))}{/if}
  {:catch}
    <p class="note warn slim" role="alert">Could not load the extension proposal. <button type="button" class="link" onclick={() => attempt++}>Retry</button></p>
    {@render actions()}
  {/await}
{:else}
  {@render reviewed(exactExtensionReview(row, requestId, tool))}
{/if}