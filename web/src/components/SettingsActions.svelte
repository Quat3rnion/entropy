<script>
  import {onMount} from 'svelte';
  import {ui} from '../lib/store.svelte.js';
  import {registerDraft} from '../lib/unsaved.js';
  import RoleNeed from './RoleNeed.svelte';

  let {label, dirty, invalid, saving, saved, error, reset, role = '', what = ''} = $props();
  // Leaving the section, the view or the project asks about this form first.
  onMount(() => registerDraft({scope: 'view', get label() { return label.replace(/^Save /, ''); }, dirty: () => !!dirty && !role, discard: () => reset()}));
  function discard(event) {
    const form = event.currentTarget.form;
    reset();
    form?.querySelector('input, select')?.focus();
  }
</script>

<div class="cluster">
  <button class="btn primary" disabled={ui.busy || !!role || invalid || !dirty}>{label}</button>
  {#if role}
    <RoleNeed need={role} {what} />
  {:else}
    {#if dirty}<button type="button" class="btn ghost" disabled={ui.busy} onclick={discard}>Reset</button>{/if}
    <span class="hint" role="status">{saving ? 'Saving…' : dirty ? 'Unsaved changes' : saved ? 'Saved' : ''}</span>
  {/if}
</div>
{#if error}<p class="note bad slim" role="alert" data-row-error>{error}</p>{/if}
