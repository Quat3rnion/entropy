<script>
  import {redactText} from '../lib/format.js';
  import CorrectionNote from './CorrectionNote.svelte';
  let {p} = $props();
</script>

{#if p.role === 'system'}<CorrectionNote text={p.text} />{:else}
{#if p.interrupted}<p class="hint xs" data-interrupted>Interrupted by the operator.</p>{/if}
<div class="item-card" data-role={p.role}>
  <div class="cluster"><b>{p.role === 'forge_event' ? 'Forge event' : p.role}</b><span class="badge plain" data-delivered>delivered</span></div>
  <p class="pre-wrap wrap-any small">{redactText(p.text)}</p>
</div>
{/if}
