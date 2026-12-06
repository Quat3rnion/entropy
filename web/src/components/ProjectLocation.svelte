<script>
  import ProjectRemotes from './ProjectRemotes.svelte';
  import {locationOf, shortPath, remoteLabel} from '../lib/format.js';
  let {project, short = false} = $props();
  const projectId = $derived(project?.id);
  const loc = $derived(locationOf(project));
  let expanded = $state(false);
</script>

{#if !project}
  <p class="hint">The project location is unknown. No location record is available from the controller.</p>
{:else if !loc.enrolled}
  <p class="hint"><span class="badge plain">no directory</span> No checkout is enrolled. {short ? '' : 'Enroll one or clone an SSH remote.'}</p>
{:else}
  <dl class="kv loc" class:short>
    <dt>Directory</dt><dd><code class="mono" title={loc.directory}>{short ? shortPath(loc.directory, 26) : loc.directory}</code></dd>
    <dt>Branch</dt><dd>{#if loc.branch}<code class="mono">{loc.branch}</code>{:else}<span class="faint">not reported</span>{/if}</dd>
    {#if !short && loc.remote}<dt>Clone source</dt><dd><code>{remoteLabel(loc.remote)}</code></dd>{/if}
    {#if !short}
      <dt>Git remotes</dt><dd>{#key loc.directory}<ProjectRemotes {projectId} />{/key}</dd>
    {/if}
  </dl>
  {#if short}
    <details class="mini" bind:open={expanded}>
      <summary>Git remotes</summary>
      {#if expanded}{#key loc.directory}<ProjectRemotes {projectId} />{/key}{/if}
    </details>
  {/if}
{/if}
