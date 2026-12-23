<script>
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import SettingsActions from './SettingsActions.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc} from '../lib/api.js';
  import {ui, need, submit, refreshBoard, projectLabel} from '../lib/store.svelte.js';
  import {accept, conflictOf, isDirty, rebase, track} from '../lib/settingsDraft.js';

  const current = $derived(ui.settings?.repo_map_budget);
  const path = $derived(`/projects/${enc(ui.project)}/settings`);
  const role = $derived(need('PATCH', path));
  // The unsaved budget survives board polls; null is the automatic size (settingsDraft.js).
  let field = $state(track(undefined, '')), error = $state('');
  const budget = $derived(field.value);
  let saving = $state(false), saved = $state(false);
  function reset() { field = track(current, ui.project); error = ''; saved = false; }
  $effect(() => {
    const value = current, project = ui.project;
    untrack(() => { if (field.project !== project) { error = ''; saved = false; } field = rebase(field, value, project); });
  });
  const dirty = $derived(isDirty(field, current));
  const conflict = $derived(conflictOf(field, current) ? current === null ? 'automatic size' : `${current} tokens` : '');
  const invalid = $derived(budget != null && (!Number.isInteger(budget) || budget < 0 || budget > 8000));

  async function save() {
    if (role || ui.busy || invalid || !dirty) return;
    const repo_map_budget = budget ?? null, project = ui.project;
    saving = true; error = '';
    const ok = await submit(async () => {
      await api(path, {method: 'PATCH', body: JSON.stringify({repo_map_budget})});
      await refreshBoard();
    }, 'Repository map budget saved.', projectLabel(ui.project));
    saving = false;
    if (project !== ui.project) return;
    saved = ok;
    if (!ok) error = ui.failure;
  }
</script>

<section class="panel cc-fields" aria-labelledby="repo-map-settings">
  <header><div class="cluster"><h2 id="repo-map-settings" tabindex="-1">Repository map</h2><InfoNote topic="repository map budget">Leave the budget blank to size the map from the model window. Set it to zero to omit the automatic map. The tool can request its own budget.</InfoNote></div></header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to set its repository map budget.</p>
    {:else if current === undefined}<p class="note warn" role="status">The controller did not report a repository map budget for this project.</p>
    {:else}
      <form class="form" oninput={() => { field = accept(field, current, ui.project); saved = false; error = ''; }} onsubmit={event => { event.preventDefault(); save(); }}>
        <label class="field narrow"><span>Estimated tokens</span><input type="number" min="0" max="8000" step="1" placeholder="Automatic" bind:value={field.value}
          aria-invalid={invalid} aria-describedby={invalid ? 'map-error' : undefined} disabled={ui.busy || !!role}>
          {#if invalid}<span class="err small" id="map-error">Enter a whole number from 0 to 8,000.</span>{/if}</label>
        <SettingsDraftStatus {conflict} />
        <SettingsActions label="Save map budget" {dirty} {invalid} {saving} {saved} {error} {reset} {role} what="changing the repository map budget" />
      </form>
    {/if}
  </div>
</section>
