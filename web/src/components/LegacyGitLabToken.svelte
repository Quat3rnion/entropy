<script>
  // Write-only replacement for a project's legacy GitLab token reference. The controller encrypts the
  // token and never returns it; this panel shows only presence. A removed token leaves a tombstone:
  // the project stops using a GitLab token and the host environment does not silently resume.
  import {onDestroy, onMount, tick} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {noteStatus, apiUrl} from '../lib/api.js';
  import {ui, need} from '../lib/store.svelte.js';

  // The parent keys this component by project.
  let {project, onchange, onsettled} = $props();
  const path = $derived(`/projects/${encodeURIComponent(project)}/forge/gitlab/legacy-token`);
  const uid = $props.id();
  // status: null (loading/unavailable) or {present, state, stale}. Never the secret.
  let status = $state(null), busy = $state(false), editing = $state(false), error = $state('');
  let input = $state(), hasInput = $state(false), live = true;
  // These routes are signed_in: the controller wants a session with the Admin role, also while sign-in is off.
  const gate = $derived(need('GET', path, {signedIn: true}) || need('PUT', path, {signedIn: true})
    || need('POST', `${path}/rotate`, {signedIn: true}) || need('DELETE', path, {signedIn: true}));
  const admin = $derived(!gate);

  function clear() {
    if (input) input.value = '';
    hasInput = false; editing = false;
  }
  onDestroy(() => { live = false; clear(); onsettled?.(); });
  function wipe(node) { return {destroy: () => { node.value = ''; }}; }

  function accept(row) {
    if (!row || typeof row.present !== 'boolean'
      || (row.state !== null && row.state !== 'active' && row.state !== 'removed')) {
      status = null;
      error = 'The controller did not confirm the token status. Refresh before making changes.';
      return;
    }
    error = ''; status = row;
  }
  async function read() {
    if (!admin) return;
    clear(); busy = true; status = null; error = '';
    try {
      const res = await fetch(apiUrl(path), {cache: 'no-store', redirect: 'error', credentials: 'same-origin', signal: AbortSignal.timeout(12000)});
      if (!res.ok) {
        noteStatus(path, res.status);
        error = res.status === 404 || res.status === 405
          ? 'This controller does not offer legacy token management.'
          : res.status === 400
            ? 'This project does not use the legacy GitLab token surface.'
            : 'Could not read token status. Refresh to try again.';
        return;
      }
      accept(await res.json());
    } catch {
      error = 'Could not read token status. Refresh to try again.';
    } finally { if (live) busy = false; }
  }
  onMount(() => { read(); });

  async function edit() { editing = true; await tick(); input?.focus(); }
  async function cancel() { clear(); await read(); }
  // remove -> DELETE the base path (no body); rotate -> POST /rotate; set -> PUT the base path.
  async function change(remove) {
    const stored = status?.present === true;
    const route = remove ? path : stored ? `${path}/rotate` : path;
    const method = remove ? 'DELETE' : stored ? 'POST' : 'PUT';
    if (!admin || busy || (remove ? !stored : !editing || !input?.value)) return;
    busy = true; error = '';
    try {
      // The token lives in the native password input, not a store or action receipt. Do not follow
      // redirects, retry writes, or display a reflected error body.
      const pending = fetch(apiUrl(route), {
        method, cache: 'no-store', redirect: 'error', credentials: 'same-origin',
        ...(remove ? {} : {headers: {'Content-Type': 'application/json'}, body: JSON.stringify({value: input.value})}),
        signal: AbortSignal.timeout(30000),
      });
      clear(); onchange?.();
      const res = await pending;
      if (!res.ok) { noteStatus(route, res.status); throw new Error(); }
      accept(await res.json());
    } catch {
      clear(); status = null;
      error = 'The panel could not confirm the change. Refresh token status before trying again.';
    } finally { if (live) { busy = false; onsettled?.(); } }
  }
</script>

<section class="stack tight" aria-labelledby="{uid}-title">
  <h3 id="{uid}-title">Legacy token replacement</h3>
  <p class="hint">Stored here instead of a token variable on the controller host. The controller encrypts it for this project's GitLab host and never shows it again.</p>
  {#if !admin}
    <RoleNeed need={gate} what="managing the legacy GitLab token" />
  {:else if busy}
    <p class="hint" role="status">Reading or updating token status...</p>
  {:else if error}
    <div class="note warn" role="alert">{error} <button type="button" class="btn small" onclick={read}>Refresh token status</button></div>
  {:else if status}
    {#if status.present && status.stale}
      <p class="note warn" role="status">The stored token no longer matches this project's GitLab host, so it is not used. Remove it, then add a token for the current host.</p>
      <ConfirmButton small label="Remove token" confirmLabel="Confirm removal" onconfirm={() => change(true)} />
    {:else if status.present}
      <p role="status">Token stored.</p>
      {#if editing}
        <label class="field"><span>Replacement token</span>
          <input bind:this={input} use:wipe type="password" autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => hasInput = !!e.currentTarget.value} />
        </label>
        <div class="cluster">
          <button type="button" class="btn primary" disabled={!hasInput} onclick={() => change(false)}>Rotate token</button>
          <button type="button" class="btn" onclick={cancel}>Cancel</button>
        </div>
      {:else}
        <div class="cluster">
          <button type="button" class="btn small" onclick={edit}>Rotate token</button>
          <ConfirmButton small label="Remove token" confirmLabel="Confirm removal" onconfirm={() => change(true)} />
        </div>
      {/if}
    {:else}
      {#if status.state === 'removed'}
        <p class="note" role="status">Token removed. This project stops using a GitLab token; the host environment does not resume on its own.</p>
      {:else}
        <p role="status">No token stored. The project keeps using the host token variable or host sign-in.</p>
      {/if}
      {#if editing}
        <label class="field"><span>New token</span>
          <input bind:this={input} use:wipe type="password" autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => hasInput = !!e.currentTarget.value} />
        </label>
        <div class="cluster">
          <button type="button" class="btn primary" disabled={!hasInput} onclick={() => change(false)}>Save token</button>
          <button type="button" class="btn" onclick={cancel}>Cancel</button>
        </div>
      {:else}
        <button type="button" class="btn small" onclick={edit}>Add token</button>
      {/if}
    {/if}
  {/if}
</section>