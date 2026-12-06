<script>
  import InfoNote from './InfoNote.svelte';
  import SshNote from './SshNote.svelte';
  import Combo from './Combo.svelte';
  import PathField from './PathField.svelte';
  import EnrollDirectoryAction from './EnrollDirectoryAction.svelte';
  import {put} from '../lib/api.js';
  import {ui, need, createProject, cloneProject, createAndLocate, locateProject, projectRows} from '../lib/store.svelte.js';
  import {sshUrlProblem, projectOptions} from '../lib/format.js';
  let {wide = false} = $props();
  let mode = $state('create'), name = $state(''), url = $state(''), dir = $state(''), target = $state(''), which = $state('existing');
  const phone = $derived(ui.health?.platform === 'android_local');
  const modes = $derived(phone ? [['create', 'Create', 'Create empty project'], ['clone', 'Clone', 'Clone from HTTPS remote']] :
    [['create', 'Create', 'Create empty project'], ['enroll', 'Enroll', 'Enroll existing checkout'], ['clone', 'Clone', 'Clone from SSH remote']]);
  const rows = $derived(projectRows().rows);
  let enrollment = $state();
  // The directory that enrollment into an existing project replaces. The confirmation step names it.
  const replaces = $derived(mode === 'enroll' && which === 'existing' && target ? (rows.find(r => r.id === target)?.directory ?? '') : '');
  const enrollmentNeed = $derived(need('POST', '/projects/id/location') || (which === 'new' && need('POST', '/projects')) || '');
  const urlBad = $derived(phone ? httpsProblem(url) : sshUrlProblem(url));
  const needsName = $derived(mode === 'create' || mode === 'clone' || (mode === 'enroll' && which === 'new'));
  const ready = $derived(!ui.busy && (!needsName || name.trim())
    && (mode !== 'clone' || (url.trim() && !urlBad)) && (mode !== 'enroll' || (dir && (which === 'new' || target))));
  const uid = Math.random().toString(36).slice(2, 7);
  let token = $state(''), username = $state(''), credentialError = $state(''), saving = $state(false);

  function httpsProblem(value) {
    if (!value.trim()) return '';
    try {
      const parsed = new URL(value);
      if (parsed.protocol === 'https:' && !parsed.username && !parsed.password && !parsed.search && !parsed.hash) return '';
    } catch { /* Show the same hint for a malformed URL. */ }
    return 'Enter an HTTPS URL without credentials, a query, or a fragment.';
  }

  async function saveCredential() {
    saving = true; credentialError = '';
    try {
      await put('/phone/git-credential', {url: url.trim(), token, username});
      token = username = '';
      credentialError = 'Git credential stored on this phone.';
    } catch (error) { credentialError = error.message; }
    finally { saving = false; }
  }

  async function run(e) {
    e.preventDefault();
    if (!ready) return;
    let ok = false;
    if (mode === 'create') ok = await createProject(name);
    else if (mode === 'clone') ok = await cloneProject(name, url);
    else { await enrollment?.review(); return; }
    if (ok) { name = url = dir = ''; target = ''; }
  }
  async function enroll(options) {
    const ok = which === 'new'
      ? await createAndLocate(name, dir, options, project => { target = project.id; which = 'existing'; })
      : await locateProject(target, dir, rows.find(r => r.id === target)?.name, options);
    if (ok) { name = dir = target = ''; }
  }
</script>

<div class="enroll">
  <div class="seg scroll" role="group" aria-label="Project action">
    {#each modes as [id, label, full] (id)}<button type="button" aria-pressed={mode === id} aria-label={full} onclick={() => (mode = id)}>{label}</button>{/each}
  </div>
  <form onsubmit={run} aria-label={modes.find(m => m[0] === mode)[2]}>
    {#if mode === 'enroll'}
      <div class="seg" role="group" aria-label="Enroll into">
        <button type="button" aria-pressed={which === 'existing'} onclick={() => (which = 'existing')}>Existing project</button>
        <button type="button" aria-pressed={which === 'new'} onclick={() => (which = 'new')}>New project</button>
      </div>
      {#if which === 'existing'}
        <Combo label="Project to enroll into" bind:value={target} options={projectOptions(rows)} loading={ui.projects === null && !ui.projectsError}
          error={ui.projectsError && !rows.length ? ui.projectsError : ''} empty="The controller has no projects. Use New project, or create one first." placeholder="Search projects" />
        {#if replaces}<p class="hint" data-enroll-replace-hint>This project already has a directory. Enrollment replaces it, and you confirm before it changes.</p>{/if}
      {/if}
    {/if}
    {#if needsName}
      <label class="field"><span>{mode === 'clone' ? 'Name for the cloned project' : 'Project name'}</span><input bind:value={name} required autocomplete="off"></label>
    {/if}
    {#if mode === 'enroll'}
      <PathField label="Directory on the controller host" bind:value={dir} hint="Choose a Git checkout or a plain folder. A plain folder needs your confirmation before Git is initialized." />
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
          {#if credentialError}<p class="hint" role="status">{credentialError}</p>{/if}
        </details>
      {:else if !wide}<SshNote short />{/if}
    {/if}
    {#if mode === 'create'}
      {#if phone}<p class="hint">Creates a private workspace on this phone.</p>
      {:else}<p class="hint">No directory yet.<InfoNote topic="empty projects">Creates an empty project with no directory. Enroll a checkout later from Control Center.</InfoNote></p>{/if}
    {/if}
    {#if mode === 'enroll'}
      {#key JSON.stringify([dir, which, target, name, ui.project])}
        <EnrollDirectoryAction bind:this={enrollment} directory={dir} label={which === 'new' ? 'Create and enroll' : 'Enroll checkout'} {ready} requiredRole={enrollmentNeed} onenroll={enroll} replaces={replaces} />
      {/key}
    {:else}
      <button class="btn small primary" disabled={!ready}>{ui.busy ? 'Working...' : mode === 'create' ? 'Create project' : 'Clone and create'}</button>
    {/if}
    {#if mode === 'clone' && ui.busy}<p class="hint" role="status">Git is cloning on the controller host. This can take a while.</p>{/if}
  </form>

</div>
