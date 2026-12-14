<script>
  import NoProject from './NoProject.svelte';
  import HostTerminal from './HostTerminal.svelte';
  import {ui, projectRows} from '../lib/store.svelte.js';
  const row = $derived(projectRows().rows.find(p => p.id === ui.project));
</script>

{#if !ui.project}
  <NoProject text="A terminal needs an enrolled project directory." />
{:else if !row?.directory}
  <section class="panel"><header><h2>Terminal</h2></header>
    <div class="empty"><p>{!row ? 'The controller has not reported this project.' : 'Enroll a project directory before opening a shell.'}</p></div>
  </section>
{:else}
  {#key JSON.stringify([row.id, row.directory])}
    <HostTerminal project={row.id} directory={row.directory} />
  {/key}
{/if}
