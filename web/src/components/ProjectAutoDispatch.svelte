<script>
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, refreshBoard} from '../lib/store.svelte.js';
  import {track, rebase, isDirty, conflictOf, accept} from '../lib/settingsDraft.js';

  let {project} = $props();
  const path = $derived(`/projects/${enc(project)}/settings`);
  const role = $derived(need('PATCH', path));
  const current = $derived(ui.settings?.auto_dispatch);
  // The unsaved choice survives board polls; a different saved value is shown as a conflict (settingsDraft.js).
  let field = $state(track(undefined, ''));
  $effect(() => { const saved = current, p = project; untrack(() => { field = rebase(field, saved, p); }); });
  let saving = $state(false), message = $state(''), error = $state('');
  const disabled = $derived(saving || ui.busy || !!role);
  const dirty = $derived(isDirty(field, current));
  const conflict = $derived(conflictOf(field, current) ? `auto-dispatch is ${current ? 'on' : 'off'}` : '');

  async function save(event) {
    event.preventDefault();
    if (disabled || typeof current !== 'boolean' || !dirty || field.project !== project) return;
    const target = project, auto_dispatch = field.value;
    saving = true;
    message = error = '';
    try {
      const result = await api(path, {method: 'PATCH', body: JSON.stringify({auto_dispatch})});
      if (result?.auto_dispatch !== auto_dispatch) throw new Error('The controller did not confirm the setting.');
      if (target === ui.project) await refreshBoard();
      message = 'Auto-dispatch saved.';
    } catch (e) {
      error = e.detail?.error || e.message;
    } finally {
      saving = false;
    }
  }
</script>

<section class="panel" aria-labelledby="auto-dispatch-heading">
  <header><div class="cluster"><h2 id="auto-dispatch-heading">Auto-dispatch</h2><InfoNote topic="auto-dispatch">Auto-dispatch is on by default, also for projects that existed before it. The controller starts every Ready card on its own while capacity allows, highest priority first and then oldest first. Manual and triaged cards both start. A Todo card becomes Ready when its dependencies are done, and auto-dispatch then starts it. A card still waits for dependencies, a free checkout, spending limits and provider policy, and it stops at the retry limit. A card that you released, or whose plan you approved without running, is on hold until you run it. Without an approved reviewer, a finished card goes to Review for you. With one, the reviewer flow runs for triaged cards. Turn it off to start cards yourself with Dispatch or Run.</InfoNote></div></header>
  <div class="body">
    {#if !project}<p class="hint">Open a project to see its auto-dispatch setting.</p>
    {:else if ui.settings === null && !ui.boardErrors.some(e => e.startsWith('settings:'))}
      <p class="hint" role="status">Loading project settings…</p>
    {:else if typeof current !== 'boolean'}
      <p class="note warn" role="status">Auto-dispatch is unavailable. The controller did not report this setting.</p>
    {:else}
      <form class="form" onsubmit={save}>
        <label class="check"><input type="checkbox" checked={field.value} {disabled} aria-describedby="dispatch-triage" onchange={e => { field = accept({...field, value: e.currentTarget.checked}, current, project); message = error = ''; }}> Start Ready cards automatically</label>
        <p class="hint" id="dispatch-triage">Auto-dispatch also turns on automatic triage.</p>
        <SettingsDraftStatus {conflict} />
        <div class="cluster">
          <button class="btn" disabled={disabled || !dirty}>{saving ? 'Saving…' : 'Save auto-dispatch'}</button>
          <SettingsDraftStatus label="auto-dispatch" {dirty} disabled={saving} discard={() => { field = track(current, project); message = error = ''; }} />
          <RoleNeed need={role} what="changing auto-dispatch" />
        </div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert">{error}</p>{/if}
    {#if message}<p class="hint" role="status">{message}</p>{/if}
  </div>
</section>
