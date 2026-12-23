<script>
  // The entry was deleted after it was opened. A save never creates it again; the text can be copied.
  import {onMount} from 'svelte';
  let {text = ''} = $props();
  let note = $state(), said = $state('');
  onMount(() => note?.focus());
  async function copy() {
    try { await navigator.clipboard.writeText(text); said = 'Copied.'; }
    catch { said = 'The browser did not allow the copy. Select the text and copy it.'; }
  }
</script>

<div class="note warn gone" role="group" aria-label="Deleted memory entry" tabindex="-1" bind:this={note} data-memory-deleted>
  <p><b>This entry was deleted after you opened it.</b> Nothing was saved, and the entry was not created again.</p>
  <p>To keep the text, copy it and make a new entry.</p>
  <div class="cluster"><button type="button" class="btn small" onclick={copy}>Copy the text</button><span role="status">{said}</span></div>
</div>

<style>
  .gone { display: grid; gap: var(--gap-in); }
  .gone p { margin: 0; }
</style>
