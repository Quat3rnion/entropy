<script>
  import {onDestroy, tick} from 'svelte';
  import {api, enc} from '../lib/api.js';
  import {projectSetupError} from '../lib/format.js';
  import {ui} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';

  // The parent keys this component by the directory and destination.
  // `replaces` is the directory the destination project has now. When it is set, the step always asks for confirmation.
  let {directory, label, ready, requiredRole, onenroll, replaces = ''} = $props();
  let checking = $state(false), preview = $state(null), error = $state('');
  let createGuidance = $state(true);
  let reviewButton = $state(), cancelButton = $state(), active = true;
  onDestroy(() => { active = false; });

  export async function review() {
    if (!ready || requiredRole || checking || preview || ui.busy) return;
    checking = true; error = '';
    let kind, agents_md;
    try {
      ({kind, agents_md} = await api(`/fs/enrollment?path=${enc(directory)}`));
      if (!['plain', 'checkout'].includes(kind)) throw new Error('The controller did not report the folder type.');
    } catch (e) {
      // Older controllers still check Git on the ordinary location POST.
      if (e.status !== 404) { error = projectSetupError(e.message); return; }
    } finally { checking = false; }
    if (!active || !ready || requiredRole || ui.busy) return;
    if (!replaces && kind !== 'plain' && !['missing', 'existing'].includes(agents_md)) { await onenroll({}); return; }
    preview = {kind, agents_md}; await tick(); cancelButton?.focus();
  }
  async function cancel() {
    preview = null; await tick(); reviewButton?.focus();
  }
  async function confirm() {
    if (!preview || !ready || requiredRole || ui.busy) return;
    const options = {
      ...(preview.kind === 'plain' && {initialize_git: true}),
      ...(preview.agents_md === 'missing' && createGuidance && {create_agents_md: true}),
    };
    preview = null; await onenroll(options);
  }
</script>

{#if preview}
  <div class="note info preview" role="group" aria-label={preview.kind === 'plain' ? 'Confirm Git initialization' : replaces ? 'Confirm directory replacement' : 'Confirm checkout import'}>
    <strong>{preview.kind === 'plain' ? 'Initialize Git in this folder?' : replaces ? 'Replace the project directory?' : 'Import this checkout?'}</strong>
    <p><code>{directory}</code></p>
    {#if replaces}
      <p data-enroll-replaces>This project already uses <code>{replaces}</code>. After import, the project, its agents and the Git and Files views use the new directory. Entropy does not delete or change the files in the old directory. If the project has a clone source, the controller clears it.</p>
    {/if}
    {#if preview.kind === 'plain'}
      <p>The controller will add Git metadata (<code>.git</code>) and use the default branch from its Git configuration. Existing files stay in place. Nothing is staged, committed, or pushed. No remote is added.</p>
    {/if}
    {#if preview.agents_md === 'missing'}
      <label class="check"><input type="checkbox" bind:checked={createGuidance} disabled={!ready || !!requiredRole || ui.busy}> Create AGENTS.md if missing</label>
      <p>This file gives agents starter instructions at the root of this folder. Import never replaces an existing file.</p>
    {:else if preview.agents_md === 'existing'}
      <p>This folder already contains <code>AGENTS.md</code>. Import will leave it unchanged.</p>
    {:else if preview.kind}
      <p>The controller did not offer to create <code>AGENTS.md</code> in this folder.</p>
    {/if}
    <div class="actions">
      <button type="button" class="btn small" bind:this={cancelButton} onclick={cancel}>Cancel</button>
      <button type="button" class="btn small primary" disabled={!ready || !!requiredRole || ui.busy} onclick={confirm} data-enroll-confirm>{preview.kind === 'plain' ? 'Initialize Git and import' : replaces ? 'Replace and import' : label}</button>
    </div>
  </div>
{:else}
  {#if error}<p class="note bad" role="alert">Could not check the folder: {error}</p>{/if}
  {#if directory}<p class="hint">If the controller offers to create a root <code>AGENTS.md</code>, you can review that option before import. Otherwise, import does not create the file.</p>{/if}
  <div><button type="submit" class="btn small primary" bind:this={reviewButton} disabled={!ready || !!requiredRole || checking || ui.busy}>{checking ? 'Checking folder...' : ui.busy ? 'Working...' : label}</button><RoleNeed need={requiredRole} what="import" /></div>
{/if}

<style>
  .preview { display: grid; gap: var(--s-2); overflow-wrap: anywhere; }
  .preview p { margin: 0; }
  .actions { display: flex; flex-wrap: wrap; gap: var(--s-2); }
</style>
