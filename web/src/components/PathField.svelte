<script>
  // A path chosen from the directory browser. It is shown, never typed.
  import PathPicker from './PathPicker.svelte';
  let {label, value = $bindable(''), hint = '', projectImport = false, disabled = false, id = 'pf-' + Math.random().toString(36).slice(2, 7)} = $props();
  let open = $state(false);
</script>

<div class="field pathfield">
  <span id="{id}-l">{label}</span>
  <div class="pf-row">
    <output class="pf-out" class:empty={!value} aria-labelledby="{id}-l" title={value}>{value || 'No directory chosen'}</output>
    <button type="button" class="btn small" {disabled} onclick={() => (open = true)} aria-haspopup="dialog">Browse...</button>
    {#if value}<button type="button" class="btn small ghost" onclick={() => (value = '')} aria-label="Clear the chosen directory">Clear</button>{/if}
  </div>
  {#if hint}<p class="hint">{hint}</p>{/if}
</div>
{#if open}<PathPicker {projectImport} title={label} initial={value} onselect={p => { value = p; open = false; }} onclose={() => (open = false)} />{/if}
