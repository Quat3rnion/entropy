<script>
  import {onMount, tick} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import ForgeCredential from './ForgeCredential.svelte';
  import ForgeUpstreamFeed from './ForgeUpstreamFeed.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc} from '../lib/api.js';
  import {need, ui} from '../lib/store.svelte.js';
  import {redactText} from '../lib/format.js';

  let {project, initial} = $props();
  const uid = $props.id();
  const path = $derived(`/projects/${enc(project)}/forge/upstreams`);
  const restricted = $derived(need('POST', path));
  const names = {github: 'GitHub', gitlab: 'GitLab'};
  const labels = {mirror: 'Mirror', publish_target: 'Publish target'};
  const identity = row => redactText(`${row.host}/${row.repository}`);
  const endpoint = row => `${path}/${enc(row.id)}`;
  const admin = $derived(ui.auth.principal?.id && ['owner', 'admin'].includes(ui.auth.principal.role));
  function canManage(row) {
    const credential = `${endpoint(row)}/credential`;
    return admin && !need('GET', credential, {signedIn: true}) && !need('PUT', credential, {signedIn: true})
      && !need('POST', `${credential}/remove`, {signedIn: true});
  }
  let managing = $state(''), changing = $state(false);
  let rows = $state(null), busy = $state(false), error = $state(''), message = $state('');
  let editing = $state(false), review = $state(false), platform = $state(''), host = $state(''), repository = $state(''), roles = $state([]);
  let addButton = $state(), first = $state(), confirm = $state();
  const draft = $derived({platform, host: host.trim(), repository: repository.trim(), roles});
  const invalidHost = $derived(!/^[\w.-]+(:\d{1,5})?$/.test(draft.host) || redactText(draft.host) !== draft.host);
  const invalidRepo = $derived(!/^[\w.-]+(\/[\w.-]+)+$/.test(draft.repository) || (platform === 'github' && draft.repository.split('/').length !== 2) || redactText(draft.repository) !== draft.repository);
  const invalid = $derived(!platform || invalidHost || invalidRepo || !roles.length);
  let live = true;

  onMount(() => {
    if (Array.isArray(initial)) rows = initial;
    else load();
    return () => { live = false; };
  });
  async function load() {
    busy = true; error = ''; message = ''; rows = null; managing = '';
    try {
      const data = await api(path, {cache: 'no-store'});
      if (!Array.isArray(data)) throw new Error();
      rows = data;
    } catch (e) {
      error = e.status === 404 ? 'Secondary upstreams are unavailable on this controller.' : 'Could not read secondary upstreams.';
    } finally { busy = false; }
  }
  async function edit(open) {
    editing = open; review = false; message = ''; error = ''; managing = '';
    if (!open) { platform = host = repository = ''; roles = []; }
    await tick();
    (open ? first : addButton)?.focus();
  }
  async function save(row) {
    const method = row ? 'DELETE' : 'POST', route = row ? endpoint(row) : path;
    if (!live || project !== ui.project || busy || need(method, route) || (!row && (!review || invalid))) return;
    busy = true; error = ''; message = '';
    try {
      await api(route, {method, redirect: 'error', body: row ? undefined : JSON.stringify(draft)});
      if (!live) return;
      await load();
      if (error) { editing = review = false; return; }
      await edit(false);
      message = row ? 'Upstream removed.' : 'Upstream added.';
    } catch (e) {
      error = e.status === 409 && row ? 'Refresh the upstreams and remove the upstream token first.'
        : e.status === 409 ? 'This repository is already in use. Check the origin and secondary upstreams.'
        : e.status === 400 ? 'The controller refused this change. Check the repository and roles.'
        : 'Could not confirm the change. Refresh the list before trying again.';
      if (!row) review = false;
    } finally { busy = false; }
  }
</script>

<section class="panel upstreams" aria-labelledby={uid}>
  <header>
    <h2 id={uid}>Secondary upstreams</h2>
    <div class="cluster">
      <button class="btn small" disabled={busy || editing || changing} onclick={load}>Refresh upstreams</button>
      {#if rows && !editing}
        <button class="btn small" bind:this={addButton} disabled={busy || changing || !!restricted} onclick={() => edit(true)}>Add upstream</button>
        <RoleNeed need={restricted} what="adding upstreams" />
      {/if}
    </div>
  </header>
  <div class="body">
    <p class="hint">Origin stays primary. Assigning a role does not copy or publish code.</p>
    {#if busy}<p role="status">Updating upstreams...</p>
    {:else if error}<p class="note warn" role="alert">{error}</p>
    {:else if message}<p role="status" class="ok-t">{message}</p>{/if}
    {#if editing}
      {#if review}
        <div class="stack tight">
          <h3>Add {names[platform]} upstream?</h3>
          <strong>{identity(draft)}</strong>
          <p>{roles.map(role => labels[role]).join(' · ')}</p>
          <div class="cluster">
            <button class="btn primary" bind:this={confirm} disabled={busy || !!restricted} onclick={() => save(null)}>Confirm addition</button>
            <button class="btn" disabled={busy} onclick={() => edit(true)}>Back</button>
            <button class="btn" disabled={busy} onclick={() => edit(false)}>Cancel</button>
          </div>
        </div>
      {:else}
        <form class="stack tight" aria-label="Add upstream" onsubmit={async e => {
          e.preventDefault();
          if (invalid || restricted) return;
          review = true; error = ''; await tick(); confirm?.focus();
        }}>
          <div class="fields">
            <label class="field"><span>Platform</span>
              <select bind:this={first} bind:value={platform} required>
                <option value="" disabled>Choose platform</option>
                {#each Object.entries(names) as [key, name]}<option value={key}>{name}</option>{/each}
              </select>
            </label>
            <label class="field"><span>Host</span><input bind:value={host} required maxlength="253" autocomplete="off" spellcheck="false" placeholder="git.example.com" /></label>
            <label class="field"><span>Repository path</span><input bind:value={repository} required maxlength="253" autocomplete="off" spellcheck="false" placeholder={platform === 'gitlab' ? 'group/subgroup/project' : 'owner/repository'} /></label>
          </div>
          <p class="hint" class:err={host && invalidHost || repository && invalidRepo}>Enter a host with an optional port and a repository path. Do not include a URL or credentials.</p>
          <fieldset class="field"><legend>Roles · choose at least one</legend>
            <div class="cluster">
              {#each Object.entries(labels) as [role, label]}
                <label class="check"><input type="checkbox" bind:group={roles} value={role} />{label}</label>
              {/each}
            </div>
          </fieldset>
          <div class="cluster">
            <button class="btn primary" disabled={invalid || !!restricted}>Review upstream</button>
            <button class="btn" type="button" onclick={() => edit(false)}>Cancel</button>
          </div>
        </form>
      {/if}
    {:else if rows}
      {#each rows as row (row.id)}
        {@const removeNeed = need('DELETE', endpoint(row))}
        <section class="stack tight secondary" aria-label={identity(row)}>
          <div class="between">
            <div class="stack tight">
              <h3>{identity(row)}</h3>
              <p class="hint">{names[row.platform]} · {row.roles.map(role => labels[role]).join(' · ')} · {row.credential_stored ? 'Token stored' : 'No token stored'}</p>
            </div>
            <div class="cluster">
              {#if canManage(row)}
                <button class="btn small" aria-expanded={managing === row.id} disabled={busy || changing} onclick={() => managing = managing === row.id ? '' : row.id}>Manage token</button>
              {/if}
              <ConfirmButton small label="Remove upstream" confirmLabel="Confirm removal" disabled={busy || changing || !!removeNeed || row.credential_stored} onconfirm={() => save(row)} />
              <RoleNeed need={removeNeed} what="removing upstreams" />
            </div>
          </div>
          {#if row.credential_stored && !removeNeed}<p class="hint">An Admin or Owner must remove the token before you can remove this upstream.</p>{/if}
          {#if managing === row.id && canManage(row)}
            <ForgeCredential {project} upstream={row} onchange={() => changing = true} onsettled={() => changing = false}
              onstatus={stored => rows = rows.map(r => r.id === row.id ? {...r, credential_stored: stored} : r)} />
          {:else}
            <ForgeUpstreamFeed {project} upstream={row} path={endpoint(row)} />
          {/if}
        </section>
      {:else}<p class="hint">No secondary upstreams.</p>{/each}
    {/if}
  </div>
</section>

<style>
  .upstreams { overflow-wrap: anywhere; }
  .secondary, form { border-top: 1px solid var(--line-soft); padding-top: var(--gap-block); }
  .fields { display: grid; gap: var(--gap-in); grid-template-columns: repeat(auto-fit, minmax(min(100%, 13rem), 1fr)); }
</style>
