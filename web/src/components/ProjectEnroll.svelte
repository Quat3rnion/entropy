<script>
  import {onMount} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  import RoleNeed from './RoleNeed.svelte';
  import SshNote from './SshNote.svelte';
  import Combo from './Combo.svelte';
  import PathField from './PathField.svelte';
  import EnrollDirectoryAction from './EnrollDirectoryAction.svelte';
  import {api, put} from '../lib/api.js';
  import {ui, need, createProject, cloneProject, createAndLocate, locateProject, projectRows} from '../lib/store.svelte.js';
  import {sshUrlProblem, projectOptions, newProjectFolder, PROJECT_ACCESS_HINT} from '../lib/format.js';
  let {wide = false, active = true} = $props();
  let action = $state('New'), remote = $state(false), name = $state(''), url = $state(''), dir = $state(''), target = $state(''), which = $state('new');
  const phone = $derived(ui.health?.platform === 'android_local');
  const platformKnown = $derived(!!ui.health && !ui.health.error);
  const mode = $derived(action === 'New' ? 'create' : phone || remote ? 'clone' : 'enroll');
  let roots = $state(null), root = $state(''), rootsError = $state(''), retry = $state(0);
  const requiredRole = $derived(mode === 'clone' ? need('POST', '/projects/clone') :
    need('POST', '/projects') || (!phone && need('GET', '/fs/project-roots')));
  const folder = $derived(mode === 'create' && !phone ? newProjectFolder(roots?.find(r => r.path === root), name) : {});
  $effect(() => {
    if (!active || !platformKnown || mode !== 'create' || phone || requiredRole) return;
    retry;
    let current = true;
    roots = null; rootsError = '';
    api('/fs/project-roots').then(list => {
      if (!current) return;
      if (!Array.isArray(list) || list.some(r => !r?.path?.startsWith('/') || typeof r.can_create !== 'boolean')) throw new Error('The controller did not return a valid list of project roots.');
      roots = list;
      if (!list.some(r => r.path === root && r.can_create)) root = list.find(r => r.can_create)?.path ?? '';
    }).catch(e => { if (current) rootsError = e.message; });
    return () => { current = false; };
  });
  const rows = $derived(ui.projects ? projectRows().rows.filter(row => !row.ssh_location) : []);
  let enrollment = $state();
  // The directory that enrollment into an existing project replaces. The confirmation step names it.
  const replaces = $derived(mode === 'enroll' && which === 'existing' && target ? (rows.find(r => r.id === target)?.directory ?? '') : '');
  const enrollmentNeed = $derived(need('GET', '/fs/project-roots') || need('POST', '/projects/id/location') || (which === 'new' && need('POST', '/projects')) || '');
  const urlBad = $derived(phone ? httpsProblem(url) : sshUrlProblem(url));
  const needsName = $derived(mode === 'create' || mode === 'clone' || (mode === 'enroll' && which === 'new'));
  const ready = $derived(platformKnown && !ui.busy && (!needsName || name.trim())
    && (mode === 'enroll' || !requiredRole) && (mode !== 'create' || phone || folder.path)
    && (mode !== 'clone' || (url.trim() && !urlBad)) && (mode !== 'enroll' || (dir && (which === 'new' || rows.some(row => row.id === target)))));
  const uid = Math.random().toString(36).slice(2, 7);
  let token = $state(''), username = $state(''), credentialError = $state(''), credentialNotice = $state(''), saving = $state(false);
  onMount(() => registerDraft({
    scope: 'view', label: 'project enrollment',
    dirty: () => active && !!(name.trim() || url.trim() || dir || token || username.trim()),
    discard: () => { name = url = dir = token = username = target = ''; credentialError = credentialNotice = ''; }
  }));

  function httpsProblem(value) {
    if (!value.trim()) return '';
    try {
      const parsed = new URL(value);
      if (parsed.protocol === 'https:' && !parsed.username && !parsed.password && !parsed.search && !parsed.hash) return '';
    } catch { /* Show the same hint for a malformed URL. */ }
    return 'Enter an HTTPS URL without credentials, a query, or a fragment.';
  }

  async function saveCredential() {
    saving = true; credentialError = ''; credentialNotice = '';
    try {
      await put('/phone/git-credential', {url: url.trim(), token, username});
      token = username = '';
      credentialNotice = 'Git credential stored on this phone.';
    } catch (error) { credentialError = error.message; }
    finally { saving = false; }
  }

  async function run(e) {
    e.preventDefault();
    if (!ready) return;
    let ok = false;
    if (mode === 'create') ok = await createProject(name, phone ? undefined : root);
    else if (mode === 'clone') ok = await cloneProject(name, url);
    else { await enrollment?.review(); return; }
    if (ok) { name = url = dir = ''; target = ''; }
  }
  async function enroll(options) {
    if (!ready) return;
    const ok = which === 'new'
      ? await createAndLocate(name, dir, options, project => { target = project.id; which = 'existing'; })
      : await locateProject(target, dir, rows.find(r => r.id === target)?.name, options);
    if (ok) { name = dir = target = ''; }
  }
</script>

<div class="enroll">
  <div class="seg scroll" role="group" aria-label="Project action">
    {#each ['New', 'Import'] as label}<button type="button" aria-pressed={action === label} onclick={() => (action = label)}>{label}</button>{/each}
  </div>
  {#if !platformKnown}
    <p class="hint" role="status">{ui.health?.error ? `Cannot check the controller platform: ${ui.health.error}. Check the connection and try again.` : 'Checking the controller platform...'}</p>
  {:else}
  <form onsubmit={run} aria-label="{action} project">
    {#if action === 'Import' && !phone}
      <div class="seg scroll" role="group" aria-label="Import source">
        <button type="button" aria-pressed={!remote} onclick={() => (remote = false)}>Existing directory</button>
        <button type="button" aria-pressed={remote} onclick={() => (remote = true)}>Clone remote</button>
      </div>
    {/if}
    {#if mode === 'enroll'}
      <div class="seg scroll" role="group" aria-label="Import into">
        <button type="button" aria-pressed={which === 'new'} onclick={() => (which = 'new')}>New project</button>
        <button type="button" aria-pressed={which === 'existing'} onclick={() => (which = 'existing')}>Existing project</button>
      </div>
      {#if which === 'existing'}
        <Combo label="Destination project" bind:value={target} options={projectOptions(rows)} loading={ui.projects === null && !ui.projectsError}
          error={ui.projectsError && !rows.length ? ui.projectsError : ''} empty={ui.projects?.length ? 'SSH projects use Project location in Control Center.' : 'The controller has no projects. Use New project, or create one first.'} placeholder="Search projects" />
        {#if replaces}<p class="hint" data-enroll-replace-hint>This project already has a directory. You must confirm before replacing it.</p>{/if}
      {/if}
    {/if}
    {#if needsName}
      <label class="field"><span>{mode === 'clone' ? 'Name for the cloned project' : 'Project name'}</span><input bind:value={name} required autocomplete="off" aria-invalid={folder.problem ? 'true' : undefined} aria-describedby={folder.problem ? `name-h-${uid}` : undefined}></label>
      {#if folder.problem}<p id="name-h-{uid}" class="hint bad-t" role="alert">{folder.problem}</p>{/if}
    {/if}
    {#if mode === 'enroll'}
      <PathField projectImport disabled={!!enrollmentNeed} label="Directory on the controller host" bind:value={dir} hint="Choose a Git checkout or a plain folder. A folder needs no Git." />
    {/if}
    {#if mode === 'clone'}
      <label class="field"><span>{phone ? 'HTTPS remote' : 'SSH remote'}</span>
        <input bind:value={url} required autocomplete="off" spellcheck="false" placeholder={phone ? 'https://host/org/repo.git' : 'git@host:org/repo.git'} aria-invalid={urlBad ? 'true' : undefined} aria-describedby="url-h-{uid}"></label>
      <p id="url-h-{uid}" class="hint" class:bad-t={urlBad}>{urlBad || (phone ? 'Git uses HTTPS. Do not put credentials in the URL.' : 'Accepted: git@host:path or ssh://host/path. No passwords in the URL. The controller checks the URL again.')}</p>
      {#if phone}
        <details class="disclosure">
          <summary>Git credentials</summary>
          <label class="field">Username (optional)<input bind:value={username} autocomplete="off"></label>
          <label class="field">Access token<input type="password" bind:value={token} autocomplete="off"></label>
          <button type="button" class="btn small" disabled={!url.trim() || !!urlBad || !token || saving} onclick={saveCredential}>Store credential for this repository</button>
          {#if credentialNotice}<p class="hint ok-t" role="status">{credentialNotice}</p>{/if}
          {#if credentialError}<p class="hint bad-t" role="alert">{credentialError}</p>{/if}
        </details>
      {:else if !wide}<SshNote short />{/if}
    {/if}
    {#if mode === 'create'}
      {#if phone}<p class="hint">Creates a private workspace on this phone.</p>
      {:else if !requiredRole}
        {#if rootsError}<p class="note bad" role="alert">Could not check project roots: {rootsError}</p>
        {:else if roots === null}<p class="hint" role="status">Checking project roots...</p>
        {:else}
          {#if roots.length}
            <label class="field"><span>Project root</span>
              <select bind:value={root} disabled={!root}>
                {#if !root}<option value="">No writable root</option>{/if}
                {#each roots as r}<option value={r.path} disabled={!r.can_create}>{r.path}</option>{/each}
              </select>
            </label>
          {/if}
          <p class="hint wrap-any" role="status">{#if folder.path}New Git folder: <code>{folder.path}</code>{:else if root}The project name will be the name of a new Git folder in this root.{:else}No writable project root. Set <code>ENTROPY_FS_ROOTS</code> to a writable directory on the controller host and restart the controller.{/if}</p>
          {#each roots.filter(r => !r.can_create) as r}
            <p class="note warn wrap-any"><code>{r.path}</code>: {r.problem || 'Cannot create a folder here.'} {r.can_import ? 'Use Import for this checkout.' : ''}</p>
          {/each}
        {/if}
        {#if rootsError || roots?.some(r => !r.can_create) || roots?.length === 0}
          <p class="hint wrap-any">{PROJECT_ACCESS_HINT}</p>
          <div><button class="btn small" type="button" onclick={() => retry++}>Check roots again</button></div>
        {/if}
      {/if}
    {/if}
    {#if mode === 'enroll'}
      {#key JSON.stringify([dir, which, target, name, ui.project, replaces])}
        <EnrollDirectoryAction bind:this={enrollment} directory={dir} label="Import directory" {ready} requiredRole={enrollmentNeed} onenroll={enroll} replaces={replaces} />
      {/key}
    {:else}
      <button class="btn small primary" disabled={!ready}>{ui.busy ? 'Working...' : mode === 'create' ? 'Create project' : 'Clone and create'}</button>
      <RoleNeed need={requiredRole} what={action} />
    {/if}
    {#if mode === 'clone' && ui.busy}<p class="hint" role="status">Git is cloning on the controller host. This can take a while.</p>{/if}
  </form>
  {/if}

</div>
