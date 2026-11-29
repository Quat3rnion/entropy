<script>
  import {locationOf, shortPath, shortMiddle, remoteLabel} from '../lib/format.js';
  let {project, short = false} = $props();
  const loc = $derived(locationOf(project));
  const max = $derived(short ? 26 : 200);
</script>

{#if !project}
  <p class="hint">The project is not in the controller list, so its location is unknown.</p>
{:else if !loc.enrolled}
  <p class="hint"><span class="badge plain">no directory</span> No checkout is enrolled. {short ? '' : 'Enroll one or clone an SSH remote.'}</p>
{:else}
  <dl class="kv loc" class:short>
    <dt>Directory</dt><dd><code class="mono" title={loc.directory}>{shortPath(loc.directory, max)}</code></dd>
    <dt>Remote</dt><dd>{#if loc.remote}<code class="mono" title={remoteLabel(loc.remote)}>{shortMiddle(remoteLabel(loc.remote), short ? 28 : 400)}</code>{:else}<span class="faint">none recorded</span>{/if}</dd>
    <dt>Branch</dt><dd>{#if loc.branch}<code class="mono">{loc.branch}</code>{:else}<span class="faint">not reported</span>{/if}</dd>
  </dl>
{/if}
