<script>
  import LoomAnalysis from './LoomAnalysis.svelte';
  let {data} = $props();
</script>

{#key data?.id}
  <LoomAnalysis {data} />
{/key}
