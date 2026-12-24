<script>
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {pushReason, readPush, enablePush, disablePush, mutePush, pendingPush, retryPendingPush} from '../lib/webPush.js';

  let current = $state(null), muted = $state([]), busy = $state(''), error = $state(''), unknown = $state(false), stale = $state(false), cleanup = $state(false);
  const reason = $derived.by(() => { ui.now; return pushReason(ui.auth.principal); });
  const options = $derived((ui.projects ?? []).map(p => ({value:p.id, label:p.name || 'Unnamed project'})));
  const expired = $derived(current && current.expires_at <= ui.now / 1000);
  const changed = $derived(current && JSON.stringify(current.muted_projects) !== JSON.stringify(muted));

  async function run(action) {
    error = ''; unknown = false;
    busy = action;
    try {
      if (action === 'Checking') { current = await readPush(); cleanup = await pendingPush(); }
      if (action === 'Enabling') current = await enablePush();
      if (action === 'Saving') current = await mutePush([...muted]);
      if (action === 'Disabling') { await disablePush(); current = null; }
      // A reloaded pending cleanup retries the confirmed removal; only a fully confirmed cleanup clears it.
      if (action === 'Retrying') { await retryPendingPush(); cleanup = await pendingPush(); current = await readPush(); }
      muted = current?.muted_projects ?? [];
      stale = false;
    } catch (e) {
      unknown = !!e?.unknown && (action === 'Saving' || action === 'Enabling');
      if (action === 'Checking') {
        stale = true;
        error = 'Could not verify this installation. Disable push and enable it again.';
      } else if (action === 'Disabling') {
        current = null;
        stale = true;
        error = 'Could not confirm removal from the controller and relay.';
      } else if (action === 'Retrying') {
        error = 'Could not confirm removal from the controller and relay.';
      } else if (unknown && action === 'Saving') {
        // The save can be complete. Read the stored list; the choice stays.
        const now = await readPush().catch(() => null);
        if (now) current = now;
        if (now && JSON.stringify([...now.muted_projects].sort()) === JSON.stringify([...muted].sort())) { muted = now.muted_projects; unknown = false; }
        else error = `The controller did not answer.${now ? ' It does not have your choice now.' : ' The saved list could not be read.'} Your choice is still here. Check the list before you save it again.`;
      } else if (unknown) error = 'The controller or the relay did not answer. Push is not on for this device now. Check the connection, then enable it again.';
      else if (action === 'Saving') error = 'Could not save the muted projects. Try again.';
      else error = 'Could not enable push. Check notification permission and the controller’s relay configuration.';
    } finally { busy = ''; }
  }
  onMount(() => {
    if (globalThis.indexedDB && navigator.locks) run('Checking');
    const refresh = () => { if (!busy && (current || cleanup) && !changed) run('Checking'); };
    window.addEventListener('focus', refresh);
    return () => window.removeEventListener('focus', refresh);
  });
</script>

<section class="stack tight" aria-labelledby="push-title">
  <div class="between">
    <h3 id="push-title">Push on this device</h3>
    {#if current || stale}
      <button class="btn small" disabled={!!busy} onclick={() => run('Disabling')}>Disable push</button>
    {:else if cleanup}
      <button class="btn small" disabled={!!busy} onclick={() => run('Retrying')}>Retry pending cleanup</button>
    {:else if !reason}
      <button class="btn small" disabled={!!busy} onclick={() => run('Enabling')}>Enable push</button>
    {/if}
  </div>
  <p class="hint" role="status">
    {#if busy}{busy === 'Retrying' ? 'Retrying pending cleanup…' : `${busy} push settings…`}
    {:else if reason}{reason}
    {:else if expired}Push expired. Disable push and enable it again.
    {:else if current}Enabled until {new Date(current.expires_at * 1000).toLocaleString()}. Signing out turns push off.
    {:else if cleanup}The previous removal is not confirmed. Retry the cleanup to finish it; nothing else on this device changes.
    {:else if !stale}Get alerts for this sign-in. Firebase and the trusted relay receive this device's push token.
    {/if}
  </p>
  {#if current && !expired && !reason}
    <Combo label="Muted projects" multiple bind:values={muted} {options} disabled={!!busy}
      loading={!ui.projects && !ui.projectsError} error={ui.projectsError} empty="No projects to mute." />
    <div class="cluster"><button class="btn small" disabled={!!busy || !changed} onclick={() => run('Saving')}>Save muted projects</button></div>
  {/if}
  {#if error}<p class="note {unknown ? 'warn' : 'bad'}" role="alert" data-push-error>{#if unknown}<b>Result not known.</b>{' '}{/if}{error}</p>{/if}
</section>

<style>
  section { border-bottom: 1px solid var(--line-soft); padding-bottom: var(--gap-block); }
</style>
