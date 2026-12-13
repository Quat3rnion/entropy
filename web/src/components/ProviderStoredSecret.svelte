<script>
  // Write-only replacement for a provider's environment-variable or file credential reference. The
  // controller encrypts the value and never returns it; this panel shows only presence. A removed
  // value leaves a tombstone: the provider stops resolving a credential and the host reference does
  // not silently resume. Inline and OAuth providers keep their own credential and are not shown here.
  import {onDestroy, onMount, tick} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {noteStatus, apiUrl} from '../lib/api.js';
  import {need} from '../lib/store.svelte.js';

  // The parent keys this component by provider. Only env/file references use it.
  let {provider, onchange, onsettled} = $props();
  const path = $derived(`/providers/${encodeURIComponent(provider.id)}/secret`);
  const uid = $props.id();
  // status: null (loading/unavailable) or {present, state, stale}. Never the secret.
  let status = $state(null), busy = $state(false), editing = $state(false), error = $state('');
  let input = $state(), hasInput = $state(false), live = true;
  const writeNeed = $derived(need('PUT', path) || need('POST', `${path}/rotate`) || need('DELETE', path));
  const admin = $derived(!writeNeed);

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
      error = 'The controller did not confirm the credential status. Refresh before making changes.';
      return;
    }
    error = ''; status = row;
  }
  async function read() {
    clear(); busy = true; status = null; error = '';
    try {
      const res = await fetch(apiUrl(path), {cache: 'no-store', redirect: 'error', credentials: 'same-origin', signal: AbortSignal.timeout(12000)});
      if (!res.ok) {
        noteStatus(path, res.status);
        error = res.status === 404 || res.status === 405
          ? 'This controller does not offer stored credential management.'
          : 'Could not read credential status. Refresh to try again.';
        return;
      }
      accept(await res.json());
    } catch {
      error = 'Could not read credential status. Refresh to try again.';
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
      // The value lives in the native password input, not a store or action receipt. Do not follow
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
      error = 'The panel could not confirm the change. Refresh credential status before trying again.';
    } finally { if (live) { busy = false; onsettled?.(); } }
  }
</script>

<section class="stack tight" aria-labelledby="{uid}-title">
  <h3 id="{uid}-title">Stored credential</h3>
  {#if !admin}
    <RoleNeed need={writeNeed} what="managing this provider's stored credential" />
  {:else if busy}
    <p class="hint" role="status">Reading or updating credential status...</p>
  {:else if error}
    <div class="note warn" role="alert">{error} <button type="button" class="btn small" onclick={read}>Refresh credential status</button></div>
  {:else if status}
    {#if status.present && status.stale}
      <p class="note warn" role="status">The stored credential no longer matches this provider's reference, so it is not used. Remove it, then store a new one for the current reference.</p>
      <ConfirmButton small label="Remove credential" confirmLabel="Confirm removal" onconfirm={() => change(true)} />
    {:else if status.present}
      <p role="status">Stored credential present. It is used instead of the host reference.</p>
      {#if editing}
        <label class="field"><span>Replacement value</span>
          <input bind:this={input} use:wipe type="password" autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => hasInput = !!e.currentTarget.value} />
        </label>
        <div class="cluster">
          <button type="button" class="btn primary" disabled={!hasInput} onclick={() => change(false)}>Rotate credential</button>
          <button type="button" class="btn" onclick={cancel}>Cancel</button>
        </div>
      {:else}
        <div class="cluster">
          <button type="button" class="btn small" onclick={edit}>Rotate credential</button>
          <ConfirmButton small label="Remove credential" confirmLabel="Confirm removal" onconfirm={() => change(true)} />
        </div>
      {/if}
    {:else}
      {#if status.state === 'removed'}
        <p class="note" role="status">Stored credential removed. This provider stops resolving a credential; the host reference does not resume on its own.</p>
      {:else}
        <p role="status">No stored credential. The provider keeps using its host reference.</p>
      {/if}
      {#if editing}
        <label class="field"><span>New value</span>
          <input bind:this={input} use:wipe type="password" autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => hasInput = !!e.currentTarget.value} />
        </label>
        <div class="cluster">
          <button type="button" class="btn primary" disabled={!hasInput} onclick={() => change(false)}>Save credential</button>
          <button type="button" class="btn" onclick={cancel}>Cancel</button>
        </div>
      {:else}
        <button type="button" class="btn small" onclick={edit}>Store credential</button>
      {/if}
    {/if}
  {/if}
</section>