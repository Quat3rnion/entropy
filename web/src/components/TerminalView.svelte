<script>
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import HostTerminal from './HostTerminal.svelte';
  import {ui, projectRows} from '../lib/store.svelte.js';
  const row = $derived(projectRows().rows.find(p => p.id === ui.project));
  const directory = $derived(row?.ssh_location?.directory ?? row?.directory);
</script>

{#if !ui.project}
  <NoProject text="A terminal needs a project directory." />
{:else}
  <div class="stack">
    <div class="view-head">
      <h2>Terminal</h2>
      <InfoNote topic="the Terminal view">Opens a shell in the project checkout on the controller host. Leaving this view closes the shell.</InfoNote>
    </div>
    {#if !directory}
      <section class="panel"><header><h2>Project directory required</h2></header>
        <div class="empty">
          <p>{!row ? 'The controller has not reported this project.' : 'Import a project directory before opening a shell.'}</p>
          {#if row}<button type="button" class="btn small primary" onclick={() => { ui.view = 'settings'; ui.cc = 'location'; }}>Open Project location</button>{/if}
        </div>
      </section>
    {:else}
      {#key JSON.stringify([row.id, row.ssh_location?.profile_id, directory, ui.auth.principal?.id])}
        <HostTerminal project={row.id} {directory} remote={!!row.ssh_location} />
      {/key}
    {/if}
  </div>
{/if}
