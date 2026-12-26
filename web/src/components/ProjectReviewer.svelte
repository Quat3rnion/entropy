<script>
  import {untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {api, enc} from '../lib/api.js';
  import {profilesPath} from '../lib/profiles.js';
  import {gitWayOut} from '../lib/checks.js';
  import {ui, need, refreshBoard} from '../lib/store.svelte.js';
  import {track, rebase, isDirty, conflictOf, accept} from '../lib/settingsDraft.js';

  let {project} = $props();
  const current = $derived(ui.settings?.auto_review_profile);
  const supported = $derived(current === null || typeof current === 'string');
  const path = $derived(`/projects/${enc(project)}/settings`);
  const role = $derived(need('PATCH', path));
  // The Combo uses '' for no reviewer. The unsaved choice survives board polls; a different saved reviewer is shown
  // as a conflict (settingsDraft.js), and a choice never moves to another project.
  const savedChoice = $derived(supported ? current ?? '' : undefined);
  let field = $state(track(undefined, ''));
  $effect(() => { const s = savedChoice, p = project; untrack(() => { field = rebase(field, s, p); }); });
  const dirty = $derived(isDirty(field, savedChoice));
  const conflicted = $derived(!!conflictOf(field, savedChoice));
  let saving = $state(false), message = $state(''), error = $state(''), revision = $state(0);
  const locked = $derived(saving || ui.busy || !!role);

  async function choicesFor(id) {
    const base = profilesPath(id);
    const [{profiles}, choices] = await Promise.all([api(base), api(`${base}/choices`)]);
    if (!Array.isArray(profiles) || !Array.isArray(choices?.agents) || typeof choices.orchestrator !== 'string')
      throw new Error('The controller did not report the profiles and agent definitions.');
    const agents = new Set(choices.agents.map(a => a.name));
    return profiles.filter(p => p.project_id === id && p.archived === false && p.id && p.id !== 'general' && p.name &&
      p.agent && p.agent !== choices.orchestrator && agents.has(p.agent))
      .map(p => ({value: p.id, label: p.name, sub: p.agent}));
  }
  const choices = $derived.by(() => { revision; return project && supported ? choicesFor(project) : null; });

  async function write(value) {
    if (!project || locked || !supported || field.project !== project || (value === null && current === null)) return;
    const target = project, confirming = value === current;
    saving = true;
    message = error = '';
    try {
      const result = await api(path, {method: 'PATCH', body: JSON.stringify({auto_review_profile: value})});
      if (result?.auto_review_profile !== value) throw new Error('The controller did not confirm the reviewer.');
      if (target === ui.project) await refreshBoard();
      // The controller confirmed this value: it is the new base, so a pending choice is not a concurrent edit.
      if (field.project === target) field = track(value ?? '', target);
      message = value === null ? 'Reviewer cleared.' : confirming ? 'Reviewer confirmed.' : 'Reviewer saved.';
    } catch (e) {
      error = e.detail?.error || e.message;
    } finally { saving = false; }
  }
</script>

<section class="panel" aria-labelledby="project-reviewer-heading">
  <header><h2 id="project-reviewer-heading">Adversarial reviewer</h2></header>
  <div class="body">
    {#if !project}<p class="hint">Open a project to see its reviewer.</p>
    {:else if ui.settings === null && !ui.boardErrors.some(e => e.startsWith('settings:'))}
      <p class="hint" role="status">Loading project settings…</p>
    {:else if !supported}
      <p class="note warn" role="status">Reviewer settings are unavailable. The controller did not report a reviewer setting.</p>
    {:else}
      <p class="hint">Automatic workers wait for a reviewer whose agent differs from their own. A fresh reviewer checks each candidate. Required forge checks still apply before a card moves to Done.</p>
      {#if ui.settings?.git_base === false}<p class="note info" role="status" data-reviewer-nogit>Automatic review needs a Git repository with a commit. Cards wait for your review. To use a reviewer, {gitWayOut(ui.settings)}.</p>{/if}
      {#await choices}
        <p class="hint" role="status">Loading reviewer profiles…</p>
      {:then options}
        {@const saved = options.find(o => o.value === current)}
        {#if current === null}<p>No reviewer configured.</p>
        {:else if saved}<p>Configured reviewer: <strong>{saved.label}</strong> · {saved.sub}</p>
          <p class="hint">If the profile or its agent changes, confirm the reviewer again to authorize the new configuration.</p>
        {:else}<p class="note warn" role="status">The configured reviewer is no longer eligible. Choose another profile or clear the reviewer.</p>{/if}
        <SettingsDraftStatus conflict={conflicted ? (current === null ? 'no reviewer' : `reviewer ${saved?.label ?? current}`) : ''} />
        <Combo label="Reviewer profile" bind:value={field.value} {options} disabled={locked} placeholder="Search reviewer profiles"
          empty="No active specialist profile has a named agent available for review."
          onchange={value => { field = accept({...field, value}, savedChoice, project); message = error = ''; }} />
        {#if !options.length}<p class="hint" data-reviewer-empty>An eligible profile is active, has a specialist agent, and is not the orchestrator. <button type="button" class="link" onclick={() => { ui.view = 'settings'; ui.cc = 'profiles'; }} data-open-profiles>Open Profiles</button> to add or change one.</p>{/if}
        <div class="cluster">
          <button class="btn" disabled={locked || !options.some(o => o.value === field.value)} onclick={() => write(field.value)}>{saved && field.value === current ? 'Confirm reviewer' : 'Save reviewer'}</button>
          <button class="btn" disabled={locked || current === null} onclick={() => write(null)}>Clear reviewer</button>
          <SettingsDraftStatus label="reviewer" {dirty} disabled={saving} discard={() => { field = track(savedChoice, project); message = error = ''; }} />
          <RoleNeed need={role} what="changing the reviewer" />
        </div>
      {:catch e}
        <p class="note bad" role="alert">{e.status === 404 ? 'Reviewer profiles are unavailable on this controller.' : 'Could not load reviewer profiles.'} {current === null ? 'No reviewer configured.' : 'The configured reviewer could not be verified.'}</p>
        <div class="cluster">
          <button class="btn" onclick={() => revision++}>Retry</button>
          {#if current !== null}<button class="btn" disabled={locked} onclick={() => write(null)}>Clear reviewer</button><RoleNeed need={role} what="changing the reviewer" />{/if}
        </div>
      {/await}
      {#if saving}<p class="hint" role="status">Saving reviewer…</p>{/if}
    {/if}
    {#if error}<p class="note bad" role="alert">{error}</p>{/if}
    {#if message}<p class="hint" role="status">{message}</p>{/if}
  </div>
</section>
