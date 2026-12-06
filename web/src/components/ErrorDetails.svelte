<script>
  // Technical detail of a failed request (the API path and the HTTP status), on demand. M7.40.
  // CC-24: one card can hold several of these. The summary shows the short label, and its accessible name (aria-label) also holds the detail, so a
  // screen reader's list of disclosures does not hold several identical "Details" entries.
  let {detail = '', label = 'Details'} = $props();
</script>

{#if detail}<details class="disclosure inline err-detail"><summary aria-label="{label}: {detail}">{label}</summary><code class="wrap-any">{detail}</code></details>{/if}
