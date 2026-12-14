<script>
  import {ui, projectLabel} from '../lib/store.svelte.js';
  import {viewLabel} from '../lib/nav.js';
  import {inspector, summaryFor} from '../lib/pageSummary.svelte.js';
  import {attachPage, pageContext} from '../lib/miniContext.js';

  let include = $state(true);
  const preview = $derived(pageContext(ui, projectLabel(ui.project), summaryFor(ui.view), inspector.open));
  export function attach(input) {
    return attachPage(input, include ? preview : '');
  }
</script>

<div class="page-context small">
  <label class="check"><input type="checkbox" bind:checked={include} aria-label="Include page context" /> Include</label>
  <details>
    <summary>Page: {viewLabel(ui.view)}</summary>
    <pre>{preview}</pre>
  </details>
</div>

<style>
  .page-context {display:flex; align-items:baseline; gap:var(--s-3); padding:var(--s-1) var(--s-3)}
  details {flex:1; min-width:0}
  summary {cursor:pointer}
  pre {white-space:pre-wrap; overflow-wrap:anywhere; max-height:min(20dvh, 10rem); overflow:auto; margin:var(--s-1) 0; font-size:var(--fs-xs)}
</style>
