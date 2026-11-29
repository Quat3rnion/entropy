<script>
  // A ring for the cache read share. The usage API reports no context window
  // size, so this is a share of input tokens, not a "context used" gauge.
  let {share = null, label = 'Cache read share'} = $props();
  const v = $derived(share === null || share === undefined ? null : Math.round(share * 100));
</script>

<span class="ring" class:unknown={v === null} style="--v:{v ?? 0}" role="img" aria-label="{label}: {v === null ? 'not available' : v + ' percent'}"><b>{v === null ? 'n/a' : v + '%'}</b></span>
