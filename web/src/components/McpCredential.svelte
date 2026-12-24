<script>
  // Credential binding for one trusted MCP server (t_1b3d0413): routes GET /api/mcp/:id/secret (Viewer),
  // PUT /api/mcp/:id/secret {header, value} (Admin), POST /api/mcp/:id/secret/rotate {value} (Admin),
  // DELETE /api/mcp/:id/secret (Admin). Mirrors MessagingCredentials: presence only — the controller never
  // returns the stored value, and nothing here puts it in a store, a log, a URL or browser storage. The value
  // goes into a password box, is wiped before the request is answered, and the box is wiped when this component
  // or the form goes away. Bindings are HTTP-only: a stdio record gets an explanation and nothing else.
  // Honest states: none (host-env legacy), active, stale (retarget or lost approval: remove, then set),
  // removed (tombstone: delivery stops, no host-env fallback). Role checks use the controller's own route
  // hints, like every other row action; the controller still decides every request.
  import {onDestroy, tick} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {noteStatus, apiUrl} from '../lib/api.js';
  import {ui, need, projectLabel} from '../lib/store.svelte.js';
  import {redactText, relTime, clock, shortId} from '../lib/format.js';
  import {mcpView} from '../lib/catalog.js';
  import {normalizeStatus, headerProblem, valueProblem, scopeLabel, mcpSecretPath, mcpSecretRotatePath} from '../lib/mcpSecrets.js';

  // Only fixed controller messages can be shown for a credential write. An unknown message could contain its value.
  const writeReasons = new Set([
    'The header name must be non-empty and at most 256 bytes',
    'The header name must be one RFC 7230 token without spaces or separators',
    'secret must be nonempty, at most 32768 bytes, and contain no NUL',
    'this MCP server already has a credential binding; rotate it instead',
    'this MCP server has no credential binding; set one first',
    'this MCP server has no credential binding',
    'this MCP credential binding was removed; set a new binding instead',
    'this MCP server no longer matches the stored binding; remove it and set a new binding under the new identity',
    'this MCP credential binding is already removed',
    'this MCP record declares no http(s) endpoint; bindings are for remote HTTP servers',
    'this MCP server is not trusted yet; review it and trust it before storing a credential',
    'the admin role is required', 'sign in required',
  ]);
  let {rec} = $props();
  const uid = 'mcb-' + Math.random().toString(36).slice(2, 7);
  const mv = $derived(mcpView(rec));
  const http = $derived(mv.transport?.kind === 'url');
  // The id segment is a template match, so any id gives the same role answer (same idiom as the connect route).
  const setNeed = $derived(need('PUT', '/mcp/id/secret'));
  const rotateNeed = $derived(need('POST', '/mcp/id/secret/rotate'));
  const removeNeed = $derived(need('DELETE', '/mcp/id/secret'));
  const path = $derived(mcpSecretPath(rec.id));
  const rotatePath = $derived(mcpSecretRotatePath(rec.id));
  let status = $state(null), loadErr = $state(''), unsupported = $state(false);
  let mode = $state(''), header = $state(''), filled = $state(false), formErr = $state('');
  let valueInput = $state(), retryRef = $state(), live = true;
  let busy = $state(false), err = $state('');

  function clear() {
    if (valueInput) valueInput.value = '';
    header = ''; filled = false; formErr = ''; mode = '';
  }
  onDestroy(() => { live = false; clear(); });
  // A detached password box must never keep the secret, even when the form unmounts mid-flight.
  function wipe(node) { return {destroy: () => { node.value = ''; }}; }
  // Read the status fresh each time the disclosure opens; wipe the boxes when it closes.
  function disclosure(node) {
    const handler = () => { if (node.open && http) load(); else if (!node.open) clear(); };
    node.addEventListener('toggle', handler);
    return {destroy: () => node.removeEventListener('toggle', handler)};
  }
  async function load() {
    loadErr = ''; unsupported = false; status = null; err = ''; clear();
    try {
      const res = await fetch(apiUrl(path), {cache: 'no-store', credentials: 'same-origin', signal: AbortSignal.timeout(15000)});
      if (!res.ok) {
        noteStatus(path, res.status);
        if (res.status === 404 || res.status === 405) { if (live) unsupported = true; return; }
        const out = await res.json().catch(() => ({}));
        throw new Error(redactText(String(out.error ?? '')) || `The binding status could not be read (HTTP ${res.status}).`);
      }
      const r = normalizeStatus(await res.json());
      if (!r.ok) throw new Error('The controller did not send a valid binding status.');
      if (live) status = r.view;
    } catch (e) {
      if (!live) return;
      status = null;
      loadErr = e?.name === 'TimeoutError' ? 'The controller did not answer within 15 seconds.'
        : e?.name === 'TypeError' ? 'The controller could not be reached.'
        : String(e?.message ?? '') || 'The binding status could not be read.';
    }
  }
  async function reload() {
    if (busy) return;
    busy = true;
    const draft = {mode, header};
    await load();
    if (live && draft.mode === 'set' && ['none', 'removed'].includes(status?.kind)) { mode = draft.mode; header = draft.header; }
    if (!live) return;
    busy = false;
    // Keep the keyboard user on a control: the refresh button is gone once the error is.
    await tick();
    (mode === 'set' ? valueInput : document.getElementById(`${uid}-${status?.kind === 'active' ? 'rotate' : 'set'}`) ?? retryRef)?.focus();
  }
  // One write path for set, rotate and remove. The value is copied into `body` and wiped from the box
  // before the answer arrives; `expect` is the state the controller must confirm, or this is an error.
  async function send(method, url, body, expect) {
    if (!live || busy || ui.busy || err || need(method, url)) return;
    busy = true;
    try {
      const payload = body ? JSON.stringify(body) : undefined;
      if (valueInput) valueInput.value = '';
      filled = false;
      const pending = fetch(apiUrl(url), {
        method, cache: 'no-store', redirect: 'error', credentials: 'same-origin',
        signal: AbortSignal.timeout(30000),
        ...(payload ? {headers: {'Content-Type': 'application/json'}, body: payload} : {}),
      });
      const res = await pending;
      if (!live) return;
      if (!res.ok) {
        noteStatus(url, res.status);
        if (res.status === 404 || res.status === 405) { unsupported = true; status = null; return; }
        if (res.status === 413) { err = 'The request is too large for the controller (128 KiB per request).'; return; }
        const out = await res.json().catch(() => ({}));
        // A proxy gave up on the controller, so the change can be complete.
        if ([502, 504, 524].includes(res.status) && !out.error) throw new Error();
        err = writeReasons.has(out.error) ? out.error : `The controller refused the change (HTTP ${res.status}).`;
        return;
      }
      const r = normalizeStatus(await res.json().catch(() => null));
      if (!r.ok) { err = 'The controller did not confirm the change. Refresh the binding status before trying again.'; return; }
      clear(); status = r.view;
      if (r.view.kind !== expect) err = 'The controller did not confirm the change. Refresh the binding status before trying again.';
    } catch (e) {
      if (live) err = e?.name === 'TimeoutError' ? 'The controller did not answer within 30 seconds, so the result is not known. Refresh the binding status before trying again.'
        : e?.name === 'AbortError' ? ''
        : 'The change could not be confirmed. Refresh the binding status before trying again.';
    } finally { if (live) busy = false; }
  }
  async function openSet() {
    err = ''; clear(); mode = 'set';
    await tick(); if (live) document.getElementById(`${uid}-header`)?.focus();
  }
  async function openRotate() {
    err = ''; clear(); mode = 'rotate';
    await tick(); if (live) valueInput?.focus();
  }
  async function doSet() {
    if (setNeed || busy || ui.busy || err) return;
    const hp = headerProblem(header.trim()), vp = valueProblem(valueInput?.value ?? '');
    if (hp || vp) { formErr = hp || vp; return; }
    formErr = '';
    const body = {header: header.trim(), value: valueInput.value};
    await send('PUT', path, body, 'active');
  }
  async function doRotate() {
    if (rotateNeed || busy || ui.busy || err) return;
    if (valueProblem(valueInput?.value ?? '')) { formErr = valueProblem(valueInput?.value ?? ''); return; }
    formErr = '';
    const body = {value: valueInput.value};
    await send('POST', rotatePath, body, 'active');
  }
  const doRemove = () => send('DELETE', path, null, 'removed');
</script>

<details class="disclosure" use:disclosure data-cred>
  <summary>Credential binding</summary>
  <div class="dbody" data-cred-body>
    {#if !http}
      <p class="hint xs" data-cred-stdio>Credential bindings are HTTP-only: a binding stores one request header and its encrypted value for a remote HTTP server.
        {#if mv.transport?.kind === 'command'}This server runs as a process on the controller host (stdio), so it has no binding; the values it needs come from the controller's own environment.{:else}This record declares no transport, so it has no binding.{/if}</p>
    {:else if loadErr}
      <div class="note bad" role="alert" data-cred-load-error>The binding status could not be read: {loadErr}
        <button type="button" class="btn small" bind:this={retryRef} onclick={reload}>Refresh binding status</button>
      </div>
    {:else if unsupported}
      <p class="note warn slim" data-cred-unsupported>This controller does not support credential bindings: the status route is not there (HTTP 404).</p>
    {:else if !status}
      <p class="hint" role="status" data-cred-loading>Loading binding status.</p>
    {:else if status.kind === 'none'}
      <div class="stack tight" data-cred-state="none">
        <p class="hint">No binding stored. Until one exists, the controller keeps its legacy behaviour: values for the declared environment variable names are read from the controller host's own environment.</p>
        <p class="hint xs">A binding stores one request header and its encrypted value with the controller. Delivery then sends exactly that header to the approved endpoint, and the value is never returned, logged or kept in this browser. Setting a binding does not connect, enable or start anything.</p>
        {#if mode === 'set'}
          <form class="form" aria-label="Set credential binding for {rec.name}" onsubmit={e => { e.preventDefault(); doSet(); }} data-cred-set-form>
            <label class="field"><span>Header name</span>
              <input bind:value={header} id="{uid}-header" autocomplete="off" autocapitalize="off" spellcheck="false" disabled={busy || !!setNeed} aria-describedby={`${uid}-header-hint${err ? ` ${uid}-write-error` : ''}${formErr ? ` ${uid}-form-error` : ''}`}>
            </label>
            <p class="hint xs" id="{uid}-header-hint" data-cred-header-hint>One HTTP header name, no spaces: the exact header the controller will send, for example <code>Authorization</code> or <code>X-API-Key</code>. {header.trim() ? (headerProblem(header.trim()) || 'Valid name.') : ''}</p>
            <label class="field"><span>Secret value</span>
              <input type="password" disabled={busy || !!(mode === 'set' ? setNeed : rotateNeed)} aria-describedby={err ? `${uid}-write-error` : formErr ? `${uid}-form-error` : undefined} use:wipe bind:this={valueInput} autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => filled = !!e.currentTarget.value}>
            </label>
            <p class="hint xs">Stored encrypted on the controller. Never shown again, logged or kept in this browser.</p>
            {#if formErr}<p class="hint xs" role="alert" id="{uid}-form-error" data-cred-form-problem>{formErr}</p>{/if}
            <div class="cluster">
              <button type="submit" class="btn primary small" disabled={busy || ui.busy || !!err || !!setNeed || !header.trim() || !filled}>Store binding</button>
              <button type="button" class="btn small" onclick={() => { clear(); document.getElementById(`${uid}-set`)?.focus(); }}>Cancel</button>
              <RoleNeed need={setNeed} what="setting a credential binding" />
            </div>
          </form>
        {:else}
          <div class="cluster">
            <button type="button" class="btn small primary" id="{uid}-set" disabled={busy || ui.busy || !!err || !!setNeed} onclick={openSet}>Set credential binding</button>
            <RoleNeed need={setNeed} what="setting a credential binding" />
          </div>
        {/if}
      </div>
    {:else if status.kind === 'active'}
      <div class="stack tight" data-cred-state="active">
        <p class="hint" role="status" data-cred-active><b>Binding active.</b> The controller sends the header <code data-cred-header>{status.header}</code> with the stored value to <code class="wrap-any" data-cred-endpoint>{status.endpoint}</code>. The value is stored encrypted on the controller and is never returned by it.</p>
        <p class="hint xs">Scope: {scopeLabel(status.scope, projectLabel, shortId)}. Set <time datetime={status.created_at} title={clock(status.created_at)}>{relTime(status.created_at, ui.now)}</time>, updated <time datetime={status.updated_at} title={clock(status.updated_at)}>{relTime(status.updated_at, ui.now)}</time>.</p>
        {#if mode === 'rotate'}
          <form class="form" aria-label="Rotate credential value for {rec.name}" onsubmit={e => { e.preventDefault(); doRotate(); }} data-cred-rotate-form>
            <label class="field"><span>New secret value</span>
              <input type="password" disabled={busy || !!(mode === 'set' ? setNeed : rotateNeed)} aria-describedby={err ? `${uid}-write-error` : formErr ? `${uid}-form-error` : undefined} use:wipe bind:this={valueInput} autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => filled = !!e.currentTarget.value}>
            </label>
            <p class="hint xs">Rotation keeps the approved header and endpoint. The new value is stored encrypted and is never shown again.</p>
            {#if formErr}<p class="hint xs" role="alert" id="{uid}-form-error" data-cred-form-problem>{formErr}</p>{/if}
            <div class="cluster">
              <button type="submit" class="btn primary small" disabled={busy || ui.busy || !!err || !!rotateNeed || !filled}>Store new value</button>
              <button type="button" class="btn small" onclick={() => { clear(); document.getElementById(`${uid}-rotate`)?.focus(); }}>Cancel</button>
              <RoleNeed need={rotateNeed} what="rotating the credential value" />
            </div>
          </form>
        {:else}
          <div class="cluster">
            <button type="button" class="btn small" id="{uid}-rotate" disabled={busy || ui.busy || !!err || !!rotateNeed} onclick={openRotate}>Rotate value</button>
            <ConfirmButton small label="Remove binding" confirmLabel="Confirm remove binding" disabled={busy || ui.busy || !!err || !!removeNeed} onconfirm={doRemove} />
            {#if rotateNeed && rotateNeed !== removeNeed}<RoleNeed need={rotateNeed} what="rotating the credential value" />{/if}
            <RoleNeed need={removeNeed} what={rotateNeed === removeNeed ? "rotating or removing the binding" : "removing the credential binding"} />
          </div>
        {/if}
      </div>
    {:else if status.kind === 'stale'}
      <div class="stack tight" data-cred-state="stale">
        <p class="note warn" role="status" data-cred-stale>This binding no longer matches the server record: its endpoint, scope or approval changed. Delivery of it fails closed — connecting and tool calls stop.</p>
        <p class="hint">Remove the binding, then set a new one under the new identity. Replacing or rotating is refused while the binding is stale.</p>
        <div class="cluster">
          <ConfirmButton small label="Remove binding" confirmLabel="Confirm remove binding" disabled={busy || ui.busy || !!err || !!removeNeed} onconfirm={doRemove} />
          <RoleNeed need={removeNeed} what="removing the credential binding" />
        </div>
      </div>
    {:else}
      <div class="stack tight" data-cred-state="removed">
        <p class="note warn" role="status" data-cred-removed>Removed. Delivery to this server has stopped: the controller does not fall back to host environment values, and connecting or calling tools fails until a new binding is set.</p>
        {#if mode === 'set'}
          <form class="form" aria-label="Set credential binding for {rec.name}" onsubmit={e => { e.preventDefault(); doSet(); }} data-cred-set-form>
            <label class="field"><span>Header name</span>
              <input bind:value={header} id="{uid}-header" autocomplete="off" autocapitalize="off" spellcheck="false" disabled={busy || !!setNeed} aria-describedby={`${uid}-header-hint${err ? ` ${uid}-write-error` : ''}${formErr ? ` ${uid}-form-error` : ''}`}>
            </label>
            <p class="hint xs" id="{uid}-header-hint" data-cred-header-hint>One HTTP header name, no spaces: the exact header the controller will send, for example <code>Authorization</code> or <code>X-API-Key</code>. {header.trim() ? (headerProblem(header.trim()) || 'Valid name.') : ''}</p>
            <label class="field"><span>Secret value</span>
              <input type="password" disabled={busy || !!(mode === 'set' ? setNeed : rotateNeed)} aria-describedby={err ? `${uid}-write-error` : formErr ? `${uid}-form-error` : undefined} use:wipe bind:this={valueInput} autocomplete="off" autocapitalize="off" spellcheck="false" oninput={e => filled = !!e.currentTarget.value}>
            </label>
            <p class="hint xs">This is an explicit re-approval: the new binding replaces the tombstone. Stored encrypted, never shown again, logged or kept in this browser.</p>
            {#if formErr}<p class="hint xs" role="alert" id="{uid}-form-error" data-cred-form-problem>{formErr}</p>{/if}
            <div class="cluster">
              <button type="submit" class="btn primary small" disabled={busy || ui.busy || !!err || !!setNeed || !header.trim() || !filled}>Store binding</button>
              <button type="button" class="btn small" onclick={() => { clear(); document.getElementById(`${uid}-set`)?.focus(); }}>Cancel</button>
              <RoleNeed need={setNeed} what="setting a credential binding" />
            </div>
          </form>
        {:else}
          <div class="cluster">
            <button type="button" class="btn small primary" id="{uid}-set" disabled={busy || ui.busy || !!err || !!setNeed} onclick={openSet}>Set a new binding</button>
            <RoleNeed need={setNeed} what="setting a credential binding" />
          </div>
        {/if}
      </div>
    {/if}
    {#if busy}<p class="hint" role="status" data-cred-busy>Updating the binding.</p>{/if}
    {#if err}
      <div class="note warn" role="alert" id="{uid}-write-error" data-cred-error>{err}
        <button type="button" class="btn small" bind:this={retryRef} disabled={busy} onclick={reload}>Refresh binding status</button>
      </div>
    {/if}
  </div>
</details>