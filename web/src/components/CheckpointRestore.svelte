<script>
  import Dialog from './Dialog.svelte';
  import {api, enc, post} from '../lib/api.js';
  import {redactText} from '../lib/format.js';
  import {restoreModel} from '../lib/checkpoints.js';
  let {checkpoint, onclose, onrestored, onredo} = $props();
  const path = $derived(`/checkpoints/${enc(checkpoint.id)}`);
  let data = $state(null), result = $state(null), error = $state(''), force = $state(false), busy = $state(false), redone = $state(false);
  const model = $derived(restoreModel(result ?? data));
  $effect(() => {
    let active = true;
    api(`${path}/diff`).then(r => { if (active) data = r; }).catch(e => { if (active) error = e.message; });
    return () => { active = false; };
  });
  function close() { if (!busy) onclose(); }
  async function restore() {
    busy = true; error = '';
    try { result = await post(`${path}/restore`, {force}, 120000); onrestored?.(result); }
    catch (e) { error = e.message; }
    finally { busy = false; }
  }
  async function redo() {
    busy = true; error = '';
    try { result = await onredo(); redone = true; }
    catch (e) { error = e.message; }
    finally { busy = false; }
  }
</script>

<Dialog title="Restore to before this" onclose={close}>
  {#snippet foot()}
    {#if data && !result}<button type="button" class="btn danger" disabled={busy} onclick={restore}>Confirm restore</button>{/if}
    {#if result && !redone && onredo}<button type="button" class="btn" disabled={busy} onclick={redo}>Redo</button>{/if}
  {/snippet}
  {#if error}<p class="note bad" role="alert">{error}</p>{/if}
  {#if !data && !error}<p role="status">Loading the diff…</p>{/if}
  {#if data}
    <p>{redone ? 'Redo complete.' : result ? 'Restore complete.' : 'Review these changes before you restore.'}</p>
    {#if model.files.length}<h3>{result ? 'Restored files' : 'Files to restore'}</h3><ul>{#each model.files as file}<li><code>{file}</code></li>{/each}</ul>{/if}
    {#if model.kept.length}<h3>{result ? 'Kept files' : 'Files to keep'}</h3><ul>{#each model.kept as file}<li><code>{file}</code></li>{/each}</ul>{/if}
    {#if model.conflicts.length}<h3>Conflicts</h3><ul>{#each model.conflicts as file}<li><code>{file}</code></li>{/each}</ul>{/if}
    {#if !result && model.canForce}<label class="cluster"><input type="checkbox" bind:checked={force} disabled={busy} /> Overwrite conflicting file edits</label>{/if}
    {#if !result && model.diff}<pre class="checkpoint-diff" aria-label="Restore diff">{redactText(model.diff)}</pre>{/if}
    {#if data.truncated && !result}<p class="hint">The diff exceeds the preview limit.</p>{/if}
  {/if}
</Dialog>

<style>
  h3 { margin: .75rem 0 .25rem; }
  ul { margin: 0 0 .75rem; overflow-wrap: anywhere; }
  .checkpoint-diff { max-height: 18rem; overflow: auto; }
</style>
