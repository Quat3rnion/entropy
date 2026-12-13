<script>
  // The unsaved state of one project settings panel (1.11). Put one instance with dirty and discard next to the save
  // button: it shows Discard changes and "Unsaved changes". Put one instance with conflict above the controls: it says
  // that a different value was saved while this one was edited. Discard moves focus to the first enabled control.
  import {tick} from 'svelte';
  let {dirty = false, conflict = '', discard, disabled = false} = $props();
  async function run(event) {
    const panel = event.currentTarget.closest('section');
    discard();
    await tick();
    panel?.querySelector('input:not(:disabled), select:not(:disabled)')?.focus();
  }
</script>

{#if dirty}
  <button type="button" class="btn ghost" {disabled} onclick={run}>Discard changes</button>
  <span class="hint" role="status">Unsaved changes</span>
{/if}
{#if conflict}
  <p class="note warn" role="status" data-draft-conflict>A different value was saved while you edited: {conflict}. Save to replace it, or discard your changes to use the saved value.</p>
{/if}
