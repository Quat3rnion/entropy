<script>
  // Technical detail of a failed request (the API path and the HTTP status), on demand. M7.40.
  let {detail = '', label = 'Details'} = $props();
</script>

{#if detail}<details class="disclosure inline err-detail"><summary>{label}</summary><code class="wrap-any">{detail}</code></details>{/if}
