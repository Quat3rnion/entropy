<script>
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, refreshBoard} from '../lib/store.svelte.js';
  import {track, rebase, isDirty, conflictOf, accept} from '../lib/settingsDraft.js';
  import {autoRetryState, autoRetryBody} from '../lib/autoRetry.js';

  let {project} = $props();
  const path = $derived(`/projects/${enc(project)}/settings`);
  const role = $derived(need('PATCH', path));
  const read = $derived(autoRetryState(ui.settings, ui.boardErrors.some(e => e.startsWith('settings:'))));
  const current = $derived(ui.settings?.auto_retry);
  const dispatchOff = $derived(ui.settings?.auto_dispatch === false);
  // The unsaved choice survives board polls; a different saved value is shown as a conflict (settingsDraft.js).
  let field = $state(track(undefined, ''));
  $effect(() => { const saved = current, p = project; untrack(() => { field = rebase(field, saved, p); }); });
  let saving = $state(false), message = $state(''), error = $state('');
  const disabled = $derived(saving || ui.busy || !!role);
  const dirty = $derived(isDirty(field, current));
  const conflict = $derived(conflictOf(field, current) ? `automatic retry is ${current ? 'on' : 'off'}` : '');

  async function save(event) {
    event.preventDefault();
    if (disabled || read !== 'ready' || !dirty || field.project !== project) return;
    const target = project, body = autoRetryBody(field.value);
    saving = true;
    message = error = '';
    try {
      const result = await api(path, {method: 'PATCH', body: JSON.stringify(body)});
      if (result?.auto_retry !== body.auto_retry) throw new Error('The controller did not confirm the setting.');
      if (target === ui.project) await refreshBoard();
      message = 'Automatic retry saved.';
    } catch (e) {
      error = e.detail?.error || e.message;
      field = track(current, project); // a refused save shows the saved value again
    } finally {
      saving = false;
    }
  }
</script>

<section class="panel" aria-labelledby="auto-retry-heading">
  <header><div class="cluster"><h2 id="auto-retry-heading">Automatic retry</h2><InfoNote topic="automatic retry">Automatic retry is off by default. It retries a card that was blocked because its checks failed, or because the worker reached the model turn limit of the project. The controller waits 2 minutes before the first retry, 10 minutes before the second and 30 minutes before each later one. The attempt limit of a card is 3 unless you changed it for that card. Automatic retry never repeats a request with an unknown outcome. It does not retry a provider error, a denied write, a rework that could not start, or a card that an operator blocked or put on hold. If verification did not finish, the card waits for you.</InfoNote></div></header>
  <div class="body">
    {#if !project}<p class="hint">Open a project to see its automatic retry setting.</p>
    {:else if read === 'loading'}
      <p class="hint" role="status">Loading project settings…</p>
    {:else if read === 'unavailable'}
      <p class="note warn" role="status">Automatic retry is unavailable. The controller did not report this setting.</p>
    {:else if read === 'unsupported'}
      <!-- Mixed, not unchecked: the controller has no value, so the box must not read as "off". -->
      <label class="check"><input type="checkbox" {@attach el => { el.indeterminate = true; }} disabled aria-describedby="auto-retry-unsupported"> Retry blocked cards automatically</label>
      <p class="note warn" id="auto-retry-unsupported" role="status">This controller does not support automatic retry. Update the controller to use it.</p>
    {:else}
      <form class="form" onsubmit={save}>
        <label class="check"><input type="checkbox" checked={field.value} {disabled} aria-describedby="auto-retry-help{dispatchOff ? ' auto-retry-dispatch' : ''}" onchange={e => { field = accept({...field, value: e.currentTarget.checked}, current, project); message = error = ''; }}> Retry blocked cards automatically</label>
        <p class="hint" id="auto-retry-help">Automatic retry starts new model requests without you. It applies only to cards that are blocked after you turn it on, because checks failed or the turn limit was reached. The attempt limit of the card ends a series of retries.</p>
        {#if dispatchOff}<p class="note info" id="auto-retry-dispatch">Auto-dispatch is off. Automatic retry has no effect until auto-dispatch is on.</p>{/if}
        <SettingsDraftStatus {conflict} />
        <div class="cluster">
          <button class="btn" disabled={disabled || !dirty}>{saving ? 'Saving…' : 'Save automatic retry'}</button>
          <SettingsDraftStatus label="automatic retry" {dirty} disabled={saving} discard={() => { field = track(current, project); message = error = ''; }} />
          <RoleNeed need={role} what="changing automatic retry" />
        </div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert">{error}</p>{/if}
    {#if message}<p class="hint" role="status">{message}</p>{/if}
  </div>
</section>
