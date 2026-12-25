<script>
  // The controller's correction request, or its failure: one muted line, with the complete text on demand.
  import {clock, redactText} from '../lib/format.js';
  import {FAILED_PREFIX} from '../lib/openui.js';
  let {text = '', at = ''} = $props();
</script>

<details class="hint xs wrap-any" data-correction-note>
  <summary><strong>Harness</strong> &middot; {text.startsWith(FAILED_PREFIX) ? 'The request to correct an interface block failed.' : 'Asked the agent to correct an interface block.'}
    {#if at}<time class="sr" datetime={at}>{clock(at)}</time>{/if}</summary>
  <p>{redactText(text)}</p>
</details>

<style>
  details { margin: var(--s-1) var(--s-3); }
  summary { cursor: pointer; }
  p { margin: var(--s-1) 0 0; }
</style>
