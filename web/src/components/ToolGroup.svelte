<script>
  // Normal mode keeps individual tool results mounted so that open rows and Raw survive toggling.
  let {count, children} = $props();
  const id = $props.id();
  let open = $state(false);
</script>

<div class="tool-group" data-tool-group>
  <button type="button" aria-controls={id} aria-expanded={open} onclick={() => open = !open}>
    <span class="think-chev" aria-hidden="true"></span>{count} tool calls completed
  </button>
  <div class="rows" id={id} hidden={!open}>{@render children()}</div>
</div>

<style>
  .tool-group { min-width: 0; }
  button { display: inline-flex; align-items: center; gap: var(--s-2); border: none; background: none; padding: 0 var(--s-2); min-height: var(--ctl-sm); border-radius: var(--r-sm); color: var(--text-2); font-size: var(--fs-sm); font-weight: 600; cursor: pointer; }
  button[aria-expanded=true] .think-chev { transform: rotate(90deg); }
  button:is(:hover,:active) { background: var(--accent-soft); color: var(--text); }
  .rows:not([hidden]) { display: grid; grid-template-columns: minmax(0,1fr); gap: var(--s-1); }
</style>
