<script>
  import NoProject from './NoProject.svelte';
  import HostTerminal from './HostTerminal.svelte';
  import {ui, projectRows} from '../lib/store.svelte.js';
  const row = $derived(projectRows().rows.find(p => p.id === ui.project));
  const directory = $derived(row?.ssh_location?.directory ?? row?.directory);
</script>

{#if !ui.project}
  <NoProject text="A terminal needs a project directory." />
{:else if !directory}
  <section class="panel"><header><h2>Terminal</h2></header>
    <div class="empty"><p>{!row ? 'The controller has not reported this project.' : 'Import a project directory before opening a shell.'}</p></div>
  </section>
{:else}
  {#key JSON.stringify([row.id, row.ssh_location?.profile_id, directory, ui.auth.principal?.id])}
    <HostTerminal project={row.id} {directory} remote={!!row.ssh_location} />
  {/key}
{/if}
