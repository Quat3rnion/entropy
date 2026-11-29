<script>
  import {STATUS_HELP} from '../lib/format.js';
  let {status, pill = false} = $props();
  let help = $derived(STATUS_HELP[status] ?? `Status: ${status}`);
</script>

<span class="mark" class:pill data-status={status} title={help}>
  <span class="dot" aria-hidden="true"></span><span class="mark-label">{status}</span><span class="sr">. {help}</span>
</span>
