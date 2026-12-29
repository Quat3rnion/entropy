<script>
  import {onDestroy, tick} from 'svelte';
  import {post} from '../lib/api.js';
  import {need, refreshProjects, ui} from '../lib/store.svelte.js';
  import {redactText, sshUrlProblem} from '../lib/format.js';

  // The parent keys this selection by project, account, profile and original checkout.
  let {profile, current, close, detaching = false} = $props();
  const target = $derived({project: current.id, profile_id: profile.id});
  const previous = $derived(current.ssh_location?.directory ?? current.directory);
  const denied = $derived((detaching ? ['location'] : ['provision', 'browse', 'location'])
    .some(action => need('POST', `/ssh/${action}`, {signedIn: true})));
  const canCreate = $derived(!need('POST', '/ssh/checkout', {signedIn: true}));
  let action = $state(''), name = $state(''), url = $state(''), confirmCreate = $state(false);
  const clone = $derived(action === 'clone');
  const invalidName = $derived(name === '.' || name === '.git' || /^-|\.\.|[\\/\s\p{Cc}]/u.test(name) || new TextEncoder().encode(name).length > 200);
  const invalidUrl = $derived(clone && !!url && !validSource(url));
  const ready = $derived(canCreate && name && !invalidName && (!clone || (url && !invalidUrl)));
  let installed = $state(false), folder = $state(null), review = $state(false);
  const destination = $derived(`${folder?.directory}/${name}`);
  let busy = $state(''), error = $state(''), heading = $state(), active = true;
  const unchanged = $derived(current.ssh_location?.profile_id === profile.id && previous === folder?.directory);
  const folders = $derived((folder?.entries ?? []).filter(e => e?.kind === 'directory' && e.name
    && !['.', '..', '.git'].includes(e.name) && !/[\\/]/.test(e.name)));
  onDestroy(() => { active = false; });

  function validSource(value) {
    if (/[\s?#\\]/.test(value) || new TextEncoder().encode(value).length > 1024) return false;
    if (value.startsWith('git@')) return /^git@[^@:]+:.+/.test(value) && !sshUrlProblem(value);
    try {
      const source = new URL(value);
      if (!source.host || source.password || source.pathname.length < 2) return false;
      if (value.startsWith('https://')) return !source.username;
      return value.startsWith('ssh://') && !sshUrlProblem(value);
    } catch { return false; }
  }
  function choose(mode) {
    action = mode; name = url = error = ''; confirmCreate = false;
    heading?.focus();
  }
  function create() {
    if (!action || !ready || !confirmCreate || !folder) return;
    const request = {...target, directory: folder.directory, name, action, ...(clone ? {url} : {}), approved: true};
    return run(clone ? 'Cloning the repository…' : 'Initializing the repository…', async () => {
      try {
        const result = await post('/ssh/checkout', request, 315000);
        if (!active) return;
        if (result?.checkout !== true || result.directory !== destination) throw new Error('Unexpected checkout.');
        // Creation never attaches a location. The operator must approve the returned folder separately.
        await browse(result.directory);
        if (folder?.directory !== result.directory || !folder.checkout) throw new Error('Unexpected checkout.');
        review = true;
      } finally {
        choose('');
      }
    });
  }
  async function run(label, action) {
    if (busy || denied || !active) return;
    busy = label; error = '';
    try { await action(); }
    catch (e) {
      error = e.status === 404 ? 'Remote setup or this folder is unavailable on the controller.'
        : e.status ? redactText(e.message) : 'The result is unknown. Check the remote folder and current location before you try again.';
    } finally {
      busy = '';
      await tick();
      if (active) heading?.focus();
    }
  }
  async function browse(directory) {
    if (!active || denied) return;
    busy = 'Reading remote folders…';
    const result = await post('/ssh/browse', {...target, directory}, 35000);
    if (!result?.directory?.startsWith('/') || !Array.isArray(result.entries) || typeof result.checkout !== 'boolean') {
      throw new Error('Invalid remote folder listing.');
    }
    folder = result;
  }
  function install() {
    return run('Installing the remote helper…', async () => {
      const installation = await post('/ssh/provision', {...target, approved: true}, 120000);
      if (installation?.project_id !== current.id || installation.profile_id !== profile.id
        || installation.host_fingerprint !== profile.pin.fingerprint) throw new Error('Unexpected helper installation.');
      installed = true;
      await browse('');
    });
  }
  function open(directory) {
    return run('Reading remote folders…', () => browse(directory));
  }
  function approve() {
    if (ui.projectsError || (detaching ? current.ssh_location?.profile_id !== profile.id : !review || !folder || unchanged)) return;
    const request = {project: current.id, profile_id: detaching ? null : profile.id, directory: detaching ? null : folder.directory, approved: true,
      expected_directory: current.directory ?? null, expected_ssh_location: current.ssh_location ?? null};
    return run('Changing the project checkout…', async () => {
      try {
        const updated = await post('/ssh/location', request, 60000);
        if (updated?.id !== request.project || (detaching ? updated.ssh_location != null
          : updated.ssh_location?.profile_id !== request.profile_id || updated.ssh_location.directory !== request.directory)) throw new Error('Unexpected checkout.');
        if (active) {
          ui.projects = ui.projects.map(row => row.id === updated.id ? updated : row);
          ui.notice = detaching ? 'SSH checkout detached. Choose a local directory to enroll it.' : `SSH checkout set to ${profile.alias}: ${request.directory}.`;
          close();
        }
      } finally {
        review = false;
        if (active) await refreshProjects();
      }
    });
  }
</script>

<div class="stack tight wrap-any">
  <strong tabindex="-1" bind:this={heading}>{detaching ? 'Detach the remote checkout?' : review ? 'Review checkout change' : action ? (clone ? 'Clone a repository' : 'Initialize a repository') : installed ? 'Remote folders' : 'Install the remote helper?'}</strong>
  {#if denied}
    <p class="note warn">The controller does not report access to remote setup.</p>
  {:else if detaching}
    <p><code>{profile.user}@{profile.address}:{previous}</code></p>
    <p class="note warn">The board and history stay in this project. No files are copied or deleted. Detaching leaves the project without a checkout. Enroll a directory on the controller separately to work locally.</p>
    <div><button class="btn primary" disabled={!!busy || !!ui.projectsError} onclick={approve}>Approve detachment</button></div>
  {:else if !installed}
    <p class="hint">Install or update the Entropy helper under the remote SSH account <code>{profile.user}@{profile.address}</code>. Entropy uses it to browse folders and work in the approved checkout. This does not change the project location.</p>
    <div><button class="btn primary" disabled={!!busy} onclick={install}>Approve helper installation</button></div>
  {:else if review}
    <dl class="kv">
      <dt>Current</dt><dd>{previous ? `${current.ssh_location ? 'SSH' : 'Controller'}: ${previous}` : 'No checkout'}</dd>
      <dt>New</dt><dd><code>{profile.user}@{profile.address}:{folder.directory}</code></dd>
    </dl>
    {#if !folder.checkout}<p class="hint">This is a plain folder. Git will not be initialized.</p>{/if}
    <p class="note warn">The project keeps its board and history. No files are copied or deleted. Files, Terminal and project work will use this checkout as the remote SSH account. Change the location only when the project is idle.</p>
    <div class="cluster">
      <button class="btn primary" disabled={!!busy || !!ui.projectsError} onclick={approve}>Approve checkout change</button>
      <button class="btn" disabled={!!busy} onclick={() => review = false}>Back to folders</button>
    </div>
  {:else if action}
    {#if confirmCreate}
      <dl class="kv">
        <dt>Host</dt><dd>{profile.user}@{profile.address}</dd>
        {#if clone}<dt>Source</dt><dd><code>{url}</code></dd>{/if}
        <dt>Destination</dt><dd><code>{destination}</code></dd>
      </dl>
      <p class="note warn">This creates a Git repository on the remote host. The project location will not change until you approve it separately.</p>
      <div class="cluster">
        <button class="btn primary" disabled={!!busy || !ready} onclick={create}>{clone ? 'Approve clone' : 'Approve initialization'}</button>
        <button class="btn" disabled={!!busy} onclick={() => confirmCreate = false}>Edit details</button>
      </div>
    {:else}
      <p class="hint">Create a repository under <code>{folder.directory}</code>. The destination must be new or empty.</p>
      <label class="field"><span>New folder name</span><input bind:value={name} autocomplete="off" maxlength="200" aria-invalid={invalidName} aria-describedby={invalidName ? 'ssh-folder-help' : undefined} /></label>
      {#if invalidName}<p class="hint err" id="ssh-folder-help">Use a single name of up to 200 bytes without spaces, slashes, a leading dash or consecutive dots. The names . and .git are reserved.</p>{/if}
      {#if clone}
        <label class="field"><span>Repository URL</span><input bind:value={url} autocomplete="off" spellcheck="false" maxlength="1024" aria-invalid={invalidUrl} aria-describedby="ssh-source-help" /></label>
        <p class="hint" id="ssh-source-help" class:err={invalidUrl}>Use HTTPS, git@host:path or ssh://host/path without passwords, tokens, queries or fragments. Git uses credentials on the remote host.</p>
      {/if}
      <div><button class="btn primary" disabled={!ready} onclick={() => { confirmCreate = true; heading?.focus(); }}>Review creation</button></div>
    {/if}
    <div><button class="btn" disabled={!!busy} onclick={() => choose('')}>Back to folders</button></div>
  {:else}
    {#if folder}
      <p><code>{folder.directory}</code></p>
      <p class="hint">{unchanged ? 'Current project checkout.' : folder.checkout ? 'Git checkout found.' : 'Plain folder. You can use it without Git.'}</p>
    {/if}
    <div class="cluster">
      <button class="btn small" disabled={!!busy} onclick={() => open('')}>Remote home</button>
      {#if folder && folder.directory.lastIndexOf('/') > 0}
        <button class="btn small" disabled={!!busy} onclick={() => open(folder.directory.slice(0, folder.directory.lastIndexOf('/')) || '/')}>Up one level</button>
      {/if}
    </div>
    {#if folder}
      <ul class="plain rows" aria-label="Remote subfolders">
        {#each folders as entry}
          <li><button class="rowbtn" disabled={!!busy} aria-label="Open {entry.name}"
            onclick={() => open(`${folder.directory.replace(/\/$/, '')}/${entry.name}`)}><span class="wrap-any">{entry.name}/</span></button></li>
        {:else}<li class="hint">No subfolders listed.</li>{/each}
      </ul>
      <div class="cluster">
        <button class="btn primary" disabled={!!busy || unchanged || !!ui.projectsError}
          onclick={() => { review = true; error = ''; heading?.focus(); }}>Review checkout</button>
        {#if canCreate}
          <button class="btn" disabled={!!busy} onclick={() => choose('clone')}>Clone repository</button>
          <button class="btn" disabled={!!busy} onclick={() => choose('init')}>Initialize repository</button>
        {/if}
      </div>
    {/if}
  {/if}
  {#if busy}<p class="hint" role="status">{busy}</p>{/if}
  {#if error}<p class="note warn" role="alert">{error}</p>{/if}
  <div><button class="btn small" disabled={!!busy} onclick={close}>{detaching ? 'Cancel detachment' : 'Cancel setup'}</button></div>
</div>
