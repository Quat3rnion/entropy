<script>
  // A strip of usage figures from GET /api/usage (all sessions) or GET /api/usage?session=. Output speed comes first and is the largest tile. A figure the
  // controller does not know is shown as "unknown" or "not reported", never as a number made up here.
  import {usageTiles, outputSpeed} from '../lib/format.js';
  import ApiEquivalentEstimate from './ApiEquivalentEstimate.svelte';
  let {summary = null, error = '', label = 'Usage', compact = false} = $props();
  const uid = $props.id();
  const tiles = $derived(usageTiles(summary));
  const sp = $derived(outputSpeed(summary));
</script>

<div class="u-strip" class:compact role="group" aria-label={label}>
  {#if error}<p class="note bad" role="alert">Usage could not be read: {error}</p>
  {:else if !summary}<p class="hint">Loading usage...</p>
  {:else}
    <dl class="u-tiles">
      {#each tiles as t (t.key)}
        <div class="u-tile" data-tile={t.key} data-tone={t.tone} class:lead={t.key === 'speed'}>
          <dt>{t.label}</dt>
          <dd aria-describedby={t.key === 'speed' ? `speed-${uid}` : undefined}><span class="u-val" class:unk={t.value === 'unknown' || t.value === 'not reported'}>{t.value}</span>{#if t.unit}<span class="u-unit">{t.unit}</span>{/if}
            {#if t.key === 'cost'}<ApiEquivalentEstimate value={summary.api_equivalent_cost} />{/if}
          </dd>
        </div>
      {/each}
    </dl>
    <p class="hint xs" id="speed-{uid}" data-speed-note data-source={sp.source}>{sp.why}{summary.records ? ` ${summary.records} usage ${summary.records === 1 ? 'record' : 'records'}.` : ''}</p>
  {/if}
</div>
