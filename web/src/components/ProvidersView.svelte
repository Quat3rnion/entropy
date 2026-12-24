<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  // Providers in Control Center. A key typed here is sent once to the controller, which encrypts it (AES-256-GCM) and never returns it; this page
  // then shows only that a credential is present. An environment variable NAME or a credential file PATH can be stored instead.
  import InfoNote from './InfoNote.svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  import ErrorDetails from './ErrorDetails.svelte';
  import {onMount} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import ProviderCapabilities from './ProviderCapabilities.svelte';
  import ProviderSignIn from './ProviderSignIn.svelte';
  import ProviderConcurrency from './ProviderConcurrency.svelte';
  import ProviderStoredSecret from './ProviderStoredSecret.svelte';
  import ProviderSettings from './ProviderSettings.svelte';
  import QueuedWork from './QueuedWork.svelte';
  import ProviderPicker from './ProviderPicker.svelte';
  import {hasCapabilities, discoveredModels, markersLost, markedKeys, capabilityPayload} from '../lib/capabilities.js';
  import {ui, submit, need, refreshReadiness} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('POST', '/providers'));
  // Sign-in needs the operator role (the controller's rule for /providers/oauth); a key or a custom endpoint needs admin.
  const signNeed = $derived((ui.auth?.principal ? need('POST', '/providers/oauth/start', {signedIn: true}) : 'operator'));
  import {api, post, put, del, enc, outcomeUnknown} from '../lib/api.js';
  import {opener, revealEditor, returnFocus} from '../lib/reveal.js';
  import {redactText, shortId} from '../lib/format.js';
  import {presetProtocol, protocolLabel, protocolOf, PROTOCOLS} from '../lib/routing.js';
  import {envNameProblem, credentialPathProblem, endpointProblem, keyProblem, providerPayload, providerNormal, keepAuth, authRef, authInfo, testOutcome, modelList, presetDefaults, presetFlow, presetIsOAuth, plainError} from '../lib/management.js';

  let list = $state(null), err = $state(''), auth = $state({}), tests = $state({}), refreshes = $state({}), manualModel = $state(false), conflict = $state.raw(null), editing = $state(''), shown = $state(false);
  let presets = $state(null), presetErr = $state(''), presetId = $state(''), picking = $state(false), signOpen = $state(false), signer = $state(), addBtn = $state();
  const blank = () => ({name: '', kind: 'hosted', protocol: 'openai', model: '', endpoint: '', auth: 'inline', apiKey: '', envVar: '', filePath: ''});
  let f = $state(blank());
  const uid = Math.random().toString(36).slice(2, 7);
  // 2.03: the control that opened the form. Cancel and Save give the focus back to it, or to Add provider when it is gone.
  let trigger = null;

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
  async function loadPresets(again = false) {
    if (!again && (presets || presetErr)) return;
    presetErr = ''; presets = null;
    try { presets = await api('/providers/presets'); } catch (e) { presetErr = e.message; }
  }
  onMount(() => { load(); loadCaps(); });
  // The provider form owns one draft: another provider, the add list or another section asks before it is lost.
  let opened = '';
  const formDraft = {scope: 'view', label: 'provider form', dirty: () => shown && JSON.stringify(f) !== opened, discard: reset};
  onMount(() => registerDraft(formDraft));
  $effect(() => { if (shown || picking) loadPresets(); });
  // Add provider: the picker first, then the setup that the chosen entry needs. Only one setup panel is open at a time.
  function openPicker() { if (picking) { closePicker(); return; } if (!allowDiscard(formDraft)) return; reset(); signOpen = false; picking = true; }
  function closePicker() { picking = false; addBtn?.focus(); }
  function pickEntry(e) {
    picking = false;
    if (e === 'custom') { reset(); opened = JSON.stringify(f); signOpen = false; shown = true; trigger = addBtn; revealEditor('pv-form'); return; }
    if (e.setup === 'signin') { reset(); signer?.begin(e.id); return; }
    signOpen = false; editing = ''; f = blank(); shown = true; choose(e.id); opened = JSON.stringify(f); trigger = addBtn; revealEditor('pv-form');
  }
  const signing_ = p => ['oauth', 'antigravity'].includes(p.auth?.type);
  const signOut = p => submit(async () => {
    const outcome = await api(`/providers/${enc(p.id)}/oauth`, {method: 'DELETE', timeout: 30000});
    await load();
    return outcome.vendor_revocation === 'revoked' ? `Signed out of ${p.name}. The vendor revoked the credential.`
      : outcome.vendor_revocation === 'failed' ? `Signed out of ${p.name} here. The vendor could not revoke the credential. Revoke it in your vendor account.`
      : `Signed out of ${p.name} here. Revoke access in your vendor account if necessary.`;
  }, m => m, p.name);

  const current = $derived((list ?? []).find(p => p.id === editing));
  const preset = $derived((presets ?? []).find(p => p.id === presetId));
  const optionalModel = $derived(current?.auth?.type === 'oauth' && !!current.model_source && discoveredModels(current.models).length > 0);
  const problems = $derived({
    name: f.name.trim() ? '' : 'Enter a name.',
    model: optionalModel || f.model.trim() ? '' : 'Enter the model name.',
    // The controller stores a local provider without an endpoint, but never routes a request to it (controller.rs), so the form requires one.
    endpoint: endpointProblem(f.endpoint),
    ref: f.auth === 'inline' ? keyProblem(f.apiKey) : f.auth === 'env' ? envNameProblem(f.envVar) : f.auth === 'file' ? credentialPathProblem(f.filePath) : ''
  });
  const invalid = $derived(Object.values(problems).find(Boolean) ?? '');
  const missing = $derived(err && /\(404\)/.test(err));
  const signing = $derived(['oauth', 'antigravity'].includes(current?.auth?.type));
  const stored = $derived(current?.auth?.type === 'inline' || signing);

  function choose(id) {
    presetId = id; const p = (presets ?? []).find(x => x.id === id); if (!p) return;
    const d = presetDefaults(p, f); f.name = d.name; f.kind = d.kind; f.endpoint = d.endpoint; f.auth = d.auth; f.protocol = presetProtocol(p);
  }
  function useKey(p) {
    if (!allowDiscard(formDraft)) return;
    signOpen = false; editing = ''; shown = true; presetId = p.id;
    f = {...blank(), name: p.name, endpoint: p.id === 'google_vertex' ? 'https://aiplatform.googleapis.com' : p.base_url,
      protocol: presetProtocol(p)};
    opened = JSON.stringify(f);
    trigger = opener(); revealEditor('pv-form');
  }
  function edit(p, event) {
    if (!allowDiscard(formDraft)) return;
    trigger = opener(event); revealEditor('pv-form');
    picking = false; signOpen = false; editing = p.id; shown = true; presetId = '';
    manualModel = false;
    f = providerForm(p);
    opened = JSON.stringify(f);
  }
  const providerForm = p => ({name: p.name, kind: p.kind, protocol: protocolOf(p), model: p.model, endpoint: p.endpoint ?? '', auth: ['inline', 'antigravity', 'oauth'].includes(p.auth?.type) ? 'keep' : p.auth?.type ?? 'none', apiKey: '', envVar: p.auth?.var ?? '', filePath: p.auth?.path ?? ''});
  const PROVIDER_LABELS = {name: 'Name', kind: 'Kind', protocol: 'Protocol', model: 'Default model', endpoint: 'Endpoint', auth: 'Credential', envVar: 'Environment variable', filePath: 'Credential file'};
  const useNewer = () => { if (allowDiscard({...formDraft, discard: () => {}})) { f = JSON.parse(opened); conflict = null; } };
  // A change of one field: the rest of the record comes from the stored provider, not from the list that this page read earlier.
  async function fresh(id) {
    const row = (await api('/providers')).find(p => p.id === id);
    if (!row) throw new Error('This provider was removed. Nothing was changed.');
    return row;
  }
  function reset() { editing = ''; conflict = null; f = blank(); presetId = ''; shown = false; }
  function cancel() { reset(); returnFocus(trigger, addBtn); }

  // 5.17: the controller reports what the create-time discovery probe found (discovery.ok/status/models/error).
  // A failed probe, a valid empty catalogue and a successful discovery each get their own sentence; the retry is
  // the card's Refresh models, which never creates another provider. An older controller that reports nothing
  // falls back to the stored record.
  const discovered = n => ` ${n} ${n === 1 ? 'model was' : 'models were'} discovered.`;
  const retryHint = ' Use Refresh models on the provider card to try discovery again; the provider is not recreated.';
  const discoveryNote = made => {
    const d = made?.discovery;
    if (d && typeof d === 'object' && typeof d.ok === 'boolean') {
      if (!d.ok) {
        const why = typeof d.error === 'string' && d.error.trim() ? redactText(d.error.trim()) : 'no reason given';
        return ` The provider is saved, but discovery failed: ${why}.${retryHint}`;
      }
      const n = modelList(d).length;
      if (n) return discovered(n);
      return ` The endpoint answered but listed no models, so the model you chose is used.${retryHint}`;
    }
    return 'models' in (made ?? {}) ? (modelList(made).length ? discovered(modelList(made).length) : ' No models were discovered; the endpoint may not list them, so the model you chose is used.') : '';
  };
  const save = () => submit(async () => {
    const body = providerPayload(f.auth === 'keep' ? {...f, auth: 'none'} : f);
    let msg = 'Provider created.';
    if (!editing) msg += discoveryNote(await post('/providers', body));
    else {
      // A new key is sent once as auth.inline.value; the controller encrypts it and writes it in place, so the provider keeps its id, routes and settings.
      const replacing = f.auth === 'inline', id = editing;
      const form = $state.snapshot(f), keep = f.auth === 'keep';
      let stored = null;
      try {
        await saveOver({what: 'provider', form, original: JSON.parse(opened), joined: [['auth', 'apiKey', 'envVar', 'filePath']], normal: providerNormal,
          // A stored key is never shown, so an equal record does not prove that the new key arrived.
          sent: replacing ? {...form, auth: 'keep', apiKey: ''} : form, unsure: replacing,
          read: async () => { stored = (await api('/providers')).find(p => p.id === id); return stored ? {form: providerForm(stored)} : null; },
          write: () => put(`/providers/${enc(id)}`, {...body, auth: keep ? keepAuth(stored.auth) : body.auth, id, enabled: stored.enabled ?? true, models: stored.models ?? []})});
      } catch (e) {
        if (e.newer && editing === id) { f = e.newer.form; opened = JSON.stringify(e.newer.original); conflict = conflictRows(e.newer.changes, PROVIDER_LABELS, ({field, value}) => (field === 'auth' ? ({keep: 'Stored key', env: 'Environment variable', file: 'File', none: 'None'})[value] : undefined)); await load(); }
        throw e;
      }
      // A rotated key invalidates any earlier test or model-refresh result for this record; drop them instead of showing stale evidence.
      if (replacing) { delete tests[id]; delete refreshes[id]; }
      msg = replacing ? 'Key replaced. The provider keeps its id, routes and settings.' : 'Provider updated.';
    }
    reset(); returnFocus(trigger, addBtn); await load(); return msg;
  }, m => m, f.name.trim());
  const toggle = p => submit(async () => { const row = await fresh(p.id); await put(`/providers/${enc(p.id)}`, {...row, auth: keepAuth(row.auth), enabled: !p.enabled}); await load(); }, p.enabled ? 'Provider disabled.' : 'Provider enabled.', p.name);
  const remove = p => submit(async () => { await del(`/providers/${enc(p.id)}`); if (editing === p.id) reset(); delete tests[p.id]; await load(); }, 'Provider removed.', p.name);
  // The controller's refresh REPLACES the models list with what the endpoint reports, which drops the capability markers. When that
  // happens the page puts the markings back with one PUT and says so; if that PUT fails, the loss is shown, not hidden.
  async function refreshModels(p) {
    refreshes[p.id] = {loading: true};
    const pending = refreshes[p.id];
    try {
      const r = await post(`/providers/${enc(p.id)}/models/refresh`, {}); await load();
      if (refreshes[p.id] !== pending) return;
      const after = (list ?? []).find(x => x.id === p.id), lost = after ? markersLost(p, after) : [];
      let restored = null, restoreErr = '';
      if (after && lost.length) { try { await put(`/providers/${enc(p.id)}`, capabilityPayload(after, markedKeys(p.models))); restored = lost; await load(); } catch (e) { restoreErr = e.message; } }
      if (refreshes[p.id] === pending) refreshes[p.id] = {result: r, restored, lost: restoreErr ? lost : null, restoreErr};
    }
    catch (e) { if (refreshes[p.id] === pending) { refreshes[p.id] = {error: e.message}; await loadAuth(p); } }
  }
  async function test(p) {
    tests[p.id] = {loading: true};
    const pending = tests[p.id];
    try {
      const r = await post(`/providers/${enc(p.id)}/test`, {});
      if (tests[p.id] !== pending) return;
      if (r?.ok && modelList(r).length) {
        await Promise.all([load(), refreshReadiness()]);
        if (tests[p.id] === pending) tests[p.id] = {result: r};
        return;
      }
      tests[p.id] = {result: r};
    }
    catch (e) { if (tests[p.id] !== pending) return; tests[p.id] = {error: e.message}; }
    await loadAuth(p);
  }
</script>

<div class="stack">
  <p class="hint"><b>Secrets stay on the controller host.</b> A key is sent once and never shown again.<InfoNote topic="provider credentials and tests"><b>Secrets stay on the controller host.</b> The controller encrypts a key that you type here (AES-256-GCM). This page shows only that a key is present. You can also store the <i>name</i> of an environment variable or the <i>path</i> of a credential file on the controller host. <b>Test</b> sends a real request with the credential to the endpoint. The result tells if the request worked, gives the reason when it failed, and lists the models that the endpoint sent. Open Details to see the HTTP status. An older controller does only a configuration check, and the result says so.</InfoNote></p>

  <section class="panel" aria-labelledby="pv-h">
    <header><h2 id="pv-h">Providers {#if list}<span class="count">{list.length}</span>{/if}</h2>
      <div class="cluster"><button class="btn small" onclick={load}>Refresh</button>
        <button bind:this={addBtn} class="btn small primary" disabled={!!adminNeed && !!signNeed} aria-expanded={picking} aria-controls="pv-add" onclick={openPicker} data-add-provider>Add provider</button>{#if adminNeed && signNeed}<RoleNeed need={adminNeed} what="Add provider" />{/if}</div></header>
    <div class="body">
      {#if err && missing}<div class="note warn" role="status" data-providers-absent><p>This controller cannot manage providers. Update the controller to add and test providers here.</p><ErrorDetails detail={plainError(err).detail} /></div>
      {:else if err}{@const pe = plainError(err)}<div class="note bad" role="alert" data-providers-error><p>Could not read the providers. {pe.text}</p><div class="cluster"><button type="button" class="btn small" onclick={load}>Retry</button><ErrorDetails detail={pe.detail} /></div></div>
      {:else if !list}<PanelSkeleton label="Loading providers..." />
      {:else if !list.length}<div class="empty left" data-providers-empty><h3>No providers yet</h3><p>Press Add provider to sign in to a provider or to store an API key. Agents and chat use the providers listed here.</p></div>
      {:else}
        <ul class="plain divided-list" aria-label="Providers">
          {#each list as p (p.id)}
            {@const a = auth[p.id]}{@const dm = discoveredModels(p.models)}{@const info = a?.status ? authInfo(a.status) : null}{@const t = tests[p.id]}{@const putNeed = need('PUT', `/providers/${enc(p.id)}`)}{@const testNeed = need('POST', `/providers/${enc(p.id)}/test`)}{@const refreshNeed = need('POST', `/providers/${enc(p.id)}/models/refresh`)}
            <li class="item-card" data-provider={p.id}>
              <div class="between"><b>{p.name}</b>
                <span class="badges">
                  <span class="badge plain">{p.kind}</span>
                  <span class="badge" data-tone={p.enabled ? 'ok' : 'warn'}><span class="shape" aria-hidden="true"></span>{p.enabled ? 'enabled' : 'disabled'}</span>
                  <span class="badge" data-tone={info?.tone ?? 'unknown'} data-auth><span class="shape" aria-hidden="true"></span>{a?.loading ? 'checking credential' : a?.error ? 'credential state unavailable' : signing_(p) && a?.status?.status === 'present' ? 'signed in' : (info?.label ?? 'not checked')}</span>
                </span></div>
              <dl class="kv small-kv">
                <dt>Default model</dt><dd>{#if p.model}<code class="wrap-any">{p.model}</code>{:else if p.model === ''}<span class="muted">No default model</span>{:else}<span class="muted">Not reported</span>{/if}</dd>
                <dt>Models</dt><dd data-models-line>{#if dm.length}<details class="disclosure inline"><summary>{dm.length} discovered</summary><ul class="plain mem-models" aria-label="Discovered models of {p.name}">{#each dm.slice(0, 80) as m (m)}<li><code>{m}</code></li>{/each}</ul>{#if p.models.length > 80}<p class="hint xs">{p.models.length - 80} more not listed.</p>{/if}</details>{:else if 'models' in p}<span class="muted">none discovered yet</span>{:else}<span class="muted">not reported by this controller</span>{/if}</dd>
                {#if p.model_source}<dt>Model source</dt><dd>{p.model_source === 'models.dev' ? 'models.dev catalogue (not verified for this account)' : p.model_source === 'provider' ? 'Provider' : 'Unknown source'}</dd>{/if}
                <dt>Protocol</dt><dd><code data-protocol>{protocolOf(p)}</code>{#if !p.protocol} <span class="faint">not reported by the controller, so openai applies</span>{/if}</dd>
                <dt>Endpoint</dt><dd>{#if p.endpoint}<code class="wrap-any">{redactText(p.endpoint)}</code>{:else}<span class="muted" data-no-endpoint>none. Requests are not sent to this provider until an endpoint is set.</span>{/if}</dd>
                <dt>Credential</dt><dd><code class="wrap-any" data-ref>{authRef(p.auth)}</code>{#if p.auth?.type === 'env' || p.auth?.type === 'file'} <span class="faint">on the controller host</span>{/if}</dd>
                <dt>Id</dt><dd><code class="faint">{shortId(p.id)}</code></dd>
              </dl>
              {#if p.auth?.type === 'env' || p.auth?.type === 'file'}
                <ProviderStoredSecret provider={p} onsettled={() => loadAuth(p)} />
              {/if}
              {#if a?.error}{@const pe = plainError(a.error)}<div class="hint err" data-auth-error><span>Could not check the credential. {pe.text}</span> <ErrorDetails detail={pe.detail} /></div>{/if}
              <div class="cluster" style="margin-top:var(--s-2)" data-provider-actions>
                <button class="btn small" disabled={t?.loading || !!testNeed} onclick={() => test(p)} aria-label="Test provider {p.name}" title="Sends a real authenticated request to the endpoint">{t?.loading ? 'Testing...' : 'Test'}</button>
                <button class="btn small" disabled={ui.busy || !!putNeed} onclick={e => edit(p, e)} aria-label="Edit provider {p.name}">Edit</button>
                <button class="btn small" disabled={ui.busy || !!putNeed} onclick={() => toggle(p)} aria-label="{p.enabled ? 'Disable' : 'Enable'} provider {p.name}">{p.enabled ? 'Disable' : 'Enable'}</button>
                <button class="btn small" disabled={refreshes[p.id]?.loading || !!refreshNeed} onclick={() => refreshModels(p)} aria-label="Refresh the models of {p.name}" title="Asks the endpoint which models it offers; this retries discovery without creating another provider">{refreshes[p.id]?.loading ? 'Refreshing...' : 'Refresh models'}</button>
                <RoleNeed need={putNeed || testNeed || refreshNeed} what="changing, testing and refreshing this provider" />
                {#if signing_(p)}<button class="btn small" disabled={ui.busy || !!signNeed} onclick={() => { if (!allowDiscard(formDraft)) return; picking = false; shown = false; signer?.again(p); }} aria-label="Sign in to {p.name} again">Sign in again</button>
                  {#if a?.status?.status !== 'signed_out'}<ConfirmButton small label="Sign out" confirmLabel="Confirm sign out" disabled={ui.busy || !!signNeed} onconfirm={() => signOut(p)} />{/if}{/if}
              </div>
              <div class="cluster provider-danger" data-provider-danger>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || !!adminNeed} onconfirm={() => remove(p)} />
              </div>
              {#if t?.error}{@const pe = plainError(t.error)}<div class="note {outcomeUnknown(t.error) ? 'warn' : 'bad'}" role="alert" data-test-failed><p>{outcomeUnknown(t.error) ? 'Result not known. Provider test:' : 'Test failed.'} {pe.text}</p><ErrorDetails detail={pe.detail} /></div>
              {:else if t?.result}{@const v = testOutcome(t.result, p.enabled)}
                <div class="note {v.tone === 'ok' ? 'ok' : v.tone === 'bad' ? 'bad' : 'warn'}" role="status" data-test={p.id} data-live={v.live ? 'yes' : 'no'}>
                  {#if v.live}<p><b>Live request:</b> {v.text}</p>
                    {#if v.error}<p data-test-error><b>Reason:</b> {redactText(v.error)}</p>{/if}
                    <p data-test-models>{v.models.length ? `${v.models.length} ${v.models.length === 1 ? 'model' : 'models'} discovered.` : 'No models were listed.'}</p>
                    <div class="cluster">{#if v.models.length}<details class="disclosure inline"><summary>Show the models</summary><ul class="plain mem-models" aria-label="Models found by the test">{#each v.models.slice(0, 80) as m (m)}<li><code>{m}</code></li>{/each}</ul>{#if v.models.length > 80}<p class="hint xs">{v.models.length - 80} more not listed.</p>{/if}</details>{/if}
                      <details class="disclosure inline err-detail" data-test-details><summary>Details</summary><code><span data-test-status>{v.status ? `HTTP ${v.status}` : 'no HTTP response'}</span>, <span data-test-ok>{t.result.ok ? 'ok' : 'failed'}</span></code></details></div>
                  {:else}<p><b>Configuration check:</b> {v.text}</p>{/if}
                </div>{/if}
              {#if refreshes[p.id]?.error}{@const pe = plainError(refreshes[p.id].error)}<div class="note {outcomeUnknown(refreshes[p.id].error) ? 'warn' : 'bad'}" role="alert" data-refresh-error><p>{outcomeUnknown(refreshes[p.id].error) ? 'Result not known. Model refresh:' : 'Could not refresh the models.'} {pe.text}</p><ErrorDetails detail={pe.detail} /></div>
              {:else if refreshes[p.id]?.result}{@const r = refreshes[p.id].result}
                <div class="note {r.ok ? 'ok' : 'bad'}" role="status" data-refresh={p.id}><p><b>Model refresh {r.ok ? 'worked' : 'failed'}.</b> {modelList(r).length} {modelList(r).length === 1 ? 'model' : 'models'} found.{#if r.error}{' '}<span data-refresh-controller-error>{redactText(r.error)}</span>{/if}</p>
                  <ErrorDetails detail={r.status ? `The endpoint answered HTTP ${r.status}.` : 'The endpoint sent no answer.'} /></div>{/if}
              {#if refreshes[p.id]?.restored}<p class="note warn slim" role="status" data-caps-restored>The refresh replaced the model list and dropped the capability markings ({refreshes[p.id].restored.join(', ')}). They were put back.</p>
              {:else if refreshes[p.id]?.lost}<p class="note bad" role="alert" data-caps-lost>The refresh dropped the capability markings ({refreshes[p.id].lost.join(', ')}). {#if outcomeUnknown(refreshes[p.id].restoreErr)}The result of putting them back is not known: {refreshes[p.id].restoreErr} Refresh the list, then mark them again below if they are missing.{:else}Putting them back failed: {refreshes[p.id].restoreErr}. Mark them again below.{/if}</p>{/if}
              {#if hasCapabilities(p)}<ProviderCapabilities provider={p} auth={a?.status ?? null} onsaved={load} />{/if}
              <ProviderConcurrency provider={p} {caps} {capsErr} {capsLoading} onreload={loadCaps} />
              <ProviderSettings provider={p} onsaved={load} />
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  {#if picking}<ProviderPicker {presets} error={presetErr} keyNeed={adminNeed} {signNeed} onpick={pickEntry} onclose={closePicker} onretry={() => loadPresets(true)} />{/if}

  <ProviderSignIn bind:this={signer} bind:open={signOpen} onChanged={load} onKey={adminNeed ? undefined : useKey} />

  {#if shown}
    <section class="panel" id="pv-form" aria-labelledby="pf-h">
      <header><h2 id="pf-h">{editing ? `Edit provider ${current?.name ?? ''}` : preset ? `Add ${preset.name}` : 'Add a custom endpoint'}</h2></header>
      <form class="body form narrow" autocomplete="off" onsubmit={e => { e.preventDefault(); if (!invalid) save(); }}>
        {#if !editing}
          <div class="between"><p class="hint">{preset ? 'The preset filled in this form. Nothing is saved until you press Create provider.' : 'Enter the address and the credential of any compatible endpoint.'}</p>
            <button type="button" class="btn small" onclick={() => { shown = false; picking = true; }} data-change-preset>Choose another provider</button></div>
          {#if preset}
            <dl class="kv small-kv" data-preset={preset.id}>
              <dt>Protocol</dt><dd><code>{preset.kind}</code> <span class="faint">The provider is saved with protocol <b data-preset-protocol>{presetProtocol(preset)}</b> ({protocolLabel(presetProtocol(preset))}).</span></dd>
              <dt>Base URL</dt><dd>{#if preset.base_url}<code class="wrap-any">{preset.base_url}</code>{:else}<span class="muted">you enter it</span>{/if}</dd>
              <dt>Sign-in</dt><dd>{presetFlow(preset.auth)}</dd>
              <dt>Catalog status</dt><dd><span class="badge" data-tone={preset.verified ? 'ok' : 'warn'}><span class="shape" aria-hidden="true"></span>{preset.verified ? 'verified' : 'unverified'}</span> <span class="faint">Status from the catalog, not a live check.</span></dd>
            </dl>
            {#if presetIsOAuth(preset.auth) && preset.sign_in}<div class="note warn" role="status"><p>This provider normally connects with a sign-in. Use this form only if it also accepts an API key or a credential reference.</p>
              <button type="button" class="btn small" disabled={!!signNeed} onclick={() => { const id = preset.id; reset(); signer?.begin(id); }}>Sign in instead</button></div>
            {:else if presetIsOAuth(preset.auth)}<p class="note warn" role="status">This controller cannot run the sign-in for this provider. Use an API key or a credential reference if the provider has one.</p>{/if}
            {#if preset.base_url.includes('<')}<p class="hint">The base URL has a placeholder in angle brackets. Replace it with your own value.</p>{/if}
          {/if}
        {/if}
        <label class="field"><span>Name (required)</span><input bind:value={f.name} required autocomplete="off" aria-invalid={f.name && problems.name ? 'true' : undefined}></label>
        <div class="field"><span id="pk-{uid}">Kind</span>
          <div class="seg" role="group" aria-labelledby="pk-{uid}">
            <button type="button" disabled={signing} aria-pressed={f.kind === 'hosted'} onclick={() => (f.kind = 'hosted')}>Hosted</button>
            <button type="button" disabled={signing} aria-pressed={f.kind === 'local'} onclick={() => (f.kind = 'local')}>Local</button></div></div>
        <div class="field"><span id="pp-{uid}">Protocol</span>
          <div class="seg scroll" role="group" aria-labelledby="pp-{uid}">
            {#each PROTOCOLS as pr (pr)}<button type="button" disabled={signing} aria-pressed={f.protocol === pr} onclick={() => (f.protocol = pr)}>{protocolLabel(pr)}</button>{/each}</div></div>
        <p class="hint xs">How the controller talks to the endpoint.<InfoNote topic="the protocol">A preset sets the protocol. For an API key or credential reference, select the protocol that the endpoint accepts.</InfoNote></p>
        {#if editing && discoveredModels(current?.models).length && !manualModel}
          <Combo label={optionalModel ? 'Default model (optional)' : 'Model (discovered from the endpoint)'} bind:value={f.model} clearable={optionalModel} options={discoveredModels(current.models).map(m => ({value: m, label: m}))} fallback={f.model ? `${f.model} (set on this record, not in the discovered list)` : ''} empty="No models were discovered." placeholder={optionalModel ? 'No default model' : 'Search models'} />
          <div class="cluster">{#if !optionalModel}<button type="button" class="btn small" onclick={() => (manualModel = true)}>Type a model name instead</button>{/if}
            <button type="button" class="btn small" disabled={refreshes[editing]?.loading} onclick={() => current && refreshModels(current)}>{refreshes[editing]?.loading ? 'Refreshing...' : 'Refresh models'}</button>
            <span class="faint xs">{discoveredModels(current.models).length} discovered</span></div>
        {:else}
          <label class="field"><span>{optionalModel ? 'Model (optional)' : 'Model (required)'}</span><input bind:value={f.model} required={!optionalModel} autocomplete="off" spellcheck="false" placeholder="model name"></label>
          {#if editing}<div class="cluster">{#if current?.models?.length}<button type="button" class="btn small" onclick={() => (manualModel = false)}>Choose from the discovered models</button>{/if}
            <button type="button" class="btn small" disabled={refreshes[editing]?.loading} onclick={() => current && refreshModels(current)}>{refreshes[editing]?.loading ? 'Refreshing...' : 'Refresh models'}</button>
            {#if current && 'models' in current && !current.models.length}<span class="faint xs">No models discovered yet.</span>{/if}</div>{/if}
        {/if}
        <label class="field"><span>Endpoint (required)</span>
          <input bind:value={f.endpoint} required={!signing} readonly={signing} type="text" inputmode="url" autocomplete="off" spellcheck="false" placeholder="https://host.example/v1" aria-invalid={f.endpoint && problems.endpoint ? 'true' : undefined} aria-describedby="pe-{uid}"></label>
        <p class="hint" id="pe-{uid}" class:bad-t={f.endpoint && problems.endpoint}>{(f.endpoint && problems.endpoint) || 'No user name, password or key in the address.'}</p>

        <div class="field"><span id="pa-{uid}">Credential</span>
          <div class="seg scroll" role="group" aria-labelledby="pa-{uid}">
            {#if stored}<button type="button" aria-pressed={f.auth === 'keep'} onclick={() => (f.auth = 'keep')}>{signing ? 'Keep sign-in' : 'Keep stored key'}</button>{/if}
            {#if !signing}<button type="button" aria-pressed={f.auth === 'inline'} onclick={() => (f.auth = 'inline')}>{stored ? 'Replace key' : 'API key'}</button>
            <button type="button" aria-pressed={f.auth === 'env'} onclick={() => (f.auth = 'env')}>Environment variable</button>
            <button type="button" aria-pressed={f.auth === 'file'} onclick={() => (f.auth = 'file')}>File</button>
            <button type="button" aria-pressed={f.auth === 'none'} onclick={() => (f.auth = 'none')}>None</button>{/if}</div></div>
        {#if f.auth === 'inline'}
          <label class="field"><span>API key (sent once, stored encrypted, never shown again)</span>
            <input type="password" bind:value={f.apiKey} autocomplete="new-password" spellcheck="false" aria-invalid={f.apiKey && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
          <p class="hint" id="pr-{uid}" class:bad-t={f.apiKey && problems.ref}>{(f.apiKey && problems.ref) || (stored ? 'The controller stores the key encrypted and never shows it again. Replace key writes the new key to this provider in place; its id, routes and settings stay unchanged.' : 'The controller stores the key encrypted. This page cannot read it back.')}</p>
        {:else if f.auth === 'keep'}
          <p class="hint" data-kept>{signing ? 'Use Provider sign-in to change the account or sign out.' : 'A key is stored encrypted on the controller. It cannot be shown or read back. Choose Replace key to change it.'}</p>
        {:else if f.auth === 'env'}
          <label class="field"><span>Environment variable NAME on the controller host</span>
            <input bind:value={f.envVar} autocomplete="off" spellcheck="false" placeholder="MY_PROVIDER_KEY" aria-invalid={f.envVar && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
          <p class="hint" id="pr-{uid}" class:bad-t={f.envVar && problems.ref}>{(f.envVar && problems.ref) || 'Enter the name of the variable, not its value. The controller reports only whether it is set.'}</p>
        {:else if f.auth === 'file'}
          <label class="field"><span>Credential file PATH on the controller host</span>
            <input bind:value={f.filePath} autocomplete="off" spellcheck="false" placeholder="/etc/entropy/provider.key" aria-invalid={f.filePath && problems.ref ? 'true' : undefined} aria-describedby="pr-{uid}"></label>
          <p class="hint" id="pr-{uid}" class:bad-t={f.filePath && problems.ref}>{(f.filePath && problems.ref) || 'Enter the path of a file that holds the key, not the key. The controller reports only whether it exists.'}</p>
        {/if}

        {#if conflict}{#key conflict}<EditConflict what="provider" save="Save changes" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
        <div class="cluster"><button class="btn primary" disabled={ui.busy || !!invalid || !!adminNeed}>{editing ? 'Save changes' : 'Create provider'}</button>
          <button type="button" class="btn" onclick={cancel}>Cancel</button></div>
        {#if invalid}<p class="hint">Not ready: {invalid}</p>{/if}
      </form>
    </section>
  {/if}

  <QueuedWork providers={list} />

</div>

<style>
  /* 5.02: the destructive action sits apart from the everyday controls, behind a divider. */
  .provider-danger { margin-top: var(--s-1); padding-top: var(--s-1); border-top: 1px solid var(--line-soft); }
</style>
