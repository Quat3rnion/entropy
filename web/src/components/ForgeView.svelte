<script>
  import NoProject from './NoProject.svelte';
  import GitLabView from './GitLabView.svelte';
  import GitHubConnection from './GitHubConnection.svelte';
  import ConnectedForge from './ConnectedForge.svelte';
  import ForgeUpstreams from './ForgeUpstreams.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {forgeSource} from '../lib/forgeSource.js';
  let attempt = $state(0);
  const load = $derived.by(() => { void attempt; return ui.project ? forgeSource(ui.project) : null; });
</script>

{#if !ui.project}
  <NoProject text="Choose a project to see its forge." />
{:else}
  {#key ui.project}
    {#await load}<p class="hint" role="status">Reading the project forge...</p>
    {:then source}
      {#if source?.connected}<ConnectedForge project={ui.project} source={source.connected} />
      {:else if source?.github}
        {#key JSON.stringify([source.github, ui.auth.required, ui.auth.principal?.id, ui.auth.principal?.role])}
          <GitHubConnection project={ui.project} repository={source.github} />
        {/key}
      {:else}<GitLabView />{/if}
      {#key JSON.stringify([ui.auth.required, ui.auth.principal?.id, ui.auth.principal?.role])}
        <ForgeUpstreams project={ui.project} initial={source?.secondaries} />
      {/key}
    {:catch e}
      <div class="note bad" role="alert">Could not read the project forge: {e.message}
        <button class="btn small" onclick={() => attempt++}>Retry</button>
      </div>
    {/await}
  {/key}
{/if}
