<script>
  import {api, enc} from '../lib/api.js';
  let {projectId} = $props();

  async function read(id) {
    const {remotes} = await api(`/projects/${enc(id)}/git/remotes`, {cache: 'no-store'});
    if (!Array.isArray(remotes)) throw new Error('Missing remotes');
    return remotes;
  }
  let attempt = $state(0);
  const result = $derived.by(() => { void attempt; return read(projectId); });
  const sameUrls = (a, b) => a.length === b.length && a.every((url, i) => url === b[i]);
</script>

{#snippet urls(values)}
  {#each values as url}<div><code class="wrap-any">{url}</code></div>{:else}<span class="faint">No URL reported</span>{/each}
{/snippet}

{#await result}
  <p class="hint" role="status">Reading Git remotes…</p>
{:then remotes}
  {#if remotes.length}
    <ul class="plain stack tight" aria-label="Git remotes">
      {#each remotes as remote}
        <li><strong class="mono wrap-any">{remote.name}</strong>
          {#if sameUrls(remote.fetch, remote.push)}
            {@render urls(remote.fetch)}
          {:else}
            <dl class="kv small">
              <dt>Fetch</dt><dd>{@render urls(remote.fetch)}</dd>
              <dt>Push</dt><dd>{@render urls(remote.push)}</dd>
            </dl>
          {/if}
        </li>
      {/each}
    </ul>
  {:else}<p class="hint">No Git remotes configured.</p>{/if}
{:catch error}
  <p class="hint" role="status">{[404, 405, 501].includes(error.status)
    ? 'Git remotes are unavailable for this checkout on this controller.'
    : 'Could not read Git remotes.'}{error.status ? ` (HTTP ${error.status})` : ''} Check the project checkout on the controller host.</p>
  <button class="btn small" type="button" onclick={() => attempt++}>Retry Git remotes</button>
{/await}
