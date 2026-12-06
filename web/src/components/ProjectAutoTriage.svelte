<script>
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, refreshBoard} from '../lib/store.svelte.js';

  let {project} = $props();
  const path = $derived(`/projects/${enc(project)}/settings`);
  const role = $derived(need('PATCH', path));
  const current = $derived(ui.settings?.auto_triage);
  let enabled = $derived(current);
  let saving = $state(false), message = $state(''), error = $state('');
  const disabled = $derived(saving || ui.busy || !!role);

  async function save(event) {
    event.preventDefault();
    if (disabled || typeof current !== 'boolean' || current === enabled) return;
    const target = project, auto_triage = enabled;
    saving = true;
    message = error = '';
    try {
      const result = await api(path, {method: 'PATCH', body: JSON.stringify({auto_triage})});
      if (result?.auto_triage !== auto_triage) throw new Error('The controller did not confirm the setting.');
      if (target === ui.project) await refreshBoard();
      message = 'Automatic triage saved.';
    } catch (e) {
      error = e.detail?.error || e.message;
    } finally {
      saving = false;
    }
  }
</script>

<section class="panel" aria-labelledby="auto-triage-heading">
  <header><h2 id="auto-triage-heading">Automatic triage</h2></header>
  <div class="body">
    {#if !project}<p class="hint">Open a project to see its triage setting.</p>
    {:else if ui.settings === null && !ui.boardErrors.some(e => e.startsWith('settings:'))}
      <p class="hint" role="status">Loading project settings…</p>
    {:else if typeof current !== 'boolean'}
      <p class="note warn" role="status">Automatic triage is unavailable. The controller did not report this setting.</p>
    {:else}
      <p class="hint" id="auto-triage-help">Automatic triage is on by default. To turn it off for this project, uncheck the box and save. The controller plans cards in triage. Workers still need an approved reviewer, and project policies still apply.</p>
      <form class="form" onsubmit={save}>
        <label class="check"><input type="checkbox" bind:checked={enabled} {disabled} aria-describedby="auto-triage-help" onchange={() => { message = error = ''; }}> Enable automatic triage</label>
        <div class="cluster">
          <button class="btn" disabled={disabled || enabled === current}>{saving ? 'Saving…' : 'Save automatic triage'}</button>
          <RoleNeed need={role} what="changing automatic triage" />
        </div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert">{error}</p>{/if}
    {#if message}<p class="hint" role="status">{message}</p>{/if}
  </div>
</section>
