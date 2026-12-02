<script>
  // Providers in Control Center. A key typed here is sent once to the controller, which encrypts it (AES-256-GCM) and never returns it; this page
  // then shows only that a credential is present. An environment variable NAME or a credential file PATH can be stored instead.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Combo from './Combo.svelte';
  import ProviderCapabilities from './ProviderCapabilities.svelte';
  import AntigravitySignIn from './AntigravitySignIn.svelte';
  import ProviderConcurrency from './ProviderConcurrency.svelte';
  import QueuedWork from './QueuedWork.svelte';
  import {hasCapabilities, discoveredModels, markersLost, markedKeys, capabilityPayload} from '../lib/capabilities.js';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('POST', '/providers'));
  import {api, post, put, del, enc} from '../lib/api.js';
  import {redactText, shortId} from '../lib/format.js';
  import {presetProtocol, protocolLabel, protocolOf, PROTOCOLS} from '../lib/routing.js';
  import {envNameProblem, credentialPathProblem, endpointProblem, keyProblem, providerPayload, keepAuth, authRef, authInfo, providerTestVerdict, testOutcome, modelList, presetOptions, presetDefaults, presetFlow, presetIsOAuth} from '../lib/management.js';

  let list = $state(null), err = $state(''), auth = $state({}), tests = $state({}), refreshes = $state({}), manualModel = $state(false), editing = $state(''), shown = $state(false);
  let presets = $state(null), presetErr = $state(''), presetId = $state(''), oauth = $state(null), oauthErr = $state(''), oauthOpen = $state(false);
  const blank = () => ({name: '', kind: 'hosted', protocol: 'openai', model: '', endpoint: '', auth: 'inline', apiKey: '', envVar: '', filePath: ''});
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
  // Concurrency caps: one GET for every card. Only providers with a stored cap are listed; the rest have no limit.
  let caps = $state(null), capsErr = $state(''), capsLoading = $state(false);
  async function loadCaps() {
    capsLoading = true;
    try { caps = await api('/concurrency'); capsErr = ''; } catch (e) { capsErr = e.message; } finally { capsLoading = false; }
  }
  async function loadPresets() {
    if (presets || presetErr) return;
    try { presets = await api('/providers/presets'); } catch (e) { presetErr = e.message; }
  }
  async function loadOauth() {
    if (oauth) return;
    try { oauth = await api('/providers/presets/oauth'); oauthErr = ''; } catch (e) { oauthErr = e.message; }
  }
  onMount(() => { load(); loadCaps(); });
  $effect(() => { if (shown) loadPresets(); });
  $effect(() => { if (oauthOpen) loadOauth(); });

  const current = $derived((list ?? []).find(p => p.id === editing));
  const preset = $derived((presets ?? []).find(p => p.id === presetId));
  const problems = $derived({
    name: f.name.trim() ? '' : 'Enter a name.',
    model: f.model.trim() ? '' : 'Enter the model name.',
    endpoint: endpointProblem(f.endpoint, f.kind),
    ref: f.auth === 'inline' ? keyProblem(f.apiKey) : f.auth === 'env' ? envNameProblem(f.envVar) : f.auth === 'file' ? credentialPathProblem(f.filePath) : ''
  });
  const invalid = $derived(Object.values(problems).find(Boolean) ?? '');
  const missing = $derived(err && /\(404\)/.test(err));
  const stored = $derived(current?.auth?.type === 'inline' || current?.auth?.type === 'antigravity');
  const google = $derived(current?.auth?.type === 'antigravity');
  // A Gemini provider (made by the Google sign-in) keeps its protocol on edit; the create form offers only the two protocols POST accepts.
  const protocols = $derived(f.protocol === 'gemini' ? [...PROTOCOLS, 'gemini'] : PROTOCOLS);

  function choose(id) {
    presetId = id; const p = (presets ?? []).find(x => x.id === id); if (!p) return;
    const d = presetDefaults(p, f); f.name = d.name; f.kind = d.kind; f.endpoint = d.endpoint; f.auth = d.auth; f.protocol = presetProtocol(p);
  }
  function edit(p) {
    editing = p.id; shown = true; presetId = '';
    manualModel = false;
    f = {name: p.name, kind: p.kind, protocol: protocolOf(p), model: p.model, endpoint: p.endpoint ?? '', auth: p.auth?.type === 'inline' || p.auth?.type === 'antigravity' ? 'keep' : p.auth?.type ?? 'none', apiKey: '', envVar: p.auth?.var ?? '', filePath: p.auth?.path ?? ''};
  }
  function reset() { editing = ''; f = blank(); presetId = ''; shown = false; }

  const save = () => submit(async () => {
    const body = providerPayload(f.auth === 'keep' ? {...f, auth: 'none'} : f);
    let msg = 'Provider created.';
    const found = made => ('models' in (made ?? {}) ? (modelList(made).length ? ` ${modelList(made).length} ${modelList(made).length === 1 ? 'model was' : 'models were'} discovered.` : ' No models were discovered; the endpoint may not list them, so the model you chose is used.') : '');
    if (!editing) msg += found(await post('/providers', body));
    else if (f.auth === 'inline') {
      // PUT cannot take a new key, so the record is created again and the old one removed. The id changes.
      const made = await post('/providers', body);
      if (current && !current.enabled) await put(`/providers/${enc(made.id)}`, {...made, enabled: false});
      await del(`/providers/${enc(editing)}`);
      msg = 'Key replaced. A new provider record holds it and the old record was removed, so the id changed.' + found(made);
    } else {
      await put(`/providers/${enc(editing)}`, {...body, auth: f.auth === 'keep' ? keepAuth(current?.auth) : body.auth, id: editing, enabled: current?.enabled ?? true, models: current?.models ?? []});
      msg = 'Provider updated.';
    }
    reset(); await load(); return msg;
  }, m => m, f.name.trim());
  const toggle = p => submit(async () => { await put(`/providers/${enc(p.id)}`, {...p, auth: keepAuth(p.auth), enabled: !p.enabled}); await load(); }, p.enabled ? 'Provider disabled.' : 'Provider enabled.', p.name);
  const remove = p => submit(async () => { await del(`/providers/${enc(p.id)}`); if (editing === p.id) reset(); delete tests[p.id]; await load(); }, 'Provider removed.', p.name);
  // The controller's refresh REPLACES the models list with what the endpoint reports, which drops the capability markers. When that
  // happens the page puts the markings back with one PUT and says so; if that PUT fails, the loss is shown, not hidden.
  async function refreshModels(p) {
    refreshes[p.id] = {loading: true};
    try {
      const r = await post(`/providers/${enc(p.id)}/models/refresh`, {}); await load();
      const after = (list ?? []).find(x => x.id === p.id), lost = after ? markersLost(p, after) : [];
      let restored = null, restoreErr = '';
      if (after && lost.length) { try { await put(`/providers/${enc(p.id)}`, capabilityPayload(after, markedKeys(p.models))); restored = lost; await load(); } catch (e) { restoreErr = e.message; } }
      refreshes[p.id] = {result: r, restored, lost: restoreErr ? lost : null, restoreErr};
    }
    catch (e) { refreshes[p.id] = {error: e.message}; }
  }
  async function test(p) {
    tests[p.id] = {loading: true};
    try { tests[p.id] = {result: await post(`/providers/${enc(p.id)}/test`, {})}; await loadAuth(p); }
    catch (e) { tests[p.id] = {error: e.message}; }
  }
</script>

<div class="stack">
  <p class="hint"><b>Secrets stay on the controller host.</b> A key is sent once and never shown again.<InfoNote topic="provider credentials and tests"><b>Secrets stay on the controller host.</b> A key you type here is sent once, encrypted by the controller and never shown again: afterwards this page shows only that a credential is present. You can also store the <i>name</i> of an environment variable or the <i>path</i> of a credential file on the controller host. <b>Test</b> sends a real authenticated request to the endpoint and shows the HTTP status, whether it worked, the controller's error and the models it listed. The credential is never shown. A controller older than live tests answers with a configuration check only, and the result says so.</InfoNote></p>

  <section class="panel" aria-labelledby="pv-h">
    <header><h2 id="pv-h">Providers {#if list}<span class="count">{list.length}</span>{/if}</h2>
      <div class="cluster"><button class="btn small" onclick={load}>Refresh</button>
        <button class="btn small primary" disabled={!!adminNeed} aria-expanded={shown} aria-controls="pv-form" onclick={() => { if (shown && !editing) reset(); else { editing = ''; f = blank(); presetId = ''; shown = true; } }}>{shown && !editing ? 'Close form' : 'Add provider'}</button><RoleNeed need={adminNeed} what="Add provider" /></div></header>
    <div class="body">
      {#if err}<p class="note bad" role="alert">{missing ? 'This controller has no provider endpoint (HTTP 404). It may be older than the management endpoints. ' : 'Providers could not be read. '}{err}</p>
      {:else if !list}<p class="hint">Loading providers...</p>
      {:else if !list.length}<div class="empty left"><h3>No providers</h3><p>Add one to record which model endpoint the controller may use and how it authenticates.</p></div>
      {:else}
        <ul class="plain stack tight" aria-label="Providers">
          {#each list as p (p.id)}
            {@const a = auth[p.id]}{@const dm = discoveredModels(p.models)}{@const info = a?.status ? authInfo(a.status) : null}{@const t = tests[p.id]}
            <li class="item-card" data-provider={p.id}>
              <div class="between"><b>{p.name}</b>
                <span class="badges">
                  <span class="badge plain">{p.kind}</span>
                  <span class="badge" data-tone={p.enabled ? 'ok' : 'warn'}><span class="shape" aria-hidden="true"></span>{p.enabled ? 'enabled' : 'disabled'}</span>
                  <span class="badge" data-tone={info?.tone ?? 'unknown'} data-auth><span class="shape" aria-hidden="true"></span>{a?.loading ? 'checking credential' : a?.error ? 'credential state unavailable' : (info?.label ?? 'not checked')}</span>
                </span></div>
              <dl class="kv small-kv">
                <dt>Model</dt><dd><code>{p.model}</code></dd>
                <dt>Models</dt><dd data-models-line>{#if dm.length}<details class="disclosure inline"><summary>{dm.length} discovered</summary><ul class="plain mem-models" aria-label="Discovered models of {p.name}">{#each dm.slice(0, 80) as m (m)}<li><code>{m}</code></li>{/each}</ul>{#if p.models.length > 80}<p class="hint xs">{p.models.length - 80} more not listed.</p>{/if}</details>{:else if 'models' in p}<span class="muted">none discovered yet</span>{:else}<span class="muted">not reported by this controller</span>{/if}</dd>
                <dt>Protocol</dt><dd><code data-protocol>{protocolOf(p)}</code>{#if !p.protocol} <span class="faint">not reported by the controller, so openai applies</span>{/if}</dd>
                <dt>Endpoint</dt><dd>{#if p.endpoint}<code class="wrap-any">{redactText(p.endpoint)}</code>{:else}<span class="muted">none (local provider)</span>{/if}</dd>
                <dt>Credential</dt><dd><code class="wrap-any" data-ref>{authRef(p.auth)}</code>{#if p.auth?.type === 'env' || p.auth?.type === 'file'} <span class="faint">on the controller host</span>{/if}</dd>
                <dt>Id</dt><dd><code class="faint">{shortId(p.id)}</code></dd>
              </dl>
              {#if a?.error}<p class="hint err">{a.error}</p>{/if}
              <div class="cluster" style="margin-top:var(--s-2)">
                <button class="btn small" disabled={ui.busy} onclick={() => edit(p)} aria-label="Edit provider {p.name}">Edit</button>
                <button class="btn small" disabled={ui.busy} onclick={() => toggle(p)} aria-label="{p.enabled ? 'Disable' : 'Enable'} provider {p.name}">{p.enabled ? 'Disable' : 'Enable'}</button>
                <button class="btn small" disabled={t?.loading} onclick={() => test(p)} aria-label="Test provider {p.name}" title="Sends a real authenticated request to the endpoint">{t?.loading ? 'Testing...' : 'Test'}</button>
                <button class="btn small" disabled={refreshes[p.id]?.loading} onclick={() => refreshModels(p)} aria-label="Refresh the models of {p.name}" title="Asks the endpoint which models it offers">{refreshes[p.id]?.loading ? 'Refreshing...' : 'Refresh models'}</button>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || !!adminNeed} onconfirm={() => remove(p)} />
              </div>
              {#if t?.error}<p class="note bad" role="alert">Test failed: {t.error}</p>
              {:else if t?.result}{@const v = testOutcome(t.result, p.enabled)}
                <div class="note {v.tone === 'ok' ? 'ok' : v.tone === 'bad' ? 'bad' : 'warn'}" role="status" data-test={p.id} data-live={v.live ? 'yes' : 'no'}>
                  {#if v.live}<p><b>Live request:</b> <span data-test-status>{v.status ? `HTTP ${v.status}` : 'no HTTP response'}</span>, <span data-test-ok>{t.result.ok ? 'ok' : 'failed'}</span>. {v.text}</p>
                    {#if v.error}<p data-test-error><b>Controller error:</b> {redactText(v.error)}</p>{/if}
                    <p data-test-models>{v.models.length ? `${v.models.length} ${v.models.length === 1 ? 'model' : 'models'} discovered.` : 'No models were listed.'}</p>
                    {#if v.models.length}<details class="disclosure inline"><summary>Show the models</summary><ul class="plain mem-models" aria-label="Models found by the test">{#each v.models.slice(0, 80) as m (m)}<li><code>{m}</code></li>{/each}</ul>{#if v.models.length > 80}<p class="hint xs">{v.models.length - 80} more not listed.</p>{/if}</details>{/if}
                  {:else}<p><b>Configuration check:</b> {v.text}</p>{/if}
                </div>{/if}
              {#if refreshes[p.id]?.error}<p class="note bad" role="alert" data-refresh-error>Refreshing the models failed: {refreshes[p.id].error}</p>
              {:else if refreshes[p.id]?.result}{@const r = refreshes[p.id].result}
                <p class="note {r.ok ? 'ok' : 'bad'}" role="status" data-refresh={p.id}><b>Model refresh:</b> {r.status ? `HTTP ${r.status}` : 'no HTTP response'}, {r.ok ? 'ok' : 'failed'}. {modelList(r).length} {modelList(r).length === 1 ? 'model' : 'models'} found.{#if r.error} <span data-refresh-controller-error>{redactText(r.error)}</span>{/if}</p>{/if}
              {#if refreshes[p.id]?.restored}<p class="note warn slim" role="status" data-caps-restored>The refresh replaced the model list and dropped the capability markings ({refreshes[p.id].restored.join(', ')}). They were put back.</p>
              {:else if refreshes[p.id]?.lost}<p class="note bad" role="alert" data-caps-lost>The refresh dropped the capability markings ({refreshes[p.id].lost.join(', ')}) and putting them back failed: {refreshes[p.id].restoreErr}. Mark them again below.</p>{/if}
              {#if hasCapabilities(p)}<ProviderCapabilities provider={p} auth={a?.status ?? null} onsaved={load} />{/if}
              <ProviderConcurrency provider={p} {caps} {capsErr} {capsLoading} onreload={loadCaps} />
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  <QueuedWork providers={list} />

  <AntigravitySignIn onCreated={load} />

  {#if shown}
    <section class="panel" id="pv-form" aria-labelledby="pf-h">
      <header><h2 id="pf-h">{editing ? `Edit provider ${current?.name ?? ''}` : 'Add provider'}</h2></header>
      <form class="body form narrow" autocomplete="off" onsubmit={e => { e.preventDefault(); if (!invalid) save(); }}>
        {#if !editing}
          <Combo label="Start from a preset (optional)" bind:value={presetId} options={presetOptions(presets)} clearable loading={presets === null && !presetErr} error={presetErr}
            empty="The controller lists no presets." placeholder="Search presets by name, protocol or URL" onchange={choose}
            hint="Presets are inert catalog entries. Choosing one only fills this form; nothing is saved or contacted." />
          {#if preset}
            <dl class="kv small-kv" data-preset={preset.id}>
              <dt>Protocol</dt><dd><code>{preset.kind}</code> <span class="faint">The provider is saved with protocol <b data-preset-protocol>{presetProtocol(preset)}</b> ({protocolLabel(presetProtocol(preset))}).</span></dd>
              <dt>Base URL</dt><dd>{#if preset.base_url}<code class="wrap-any">{preset.base_url}</code>{:else}<span class="muted">you enter it</span>{/if}</dd>
              <dt>Sign-in</dt><dd>{presetFlow(preset.auth)}</dd>
              <dt>Catalog status</dt><dd><span class="badge" data-tone={preset.verified ? 'ok' : 'warn'}><span class="shape" aria-hidden="true"></span>{preset.verified ? 'verified' : 'unverified'}</span> <span class="faint">Status from the catalog, not a live check.</span></dd>
            </dl>
            {#if presetIsOAuth(preset.auth)}<p class="note warn" role="status">This preset signs in with OAuth. This page cannot run an OAuth login, so choose an API key or a credential reference if the provider offers one.</p>{/if}
            {#if preset.base_url.includes('<')}<p class="hint">The base URL has a placeholder in angle brackets. Replace it with your own value.</p>{/if}
          {/if}
        {/if}
        <label class="field"><span>Name</span><input bind:value={f.name} required autocomplete="off" aria-invalid={f.name && problems.name ? 'true' : undefined}></label>
        <div class="field"><span id="pk-{uid}">Kind</span>
          <div class="seg" role="group" aria-labelledby="pk-{uid}">
            <button type="button" aria-pressed={f.kind === 'hosted'} onclick={() => (f.kind = 'hosted')}>Hosted</button>
            <button type="button" aria-pressed={f.kind === 'local'} onclick={() => (f.kind = 'local')}>Local</button></div></div>
        <div class="field"><span id="pp-{uid}">Protocol</span>
          <div class="seg" role="group" aria-labelledby="pp-{uid}">
            {#each protocols as pr (pr)}<button type="button" aria-pressed={f.protocol === pr} onclick={() => (f.protocol = pr)}>{protocolLabel(pr)}</button>{/each}</div></div>
        <p class="hint xs">How the controller talks to the endpoint.<InfoNote topic="the protocol">How the controller talks to the endpoint. A preset sets it from its kind (an unlisted kind is OpenAI-compatible unless its address names anthropic). Change it here if the endpoint speaks the other protocol.</InfoNote></p>
        {#if editing && discoveredModels(current?.models).length && !manualModel}
          <Combo label="Model (discovered from the endpoint)" bind:value={f.model} options={discoveredModels(current.models).map(m => ({value: m, label: m}))} fallback={f.model ? `${f.model} (set on this record, not in the discovered list)` : ''} empty="No models were discovered." placeholder="Search models" />
          <div class="cluster"><button type="button" class="btn small" onclick={() => (manualModel = true)}>Type a model name instead</button>
            <button type="button" class="btn small" disabled={refreshes[editing]?.loading} onclick={() => current && refreshModels(current)}>{refreshes[editing]?.loading ? 'Refreshing...' : 'Refresh models'}</button>
            <span class="faint xs">{discoveredModels(current.models).length} discovered</span></div>
        {:else}
          <label class="field"><span>Model</span><input bind:value={f.model} required autocomplete="off" spellcheck="false" placeholder="model name"></label>
          {#if editing}<div class="cluster">{#if current?.models?.length}<button type="button" class="btn small" onclick={() => (manualModel = false)}>Choose from the discovered models</button>{/if}
            <button type="button" class="btn small" disabled={refreshes[editing]?.loading} onclick={() => current && refreshModels(current)}>{refreshes[editing]?.loading ? 'Refreshing...' : 'Refresh models'}</button>
            {#if current && 'models' in current && !current.models.length}<span class="faint xs">No models discovered yet.</span>{/if}</div>{/if}
        {/if}
        <label class="field"><span>Endpoint {f.kind === 'hosted' ? '(required)' : '(optional)'}</span>
          <input bind:value={f.endpoint} type="text" inputmode="url" autocomplete="off" spellcheck="false" placeholder="https://host.example/v1" aria-invalid={f.endpoint && problems.endpoint ? 'true' : undefined} aria-describedby="pe-{uid}"></label>
        <p class="hint" id="pe-{uid}" class:bad-t={f.endpoint && problems.endpoint}>{(f.endpoint && problems.endpoint) || 'No user name, password or key in the address.'}</p>

        <div class="field"><span id="pa-{uid}">Credential</span>
          <div class="seg scroll" role="group" aria-labelledby="pa-{uid}">
            {#if stored}<button type="button" aria-pressed={f.auth === 'keep'} onclick={() => (f.auth = 'keep')}>{google ? 'Keep Google sign-in' : 'Keep stored key'}</button>{/if}
            {#if !google}<button type="button" aria-pressed={f.auth === 'inline'} onclick={() => (f.auth = 'inline')}>{stored ? 'Replace key' : 'API key'}</button>
            <button type="button" aria-pressed={f.auth === 'env'} onclick={() => (f.auth = 'env')}>Environment variable</button>
            <button type="button" aria-pressed={f.auth === 'file'} onclick={() => (f.auth = 'file')}>File</button>
            <button type="button" aria-pressed={f.auth === 'none'} onclick={() => (f.auth = 'none')}>None</button>{/if}</div></div>
        {#if f.auth === 'inline'}
          <label class="field"><span>API key (sent once, stored encrypted, never shown again)</span>
            <input type="password" bind:value={f.apiKey} autocomplete="new-password" spellcheck="false" aria-invalid={f.apiKey && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
          <p class="hint" id="pr-{uid}" class:bad-t={f.apiKey && problems.ref}>{(f.apiKey && problems.ref) || (stored ? 'The stored key cannot be changed in place. The controller replaces it by creating the provider again, so its id changes.' : 'The controller encrypts the key with AES-256-GCM. This page never receives it back.')}</p>
        {:else if f.auth === 'keep'}
          <p class="hint" data-kept>{google ? 'The Google sign-in is stored encrypted on the controller and cannot be read back. To change the account, sign in with Google again: that creates a new provider.' : 'A key is stored encrypted on the controller. It cannot be shown or read back. Choose Replace key to change it.'}</p>
        {:else if f.auth === 'env'}
          <label class="field"><span>Environment variable NAME on the controller host</span>
            <input bind:value={f.envVar} autocomplete="off" spellcheck="false" placeholder="MY_PROVIDER_KEY" aria-invalid={f.envVar && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
          <p class="hint" id="pr-{uid}" class:bad-t={f.envVar && problems.ref}>{(f.envVar && problems.ref) || 'Enter the name of the variable, not its value. The controller reports only whether it is set.'}</p>
        {:else if f.auth === 'file'}
          <label class="field"><span>Credential file PATH on the controller host</span>
            <input bind:value={f.filePath} autocomplete="off" spellcheck="false" placeholder="/etc/entropy/provider.key" aria-invalid={f.filePath && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
          <p class="hint" id="pr-{uid}" class:bad-t={f.filePath && problems.ref}>{(f.filePath && problems.ref) || 'Enter the path of a file that holds the key, not the key. The controller reports only whether it exists.'}</p>
        {/if}

        <div class="cluster"><button class="btn primary" disabled={ui.busy || !!invalid || !!adminNeed}>{editing ? 'Save changes' : 'Create provider'}</button>
          <button type="button" class="btn" onclick={reset}>Cancel</button></div>
        {#if invalid}<p class="hint">Not ready: {invalid}</p>{/if}
      </form>
    </section>
  {/if}

  <section class="panel" aria-labelledby="po-h">
    <header><h2 id="po-h">OAuth presets (reference only)</h2></header>
    <div class="body">
      <p class="hint">Only Google (Antigravity) can sign in here.<InfoNote topic="OAuth sign-in">Some catalog entries sign in with OAuth. The controller runs one OAuth sign-in today: Google (Antigravity), above. For the others it has no sign-in endpoint, so they are listed only so you can see what each one needs.</InfoNote></p>
      <details class="disclosure" ontoggle={e => (oauthOpen = e.currentTarget.open)}>
        <summary>Show the OAuth presets {#if oauth}<span class="count">{oauth.length}</span>{/if}</summary>
        <div class="dbody">
          {#if oauthErr}<p class="note bad" role="alert">OAuth presets could not be read. {oauthErr}</p>
          {:else if !oauth}<p class="hint">Loading...</p>
          {:else if !oauth.length}<p class="hint">The controller lists no OAuth presets.</p>
          {:else}
            <ul class="plain stack tight" aria-label="OAuth presets">
              {#each oauth as o (o.id)}
                {@const flow = o.auth?.oauth_device ?? o.auth?.oauth_pkce}
                <li class="item-card" data-oauth={o.id}>
                  <div class="between"><b>{o.name}</b><span class="badges"><span class="badge plain">{presetFlow(o.auth)}</span><span class="badge" data-tone={o.verified ? 'ok' : 'warn'}><span class="shape" aria-hidden="true"></span>{o.verified ? 'verified' : 'unverified'}</span></span></div>
                  <dl class="kv small-kv"><dt>Protocol</dt><dd><code>{o.kind}</code></dd><dt>Base URL</dt><dd><code class="wrap-any">{o.base_url || 'custom'}</code></dd>
                    {#if flow?.authorize}<dt>Authorize</dt><dd><code class="wrap-any">{flow.authorize}</code></dd>{/if}
                    {#if flow?.device}<dt>Device</dt><dd><code class="wrap-any">{flow.device}</code></dd>{/if}
                    {#if flow?.token}<dt>Token</dt><dd><code class="wrap-any">{flow.token}</code></dd>{/if}
                    {#if flow?.scope}<dt>Scope</dt><dd><code class="wrap-any">{flow.scope}</code></dd>{/if}</dl>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      </details>
    </div>
  </section>
</div>
