<script>
  import {onDestroy, tick} from 'svelte';
  import {api, enc} from '../lib/api.js';
  import {ui} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';

  // The parent keys this component by the directory and destination.
  let {directory, label, ready, requiredRole, onenroll} = $props();
  let checking = $state(false), preview = $state(false), error = $state('');
  let reviewButton = $state(), cancelButton = $state(), active = true;
  onDestroy(() => { active = false; });

  export async function review() {
    if (!ready || requiredRole || checking || preview || ui.busy) return;
    checking = true; error = '';
    let kind;
    try {
      ({kind} = await api(`/fs/enrollment?path=${enc(directory)}`));
      if (!['plain', 'checkout'].includes(kind)) throw new Error('The controller did not report the folder type.');
    } catch (e) {
      // Older controllers still check Git on the ordinary location POST.
      if (e.status !== 404) { error = e.message; return; }
    } finally { checking = false; }
    if (!active || !ready || requiredRole || ui.busy) return;
    if (kind !== 'plain') { await onenroll(false); return; }
    preview = true; await tick(); cancelButton?.focus();
  }
  async function cancel() {
    preview = false; await tick(); reviewButton?.focus();
  }
  async function confirm() {
    if (!preview || !ready || requiredRole || ui.busy) return;
    preview = false; await onenroll(true);
  }
</script>

{#if preview}
  <div class="note info preview" role="group" aria-label="Confirm Git initialization">
    <strong>Initialize Git in this folder?</strong>
    <p><code>{directory}</code></p>
    <p>The controller will add Git metadata (<code>.git</code>) and use the default branch from its Git configuration. Existing files stay in place. Nothing is staged, committed, or pushed. No remote is added.</p>
    <div class="actions">
      <button type="button" class="btn small" bind:this={cancelButton} onclick={cancel}>Cancel</button>
      <button type="button" class="btn small primary" disabled={!ready || !!requiredRole || ui.busy} onclick={confirm}>Initialize Git and enroll</button>
    </div>
  </div>
{:else}
  {#if error}<p class="note bad" role="alert">Could not check the folder: {error}</p>{/if}
  <div><button type="submit" class="btn small primary" bind:this={reviewButton} disabled={!ready || !!requiredRole || checking || ui.busy}>{checking ? 'Checking folder...' : ui.busy ? 'Working...' : label}</button><RoleNeed need={requiredRole} what="enrollment" /></div>
{/if}

<style>
  .preview { display: grid; gap: var(--s-2); overflow-wrap: anywhere; }
  .preview p { margin: 0; }
  .actions { display: flex; flex-wrap: wrap; gap: var(--s-2); }
</style>
