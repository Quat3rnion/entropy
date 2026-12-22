<script>
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, submit, refreshBoard, projectLabel} from '../lib/store.svelte.js';
  import {track, rebase, isDirty, conflictOf, accept} from '../lib/settingsDraft.js';
  const current = $derived(ui.settings?.plan_mode);
  const path = $derived(`/projects/${enc(ui.project)}/settings`);
  const role = $derived(need('PATCH', path));
  // The unsaved choice survives board polls; a different saved value is shown as a conflict (settingsDraft.js).
  // A field belongs to one project, so a switch shows the new project's saved value.
  let field = $state(track(undefined, '')), error = $state('');
  $effect(() => {
    const saved = typeof current === 'boolean' ? current : undefined, p = ui.project;
    untrack(() => { if (field.project !== p) error = ''; field = rebase(field, saved, p); });
  });
  const dirty = $derived(typeof current === 'boolean' && isDirty(field, current));
  const conflict = $derived(conflictOf(field, current) ? `plan mode is ${current ? 'on' : 'off'}` : '');
  async function save() {
    if (!dirty || field.project !== ui.project) return;
    error = '';
    const project = field.project, plan_mode = field.value;
    const ok = await submit(async () => {
      await api(`/projects/${enc(project)}/settings`, {method: 'PATCH', body: JSON.stringify({plan_mode})});
      if (project === ui.project) await refreshBoard();
    }, 'Project plan mode saved.', projectLabel(project));
    if (!ok && project === ui.project) error = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="project-plan-mode">
  <header><div class="cluster"><h2 id="project-plan-mode">Plan mode</h2><InfoNote topic="project plan mode">The first run reads the project and writes a plan to the card. Work starts only after an operator approves the plan. A card can override this setting in its Workspace tab.</InfoNote></div></header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to set plan mode.</p>
    {:else if typeof current !== 'boolean'}<p class="note warn" role="status">The controller did not report plan mode for this project.</p>
    {:else}
      <form class="form" onsubmit={event => { event.preventDefault(); save(); }}>
        <label class="check"><input type="checkbox" checked={field.value} disabled={ui.busy || !!role} onchange={e => { field = accept({...field, value: e.currentTarget.checked}, current, ui.project); error = ''; }}> Require a plan before changes</label>
        <SettingsDraftStatus {conflict} />
        <div class="cluster"><button class="btn" disabled={ui.busy || !!role || !dirty}>Save plan mode</button>
          <SettingsDraftStatus label="plan mode" {dirty} disabled={ui.busy} discard={() => { field = track(current, ui.project); error = ''; }} />
          <RoleNeed need={role} what="changing project plan mode" /></div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert" data-row-error>{error}</p>{/if}
  </div>
</section>
