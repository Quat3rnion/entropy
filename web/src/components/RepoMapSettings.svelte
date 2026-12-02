<script>
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, submit, refreshBoard, projectLabel} from '../lib/store.svelte.js';

  const current = $derived(ui.settings?.repo_map_budget);
  const path = $derived(`/projects/${enc(ui.project)}/settings`);
  const role = $derived(need('PATCH', path));
  let budget = $state(), error = $state('');
  $effect(() => { ui.project; budget = current ?? undefined; error = ''; });
  const invalid = $derived(budget != null && (!Number.isInteger(budget) || budget < 0 || budget > 8000));

  async function save() {
    const repo_map_budget = budget ?? null;
    error = '';
    const ok = await submit(async () => {
      await api(path, {method: 'PATCH', body: JSON.stringify({repo_map_budget})});
      await refreshBoard();
    }, 'Repository map budget saved.', projectLabel(ui.project));
    if (!ok) error = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="repo-map-settings">
  <header><div class="cluster"><h2 id="repo-map-settings">Repository map</h2><InfoNote topic="repository map budget">Leave the budget blank to size the map from the model window. Set it to zero to omit the automatic map. The tool can request its own budget.</InfoNote></div></header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to set its repository map budget.</p>
    {:else if current === undefined}<p class="note warn" role="status">The controller did not report a repository map budget for this project.</p>
    {:else}
      <form class="inline-form" onsubmit={event => { event.preventDefault(); save(); }}>
        <label class="field"><span>Estimated tokens</span><input type="number" min="0" max="8000" step="1" placeholder="Automatic" bind:value={budget} disabled={ui.busy || !!role}></label>
        <div class="cluster"><button class="btn" disabled={ui.busy || !!role || invalid || (budget ?? null) === current}>Save map budget</button><RoleNeed need={role} what="changing the repository map budget" /></div>
      </form>
    {/if}
    {#if error}<p class="note bad" role="alert" data-row-error>{error}</p>{/if}
  </div>
</section>
