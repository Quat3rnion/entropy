<script>
  import {onDestroy, onMount, tick} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {api, enc, noteStatus} from '../lib/api.js';
  import {connectedName, sameRepository} from '../lib/forge.js';
  import {ui, need} from '../lib/store.svelte.js';

  // The parent keys this component by principal, project and exact repository.
  let {project, source, onchange} = $props();
  const path = $derived(`/projects/${enc(project)}/forge/connected/credential`);
  const uid = $props.id();
  let stored = $state(null), busy = $state(false), editing = $state(false), error = $state('');
  let input = $state(), hasInput = $state(false), live = true;
  const current = (p, key, principal) => live && p === ui.project && p === project && key === source.repository_key
    && ui.auth.required && principal && principal === ui.auth.principal?.id && ['admin', 'owner'].includes(ui.auth.principal?.role);
  function clear() {
    if (input) input.value = '';
    hasInput = false; editing = false;
  }
  onDestroy(() => { live = false; clear(); });
  function accept(status, key) {
    if (!sameRepository(status, key) || typeof status.stored !== 'boolean') {
      stored = null; error = 'The controller did not confirm the token status for this repository. Refresh the status before making changes.';
      return;
    }
    stored = status.stored;
  }
  async function read() {
    const p = project, key = source.repository_key, principal = ui.auth.principal?.id;
    if (!current(p, key, principal) || need('GET', path, {signedIn: true})) return;
    clear(); busy = true; stored = null; error = '';
    try {
      const r = await api(path, {cache: 'no-store', redirect: 'error'});
      if (current(p, key, principal)) accept(r, key);
    } catch (e) {
      if (current(p, key, principal)) error = e.status === 404 ? 'Token management is unavailable on this controller.' : 'Could not read token status. Refresh to try again.';
    } finally { if (current(p, key, principal)) busy = false; }
  }
  onMount(() => { read(); });
  async function edit() {
    editing = true; await tick(); input?.focus();
  }
  async function change(remove) {
    const p = project, key = source.repository_key, principal = ui.auth.principal?.id, route = remove ? `${path}/remove` : path;
    const method = remove ? 'POST' : 'PUT';
    if (!current(p, key, principal) || need(method, route, {signedIn: true}) || busy || stored === null || (remove ? !stored : !editing || !input?.value)) return;
    busy = true; error = '';
    try {
      // The token lives in the native password input, not a Svelte store or action receipt.
      // Do not follow redirects, retry writes, or display a reflected error body.
      const pending = fetch('/api' + route, {
        method, cache: 'no-store', redirect: 'error', credentials: 'same-origin',
        headers: {'Content-Type': 'application/json'}, signal: AbortSignal.timeout(30000),
        body: JSON.stringify(remove ? {repository_key: key} : {repository_key: key, token: input.value}),
      });
      clear(); onchange();
      const res = await pending;
      if (!current(p, key, principal)) return;
      if (!res.ok) { noteStatus(route, res.status); throw new Error(); }
      const r = await res.json();
      if (current(p, key, principal)) accept(r, key);
    } catch {
      if (current(p, key, principal)) { clear(); stored = null; error = 'The panel could not confirm the change. Refresh token status before trying again.'; }
    } finally { if (current(p, key, principal)) busy = false; }
  }
</script>

<section class="stack tight" aria-labelledby="{uid}-title">
  <h3 id="{uid}-title">Instance token</h3>
  <p class="hint">The controller encrypts this token. All projects using {connectedName(source.forge)} at <strong>{source.instance}</strong> share it.</p>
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
