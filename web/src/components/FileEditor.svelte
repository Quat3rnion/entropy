<script>
  import {onMount} from 'svelte';
  import {post} from '../lib/api.js';
  import {registerDraft, leaveDrafts} from '../lib/unsaved.js';

  let {project, path, close} = $props();
  let host, view, disposed = false;
  let original = $state(''), text = $state(''), version = $state('');
  let loading = $state(true), saving = $state(false), error = $state(''), conflict = $state(false);
  let saved = $state(false);
  const dirty = $derived(original !== text);

  onMount(() => {
    const unregister = registerDraft({scope: 'file', label: path, dirty: () => dirty, discard: () => { text = original; }});
    load();
    return () => { disposed = true; unregister(); view?.destroy(); };
  });

  async function load() {
    if (!leaveDrafts('file')) return;
    view?.destroy(); view = null;
    loading = true; error = ''; saved = conflict = false; version = '';
    const file = {project, path};
    try {
      const access = await post('/fs/access', {project});
      if (disposed) return;
      if (access?.edit !== true) throw new Error('Editing needs an administrator session or a direct local connection with sign-in off.');
      // Never initialize the editor from a preview. Recheck the fresh, versioned text too.
      const source = await post('/fs/edit', file);
      if (disposed) return;
      if (!source?.version || typeof source.text !== 'string' || source.text.includes('\0') || source.truncated || source.redacted) {
        throw new Error('The controller did not return the complete original text.');
      }
      const {createEditor} = await import('../lib/codeEditor.js');
      if (disposed) return;
      original = text = source.text;
      view = createEditor(host, path, text, value => { text = value; saved = false; }, save);
      version = source.version;
      view.focus();
    } catch (e) { error = e.message; }
    finally { loading = false; }
  }

  async function save() {
    if (!dirty || !version || saving || conflict) return;
    saving = true; error = '';
    const submitted = {project, path, version, text};
    try {
      const result = await post('/fs/save', submitted);
      if (!result?.version) throw new Error('The controller did not confirm the new file version. Reload to check the file.');
      version = result.version; original = submitted.text; saved = true;
    } catch (e) {
      conflict = e.status === 409;
      error = conflict ? 'The file changed on disk. Copy your changes before you reload. Reload discards your edits.' : e.message;
    } finally { saving = false; }
  }
  function beforeUnload(event) {
    if (dirty) { event.preventDefault(); event.returnValue = ''; }
  }
</script>

<svelte:window onbeforeunload={beforeUnload} />
<div class="cluster">
  <span class="grow small" class:warn-t={dirty} role="status">{loading ? 'Opening file…' : saving ? 'Saving…' : dirty ? 'Unsaved changes' : saved ? 'Saved' : version ? 'No changes' : 'Not open'}</span>
  {#if version}<button class="btn small primary" disabled={!dirty || saving || conflict} onclick={save} aria-keyshortcuts="Control+s Meta+s">Save</button>{/if}
  {#if error}<button class="btn small" disabled={saving} onclick={load}>{version ? 'Reload from disk' : 'Retry'}</button>{/if}
  <button class="btn small" disabled={saving} onclick={() => { if (leaveDrafts('file')) close(); }}>Close editor</button>
</div>
{#if error}<p class="note bad" role="alert">{error}</p>{/if}
<div class="editor" bind:this={host}></div>

<style>
  .editor:empty { display: none; }
  .editor :global(.cm-editor) { height: clamp(16rem, 56dvh, 60rem); font-size: var(--fs-sm); border: 1px solid var(--line-strong); border-radius: var(--r-md); background: var(--bg); color: var(--text); }
  .editor :global(.cm-editor.cm-focused) { outline: 2px solid var(--focus); }
  .editor :global(.cm-editor .cm-scroller) { font-family: var(--font-mono); }
  .editor :global(.cm-editor .cm-gutters) { background: var(--surface-2); color: var(--text-2); border-color: var(--line); }
  .editor :global(.cm-editor .cm-content) { caret-color: var(--text); }
  .editor :global(.cm-editor .cm-activeLine) { background: var(--accent-soft); }
</style>
