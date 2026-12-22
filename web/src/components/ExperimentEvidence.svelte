<script>
  import {onMount} from 'svelte';
  import {scopedAnalysis} from '../lib/experiment.js';
  import {redactDeep} from '../lib/format.js';
  import LoomPanels from './LoomPanels.svelte';
  import GitDiff from './GitDiff.svelte';
  let {project, card, request, id, replay} = $props();
  let data = $state.raw(null), error = $state('');
  async function read() {
    error = '';
    try {
      data = scopedAnalysis(await request('analysis',{id}),project,card,id,replay);
    } catch (e) { error = e.message; }
  }
  onMount(() => { read(); });
</script>

{#if error}
  <div class="note warn between"><p role="alert">Analysis unavailable: {error}</p><button class="btn small" onclick={read}>Retry analysis</button></div>
{:else if data}
  <LoomPanels {data} />
  <details class="disclosure">
    <summary>Source, calibration and diagnostics</summary>
    <div class="dbody stack">
      {#each data.runs as run}
        <section class="stack tight">
          <h4>{run.variant ?? 'Variant unavailable'} · {run.id}</h4>
          {#if run.patch}<GitDiff patch={run.patch} />{/if}
          {#each ['source','calibration','diagnostics','disassembly'] as field}
            <details class="disclosure">
              <summary>{field} {run[field] == null ? '· unavailable' : ''}</summary>
              {#if run[field] != null}
                {@const value = redactDeep(run[field])}
                <pre>{typeof value === 'string' ? value : JSON.stringify(value,null,2)}</pre>
              {:else}<p class="hint">Not included in this run.</p>{/if}
            </details>
          {/each}
        </section>
      {:else}<p class="hint">No source or diagnostics available.</p>{/each}
    </div>
  </details>
{:else}<p class="hint" role="status">Loading selected evidence…</p>{/if}
