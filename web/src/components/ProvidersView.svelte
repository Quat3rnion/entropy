<script>
  // Providers in Control Center. A provider stores WHERE the controller host finds a credential (an environment variable name or
  // a file path), never the credential. There is no field here that takes a secret value.
  import {onMount} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, put, del, enc} from '../lib/api.js';
  import {redactText, shortId} from '../lib/format.js';
  import {envNameProblem, credentialPathProblem, endpointProblem, providerPayload, authRef, authInfo, providerTestVerdict} from '../lib/management.js';

  let list = $state(null), err = $state(''), auth = $state({}), tests = $state({}), editing = $state(''), shown = $state(false);
  const blank = () => ({name: '', kind: 'hosted', model: '', endpoint: '', auth: 'none', envVar: '', filePath: ''});
  let f = $state(blank());
  const uid = Math.random().toString(36).slice(2, 7);

  async function loadAuth(p) {
    auth[p.id] = {loading: true};
    try { auth[p.id] = {status: await api(`/providers/${enc(p.id)}/auth`)}; } catch (e) { auth[p.id] = {error: e.message}; }
  }
  async function load() {
    try { list = await api('/providers'); err = ''; list.forEach(loadAuth); }
    catch (e) { err = e.message; }
  }
  onMount(load);

  const problems = $derived({
    name: f.name.trim() ? '' : 'Enter a name.',
    model: f.model.trim() ? '' : 'Enter the model name.',
    endpoint: endpointProblem(f.endpoint, f.kind),
    ref: f.auth === 'env' ? envNameProblem(f.envVar) : f.auth === 'file' ? credentialPathProblem(f.filePath) : ''
  });
  const invalid = $derived(Object.values(problems).find(Boolean) ?? '');
  const missing = $derived(err && /\(404\)/.test(err));

  function edit(p) {
    editing = p.id; shown = true;
    f = {name: p.name, kind: p.kind, model: p.model, endpoint: p.endpoint ?? '', auth: p.auth?.type ?? 'none', envVar: p.auth?.var ?? '', filePath: p.auth?.path ?? ''};
  }
  function reset() { editing = ''; f = blank(); shown = false; }
  const current = $derived((list ?? []).find(p => p.id === editing));

  const save = () => submit(async () => {
    const body = providerPayload(f);
    if (editing) await put(`/providers/${enc(editing)}`, {...body, id: editing, enabled: current?.enabled ?? true});
    else await post('/providers', body);
    const was = editing; reset(); await load(); return was;
  }, was => (was ? 'Provider updated.' : 'Provider created.'), f.name.trim());
  const toggle = p => submit(async () => { await put(`/providers/${enc(p.id)}`, {...p, enabled: !p.enabled}); await load(); }, p.enabled ? 'Provider disabled.' : 'Provider enabled.', p.name);
  const remove = p => submit(async () => { await del(`/providers/${enc(p.id)}`); if (editing === p.id) reset(); delete tests[p.id]; await load(); }, 'Provider removed.', p.name);
  async function test(p) {
    tests[p.id] = {loading: true};
    try { tests[p.id] = {result: await post(`/providers/${enc(p.id)}/test`, {})}; await loadAuth(p); }
    catch (e) { tests[p.id] = {error: e.message}; }
  }
</script>

<div class="stack">
  <div class="note info" role="note">
    <b>Secrets stay on the controller host.</b> A provider holds a reference: the <i>name</i> of an environment variable or the <i>path</i> of a credential file on the controller host. This page cannot take, show or send a credential value.
    <b>Test</b> checks that the provider is enabled and that the referenced credential exists. It does not call the model, so a passing test does not prove the endpoint or the key works.
  </div>

  <section class="panel" aria-labelledby="pv-h">
    <header><h2 id="pv-h">Providers {#if list}<span class="count">{list.length}</span>{/if}</h2>
      <div class="cluster"><button class="btn small" onclick={load}>Refresh</button>
        <button class="btn small primary" aria-expanded={shown} aria-controls="pv-form" onclick={() => { if (shown && !editing) reset(); else { editing = ''; f = blank(); shown = true; } }}>{shown && !editing ? 'Close form' : 'Add provider'}</button></div></header>
    <div class="body">
      {#if err}<p class="note bad" role="alert">{missing ? 'This controller has no provider endpoint (HTTP 404). It may be older than the management endpoints. ' : 'Providers could not be read. '}{err}</p>
      {:else if !list}<p class="hint">Loading providers...</p>
      {:else if !list.length}<div class="empty left"><h3>No providers</h3><p>Add one to record which model endpoint the controller may use and where it finds the credential.</p></div>
      {:else}
        <ul class="plain stack tight" aria-label="Providers">
          {#each list as p (p.id)}
            {@const a = auth[p.id]}{@const info = a?.status ? authInfo(a.status) : null}{@const t = tests[p.id]}
            <li class="item-card" data-provider={p.id}>
              <div class="between"><b>{p.name}</b>
                <span class="badges">
                  <span class="badge plain">{p.kind}</span>
                  <span class="badge" data-tone={p.enabled ? 'ok' : 'warn'}><span class="shape" aria-hidden="true"></span>{p.enabled ? 'enabled' : 'disabled'}</span>
                  <span class="badge" data-tone={info?.tone ?? 'unknown'} data-auth><span class="shape" aria-hidden="true"></span>{a?.loading ? 'checking credential' : a?.error ? 'credential state unavailable' : (info?.label ?? 'not checked')}</span>
                </span></div>
              <dl class="kv small-kv">
                <dt>Model</dt><dd><code>{p.model}</code></dd>
                <dt>Endpoint</dt><dd>{#if p.endpoint}<code class="wrap-any">{redactText(p.endpoint)}</code>{:else}<span class="muted">none (local provider)</span>{/if}</dd>
                <dt>Credential reference</dt><dd><code class="wrap-any">{authRef(p.auth)}</code> <span class="faint">on the controller host</span></dd>
                <dt>Id</dt><dd><code class="faint">{shortId(p.id)}</code></dd>
              </dl>
              {#if a?.error}<p class="hint err">{a.error}</p>{/if}
              <div class="cluster" style="margin-top:var(--s-2)">
                <button class="btn small" disabled={ui.busy} onclick={() => edit(p)} aria-label="Edit provider {p.name}">Edit</button>
                <button class="btn small" disabled={ui.busy} onclick={() => toggle(p)} aria-label="{p.enabled ? 'Disable' : 'Enable'} provider {p.name}">{p.enabled ? 'Disable' : 'Enable'}</button>
                <button class="btn small" disabled={t?.loading} onclick={() => test(p)} aria-label="Test provider {p.name}" title="Checks enabled state and credential presence only">{t?.loading ? 'Testing...' : 'Test'}</button>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy} onconfirm={() => remove(p)} />
              </div>
              {#if t?.error}<p class="note bad" role="alert">Test failed: {t.error}</p>
              {:else if t?.result}{@const v = providerTestVerdict(t.result)}<p class="note {v.tone === 'ok' ? 'ok' : v.tone === 'bad' ? 'bad' : 'warn'}" role="status" data-test={p.id}><b>Configuration check:</b> {v.text}</p>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  {#if shown}
    <section class="panel" id="pv-form" aria-labelledby="pf-h">
      <header><h2 id="pf-h">{editing ? `Edit provider ${current?.name ?? ''}` : 'Add provider'}</h2></header>
      <form class="body form narrow" onsubmit={e => { e.preventDefault(); if (!invalid) save(); }}>
        <label class="field"><span>Name</span><input bind:value={f.name} required autocomplete="off" aria-invalid={f.name && problems.name ? 'true' : undefined}></label>
        <div class="field"><span id="pk-{uid}">Kind</span>
          <div class="seg" role="group" aria-labelledby="pk-{uid}">
            <button type="button" aria-pressed={f.kind === 'hosted'} onclick={() => (f.kind = 'hosted')}>Hosted</button>
            <button type="button" aria-pressed={f.kind === 'local'} onclick={() => (f.kind = 'local')}>Local</button></div></div>
        <label class="field"><span>Model</span><input bind:value={f.model} required autocomplete="off" spellcheck="false" placeholder="model name"></label>
        <label class="field"><span>Endpoint {f.kind === 'hosted' ? '(required)' : '(optional)'}</span>
          <input bind:value={f.endpoint} type="url" autocomplete="off" spellcheck="false" placeholder="https://host.example/v1" aria-invalid={f.endpoint && problems.endpoint ? 'true' : undefined} aria-describedby="pe-{uid}"></label>
        <p class="hint" id="pe-{uid}" class:bad-t={f.endpoint && problems.endpoint}>{(f.endpoint && problems.endpoint) || 'No user name, password or key in the address.'}</p>

        <div class="field"><span id="pa-{uid}">Credential reference</span>
          <div class="seg" role="group" aria-labelledby="pa-{uid}">
            <button type="button" aria-pressed={f.auth === 'none'} onclick={() => (f.auth = 'none')}>None</button>
            <button type="button" aria-pressed={f.auth === 'env'} onclick={() => (f.auth = 'env')}>Environment variable</button>
            <button type="button" aria-pressed={f.auth === 'file'} onclick={() => (f.auth = 'file')}>File</button></div></div>
        {#if f.auth === 'env'}
          <label class="field"><span>Environment variable NAME on the controller host</span>
            <input bind:value={f.envVar} autocomplete="off" spellcheck="false" placeholder="MY_PROVIDER_KEY" aria-invalid={f.envVar && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
        {:else if f.auth === 'file'}
          <label class="field"><span>Credential file PATH on the controller host</span>
            <input bind:value={f.filePath} autocomplete="off" spellcheck="false" placeholder="/etc/entropy/provider.key" aria-invalid={f.filePath && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
        {/if}
        {#if f.auth !== 'none'}<p class="hint" id="pr-{uid}" class:bad-t={(f.envVar || f.filePath) && problems.ref}>{((f.auth === 'env' ? f.envVar : f.filePath) && problems.ref) || 'Enter where the controller finds the secret, not the secret. The controller reports only whether it is there.'}</p>{/if}

        <div class="cluster"><button class="btn primary" disabled={ui.busy || !!invalid}>{editing ? 'Save changes' : 'Create provider'}</button>
          <button type="button" class="btn" onclick={reset}>Cancel</button></div>
        {#if invalid}<p class="hint">Not ready: {invalid}</p>{/if}
      </form>
    </section>
  {/if}
</div>
