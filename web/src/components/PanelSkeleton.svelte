<script>
  // Mount only in the initial, no-data branch. A poll must leave the last result in place.
  let {label} = $props();
</script>

<div class="skeleton" data-skeleton role="status">
  <span class="hint">{label}</span>
  <div class="lines" aria-hidden="true"><span></span><span></span><span></span></div>
</div>

<style>
  .skeleton { display: grid; gap: var(--gap-block); min-width: 0; }
  :global(.body.flush) > .skeleton { padding: var(--pad-panel); }
  .lines { display: grid; gap: var(--gap-block); }
  .lines span { height: var(--s-3); border-radius: var(--r-sm); background: var(--line-soft); }
  .lines span:first-child { width: 72%; }
  .lines span:last-child { width: 48%; }
  @media (prefers-reduced-motion: no-preference) {
    .lines { animation: reveal 120ms var(--ease) 180ms backwards; }
    @keyframes reveal { from { opacity: 0; } }
  }
</style>
