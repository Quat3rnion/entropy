<script>
  let {count} = $props();
</script>

{#if count > 0}<span class="badge" data-tone="info" data-forge-unread={count}>{count} unread forge</span>{/if}
