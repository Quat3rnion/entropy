<script>
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, submit, refreshBoard, projectLabel} from '../lib/store.svelte.js';
  const current = $derived(ui.settings?.plan_mode);
  const path = $derived(`/projects/${enc(ui.project)}/settings`);
  const role = $derived(need('PATCH', path));
  let enabled = $state(false), error = $state('');
  $effect(() => { ui.project; enabled = current === true; error = ''; });
  async function save() {
    error = '';
    const ok = await submit(async () => {
      await api(path, {method: 'PATCH', body: JSON.stringify({plan_mode: enabled})});
      await refreshBoard();
    }, 'Project plan mode saved.', projectLabel(ui.project));
    if (!ok) error = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="project-plan-mode">
  <header><div class="cluster"><h2 id="project-plan-mode">Plan mode</h2><InfoNote topic="project plan mode">The first run reads the project and writes a plan to the card. Work starts only after an operator approves the plan. A card can override this setting in its Workspace tab.</InfoNote></div></header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to set plan mode.</p>
    {:else if typeof current !== 'boolean'}<p class="note warn" role="status">The controller did not report plan mode for this project.</p>
    {:else}
      <form class="form" onsubmit={event => { event.preventDefault(); save(); }}>
        <label class="check"><input type="checkbox" bind:checked={enabled} disabled={ui.busy || !!role}> Require a plan before changes</label>
        <div class="cluster"><button class="btn" disabled={ui.busy || !!role || enabled === current}>Save plan mode</button><RoleNeed need={role} what="changing project plan mode" /></div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert" data-row-error>{error}</p>{/if}
  </div>
</section>
