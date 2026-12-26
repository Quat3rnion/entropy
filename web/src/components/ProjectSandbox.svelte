<script>
  // Worker sandbox posture for one project (t_cec49131). The saved setting is sandbox.mode and
  // sandbox.network in the project settings (crates/harness/src/sandbox.rs). The PATCH body is a
  // partial object: the controller merges it into the saved sandbox and echoes the merged settings
  // back, and this control confirms that echo before it shows success (the auto-dispatch pattern).
  // The setting that applies now is effective_sandbox of the same answer. The controller decides it:
  // this panel shows it and never works it out from the saved values.
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, refreshBoard} from '../lib/store.svelte.js';
  import {SANDBOX_MODES, SANDBOX_NETWORKS, sandboxPosture, effectiveSandbox} from '../lib/projects.js';
  import {track, rebase, isDirty, conflictOf, accept} from '../lib/settingsDraft.js';

  let {project} = $props();
  const path = $derived(`/projects/${enc(project)}/settings`);
  const role = $derived(need('PATCH', path));
  const posture = $derived(sandboxPosture(ui.settings));
  // Primitive views of the saved posture. The board polls every 5 seconds. Each read goes through rebase()
  // (settingsDraft.js): an untouched picker follows the saved value, an edited picker keeps the edit and shows a
  // conflict when another operator saved a different value, and an edit never moves to another project.
  const savedMode = $derived(posture?.mode ?? null);
  const savedNetwork = $derived(posture?.network ?? null);
  const now = $derived(effectiveSandbox(ui.settings));
  let saving = $state(false), message = $state(''), error = $state('');
  let mode = $state(track(null, '')), network = $state(track(null, ''));
  $effect(() => {
    const m = savedMode, n = savedNetwork, p = project;
    untrack(() => { if (mode.project !== p) error = ''; mode = rebase(mode, m, p); network = rebase(network, n, p); });
  });
  const disabled = $derived(saving || ui.busy || !!role);
  const unchanged = $derived(savedMode === null || (!isDirty(mode, savedMode) && !isDirty(network, savedNetwork)));
  const label = (list, value) => list.find(x => x.value === value)?.label ?? value;
  const conflict = $derived([
    conflictOf(mode, savedMode) && `sandbox mode ${label(SANDBOX_MODES, savedMode)}`,
    conflictOf(network, savedNetwork) && `network ${label(SANDBOX_NETWORKS, savedNetwork)}`,
  ].filter(Boolean).join(', '));
  // One warning about mode off: the note above the form has it when it is saved and applies.
  const hostDraft = $derived(mode.value === 'off' && savedMode !== 'off');
  function follow({view, cc}) { ui.view = view; if (cc) ui.cc = cc; }
  function discard() { mode = track(savedMode, project); network = track(savedNetwork, project); message = error = ''; }

  async function save(event) {
    event.preventDefault();
    if (disabled || savedMode === null || unchanged || mode.project !== project) return;
    const target = project, sandbox = {mode: mode.value, network: network.value};
    saving = true;
    message = error = '';
    try {
      const result = await api(path, {method: 'PATCH', body: JSON.stringify({sandbox})});
      if (result?.sandbox?.mode !== sandbox.mode || result?.sandbox?.network !== sandbox.network) throw new Error('The controller did not confirm the setting.');
      // The answer of the save says what applies now, also when the next read fails.
      if (target === ui.project) { ui.settings = result; await refreshBoard(); }
      message = 'Sandbox settings saved.';
    } catch (e) {
      error = e.detail?.error || e.message;
    } finally {
      saving = false;
    }
  }
</script>

<section class="panel" aria-labelledby="worker-sandbox-heading" data-worker-sandbox>
  <header><div class="cluster"><h2 id="worker-sandbox-heading">Worker sandbox</h2><InfoNote topic="the worker sandbox">The worker sandbox decides how the commands of a card run run on the controller host. Sandbox mode Required never falls back to an unconfined run. Best effort can run unconfined when isolation is unavailable and the controller allows it. Off (trusted local) does not request the sandbox: an unconfined run has the file access of the controller account. Network none gives the worker its own network namespace, so host loopback is not reachable. Network host lets the worker use the host network. This setting belongs to the open project only. Specialist profiles, the offline and local-only settings and stored SSH keys can overrule it. Archived specialist profiles count too. One exception: with the mode off, a General card run in a trusted local worktree runs on the host as the controller user, also when the project has specialist profiles.</InfoNote></div></header>
  <div class="body">
    {#if !project}<p class="hint">Open a project to see its worker sandbox setting.</p>
    {:else if ui.settings === null && !ui.boardErrors.some(e => e.startsWith('settings:'))}
      <p class="hint" role="status">Loading project settings…</p>
    {:else if savedMode === null}
      <p class="note warn" role="status" data-sandbox-unavailable>Worker sandbox settings are unavailable. The controller did not report a usable sandbox setting for this project.</p>
    {:else}
      <div class={now?.kind === 'host' || now?.kind === 'refused' ? 'note warn' : now?.kind === 'overruled' ? 'note info' : 'hint'} aria-live="polite" data-sandbox-effective={now?.kind ?? 'unknown'}>
        {#if !now}The setting that applies now is unknown. This controller does not report which setting applies.
        {:else if now.kind === 'saved'}Applies now, as saved: {now.text}
        {:else}
          <p><b>{now.text}</b></p>
          <p>{#if now.kind === 'host'}They run as the controller user. They can read and write all files of that user and change real systems.
            {:else}Saved: {label(SANDBOX_MODES, savedMode)}, network {label(SANDBOX_NETWORKS, savedNetwork)}.{/if}
            {now.why}</p>
          {#if now.fix}<p>{now.fix}
            {#if now.link?.href}<a href={now.link.href} target="_blank" rel="noopener">{now.link.label}</a>
            {:else if now.link}<button type="button" class="link" onclick={() => follow(now.link)}>{now.link.label}</button>{/if}</p>{/if}
        {/if}
      </div>
      <form class="form" onsubmit={save}>
        <label class="field"><span>Sandbox mode</span>
          <select data-sandbox-mode value={mode.value} disabled={disabled} onchange={e => { mode = accept({...mode, value: e.currentTarget.value}, savedMode, project); message = error = ''; }}>
            {#each SANDBOX_MODES as m (m.value)}<option value={m.value}>{m.label}</option>{/each}
          </select>
        </label>
        <label class="field"><span>Network</span>
          <select data-sandbox-network value={network.value} disabled={disabled} onchange={e => { network = accept({...network, value: e.currentTarget.value}, savedNetwork, project); message = error = ''; }}>
            {#each SANDBOX_NETWORKS as n (n.value)}<option value={n.value}>{n.label}</option>{/each}
          </select>
        </label>
        <SettingsDraftStatus {conflict} />
        {#if !unchanged}
          <p class={hostDraft ? 'note warn' : 'hint'} data-sandbox-draft>{#if hostDraft}With Off (trusted local), commands run on the host as the controller user. They can read and write all files of that user and change real systems.{' '}{/if}Specialist profiles, the offline or local-only setting or stored SSH keys can overrule this choice. The controller reports what applies when you save.</p>
        {/if}
        <div class="cluster">
          <button class="btn" disabled={disabled || unchanged}>{saving ? 'Saving…' : 'Save sandbox settings'}</button>
          <SettingsDraftStatus label="worker sandbox" dirty={!unchanged} disabled={saving} {discard} />
          <RoleNeed need={role} what="changing the worker sandbox" />
        </div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert" data-sandbox-error>{error}</p>{/if}
    {#if message}<p class="hint" role="status" data-sandbox-saved>{message}</p>{/if}
  </div>
</section>