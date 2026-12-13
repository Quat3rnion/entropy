<script>
  import {onDestroy, onMount, tick} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {enc, noteStatus, apiUrl} from '../lib/api.js';
  import {connectedName, sameRepository, credentialOrigin} from '../lib/forge.js';
  import {ui, need} from '../lib/store.svelte.js';

  // The parent keys this component by principal and project (also the repository for a connected forge).
  let {project, source = null, upstream = null, github = false, onchange, onsettled, onstatus} = $props();
  const path = $derived(`/projects/${enc(project)}/forge/${upstream ? `upstreams/${enc(upstream.id)}` : source ? 'connected' : github ? 'github' : 'gitlab'}/credential`);
  const uid = $props.id();
  let stored = $state(null), busy = $state(false), editing = $state(false), error = $state('');
  let input = $state(), hasInput = $state(false), live = true;
  let origin = $state('');
  const binding = $derived(upstream?.repository_key ?? source?.repository_key ?? origin);
  const current = (p, key, principal) => live && p === ui.project && p === project && key === binding
    && (!source || ui.auth.required) && principal && principal === ui.auth.principal?.id && ['admin', 'owner'].includes(ui.auth.principal?.role);
  function clear() {
    if (input) input.value = '';
    hasInput = false; editing = false;
  }
  onDestroy(() => { live = false; clear(); onsettled?.(); });
  function accept(status, key) {
    if (upstream) {
      if (status?.id !== upstream.id || status.repository_key !== key || typeof status.credential_stored !== 'boolean') {
        stored = null; error = 'The controller did not confirm the token status for this upstream.';
        return;
      }
      stored = status.credential_stored;
      onstatus(stored);
      return;
    }
    if ((source ? !sameRepository(status, key) : !credentialOrigin(status?.origin) || (github && status.origin !== 'https://github.com') || (key && key !== status.origin)) || typeof status?.stored !== 'boolean') {
      stored = null; error = 'The controller did not confirm the token status for this project. Refresh the status before making changes.';
      return;
    }
    if (!source) origin = status.origin;
    stored = status.stored;
  }
  async function read() {
    if (!source) origin = '';
    const p = project, key = binding, principal = ui.auth.principal?.id;
    if (!current(p, key, principal) || need('GET', path, {signedIn: true})) return;
    clear(); busy = true; stored = null; error = '';
    try {
      const res = await fetch(apiUrl(path), {cache: 'no-store', redirect: 'error', credentials: 'same-origin', signal: AbortSignal.timeout(12000)});
      if (!current(p, key, principal)) return;
      if (!res.ok) {
        noteStatus(path, res.status);
        error = res.status === 404 ? 'Token management is unavailable on this controller.' : 'Could not read token status. Refresh to try again.';
        return;
      }
      const status = await res.json();
      if (current(p, key, principal)) accept(status, key);
    } catch {
      if (current(p, key, principal)) error = 'Could not read token status. Refresh to try again.';
    } finally { if (live) busy = false; }
  }
  onMount(() => { read(); });
  async function edit() {
    editing = true; await tick(); input?.focus();
  }
  async function change(remove) {
    const p = project, key = binding, principal = ui.auth.principal?.id, route = remove ? `${path}/remove` : path;
    const method = remove ? 'POST' : 'PUT';
    if (!current(p, key, principal) || need(method, route, {signedIn: true}) || busy || stored === null || (remove ? !stored : !editing || !input?.value)) return;
    busy = true; error = '';
    try {
      // The token lives in the native password input, not a Svelte store or action receipt.
      // Do not follow redirects, retry writes, or display a reflected error body.
      const pending = fetch(apiUrl(route), {
        method, cache: 'no-store', redirect: 'error', credentials: 'same-origin',
        headers: {'Content-Type': 'application/json'}, signal: AbortSignal.timeout(30000),
        body: JSON.stringify({[source || upstream ? 'repository_key' : 'origin']: key, ...(!remove && {token: input.value})}),
      });
      clear(); onchange();
      const res = await pending;
      if (!current(p, key, principal)) return;
      if (!res.ok) { noteStatus(route, res.status); throw new Error(); }
      const r = await res.json();
      if (current(p, key, principal)) accept(r, key);
    } catch {
      if (current(p, key, principal)) { clear(); stored = null; error = 'The panel could not confirm the change. Refresh token status before trying again.'; }
    } finally { if (current(p, key, principal)) { busy = false; onsettled?.(); } }
  }
</script>

<section class="stack tight" aria-labelledby="{uid}-title">
  <h3 id="{uid}-title">{upstream ? 'Upstream token' : source ? 'Instance token' : 'Personal access token'}</h3>
  {#if upstream}<p class="hint">This token applies only to this project and upstream. Verify the host and repository before saving.</p>
  {:else if source}<p class="hint">The controller encrypts this token. All projects using {connectedName(source.forge)} at <strong>{source.instance}</strong> share it.</p>
  {:else if github}<p class="hint">The controller stores this token for this Entropy project at <strong>https://github.com</strong>. Saving does not contact GitHub.</p>
  {:else}<p class="hint">Use a GitLab token with the <code>api</code> scope. The controller stores it for this Entropy project{#if origin} at <strong>{origin}</strong>{/if}. Saving does not contact GitLab. Select <b>Test connection</b> to check the account.</p>{/if}
  {#if busy}<p class="hint" role="status">Reading or updating token status...</p>
  {:else if error}<div class="note warn" role="alert">{error} <button type="button" class="btn small" onclick={read}>Refresh token status</button></div>
  {:else if stored !== null}
    <p role="status">{stored ? 'Token stored.' : 'No token stored.'}</p>
    {#if editing}
      <label class="field"><span>New access token</span>
        <input bind:this={input} type="password" autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => hasInput = !!e.currentTarget.value} />
      </label>
      <div class="cluster"><button type="button" class="btn primary" disabled={!hasInput} onclick={() => change(false)}>{stored ? 'Save replacement' : 'Save token'}</button>
        <button type="button" class="btn" onclick={clear}>Cancel</button></div>
    {:else}
      <div class="cluster"><button type="button" class="btn small" onclick={edit}>{stored ? 'Replace token' : 'Add token'}</button>
        {#if stored}<ConfirmButton small label="Remove token" confirmLabel="Confirm removal" onconfirm={() => change(true)} />{/if}
      </div>
    {/if}
  {/if}
</section>

<style>
  strong { overflow-wrap: anywhere; }
</style>
