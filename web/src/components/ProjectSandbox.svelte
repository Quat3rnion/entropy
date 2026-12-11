<script>
  // Worker sandbox posture for one project (t_cec49131). The saved setting is sandbox.mode and
  // sandbox.network in the project settings (crates/harness/src/sandbox.rs). The PATCH body is a
  // partial object: the controller merges it into the saved sandbox and echoes the merged settings
  // back, and this control confirms that echo before it shows success (the auto-dispatch pattern).
  // The saved value is not the whole story, so a visible note names the conditions that still force
  // a confined run. The API reports the saved setting only, never an effective posture.
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, refreshBoard} from '../lib/store.svelte.js';
  import {SANDBOX_MODES, SANDBOX_NETWORKS, sandboxPosture} from '../lib/projects.js';

  let {project} = $props();
  const path = $derived(`/projects/${enc(project)}/settings`);
  const role = $derived(need('PATCH', path));
  const posture = $derived(sandboxPosture(ui.settings));
  // Primitive views of the saved posture. The board polls every 5 seconds and a poll that replaces
  // ui.settings with an equal object must not drop an unsaved edit, so the copy effect below watches
  // these values and not the settings object (the run budget pattern).
  const savedMode = $derived(posture?.mode ?? null);
  const savedNetwork = $derived(posture?.network ?? null);
  let saving = $state(false), message = $state(''), error = $state('');
  let mode = $state(''), network = $state('');
  // Copy the saved values only when they change.
  $effect(() => { project; savedMode; savedNetwork; mode = savedMode ?? ''; network = savedNetwork ?? ''; error = ''; });
  const disabled = $derived(saving || ui.busy || !!role);
  const unchanged = $derived(savedMode !== null && mode === savedMode && network === savedNetwork);

  async function save(event) {
    event.preventDefault();
    if (disabled || savedMode === null || unchanged) return;
    const target = project, sandbox = {mode, network};
    saving = true;
    message = error = '';
    try {
      const result = await api(path, {method: 'PATCH', body: JSON.stringify({sandbox})});
      if (result?.sandbox?.mode !== mode || result?.sandbox?.network !== network) throw new Error('The controller did not confirm the setting.');
      if (target === ui.project) await refreshBoard();
      message = 'Sandbox settings saved.';
    } catch (e) {
      error = e.detail?.error || e.message;
    } finally {
      saving = false;
    }
  }
</script>

<section class="panel" aria-labelledby="worker-sandbox-heading" data-worker-sandbox>
  <header><div class="cluster"><h2 id="worker-sandbox-heading">Worker sandbox</h2><InfoNote topic="the worker sandbox">The worker sandbox decides how the commands of a card run run on the controller host. Sandbox mode Required never falls back to an unconfined run. Best effort can run unconfined when isolation is unavailable and the controller allows it. Trusted local (sandbox.mode off) does not request the sandbox: an unconfined run has the file access of the controller account. Network none gives the worker its own network namespace, so host loopback is not reachable. Network host lets the worker use the host network. This setting belongs to the open project only. A card of a specialist (non-general) profile always runs with the sandbox required and the network none, whatever this setting says.</InfoNote></div></header>
  <div class="body">
    {#if !project}<p class="hint">Open a project to see its worker sandbox setting.</p>
    {:else if ui.settings === null && !ui.boardErrors.some(e => e.startsWith('settings:'))}
      <p class="hint" role="status">Loading project settings…</p>
    {:else if savedMode === null}
      <p class="note warn" role="status" data-sandbox-unavailable>Worker sandbox settings are unavailable. The controller did not report a usable sandbox setting for this project.</p>
    {:else}
      <form class="form" onsubmit={save}>
        <label class="field"><span>Sandbox mode</span>
          <select data-sandbox-mode bind:value={mode} disabled={disabled} onchange={() => { message = error = ''; }}>
            {#each SANDBOX_MODES as m (m.value)}<option value={m.value}>{m.label}</option>{/each}
          </select>
        </label>
        <label class="field"><span>Network</span>
          <select data-sandbox-network bind:value={network} disabled={disabled} onchange={() => { message = error = ''; }}>
            {#each SANDBOX_NETWORKS as n (n.value)}<option value={n.value}>{n.label}</option>{/each}
          </select>
        </label>
        <div class="cluster">
          <button class="btn" disabled={disabled || unchanged}>{saving ? 'Saving…' : 'Save sandbox settings'}</button>
          <RoleNeed need={role} what="changing the worker sandbox" />
        </div>
      </form>
      <p class="note warn" data-sandbox-caveat>This is the saved setting for the open project. It does not force an unconfined run: cards of a specialist (non-general) profile always run with the sandbox required and the network none. Runs stay sandboxed while the controller holds specialist profile state, and the controller refuses an unconfined run while it holds SSH keys. The controller reports the saved setting only, not the effective posture.</p>
    {/if}
    {#if error}<p class="note bad" role="alert" data-sandbox-error>{error}</p>{/if}
    {#if message}<p class="hint" role="status" data-sandbox-saved>{message}</p>{/if}
  </div>
</section>