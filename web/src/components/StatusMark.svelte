<script>
  import {STATUS_HELP, statusLabel} from '../lib/format.js';
  let {status} = $props();
  let help = $derived(STATUS_HELP[status] ?? `Status: ${status}`);
</script>

<span class="badge" data-status={status} title={help}>
  <span class="shape" aria-hidden="true"></span><span>{statusLabel(status)}</span><span class="sr">. {help}</span>
</span>
