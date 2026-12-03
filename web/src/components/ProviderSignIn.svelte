<script>
  import qrcode from 'qrcode-generator';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {api, post, put, enc} from '../lib/api.js';
  import {need, ui} from '../lib/store.svelte.js';
  import {rank} from '../lib/auth.js';
  import {presetFlow, presetOptions, plainError} from '../lib/management.js';
  import ErrorDetails from './ErrorDetails.svelte';

  let {providers = [], auth = {}, onChanged, onKey} = $props();
  let open = $state(false), presets = $state(null), settings = $state(null);
  let error = $state(''), notice = $state(''), busy = $state(false);
  let choice = $state(''), name = $state(''), model = $state(''), resource = $state(''), project = $state('');
  let client = $state(''), secret = $state(''), tenant = $state(''), callback = $state('');
  let attempt = $state(null), pasted = $state(''), retry = $state(null);
  const route = '/providers/oauth';
  const callbackPath = '/api/providers/oauth/callback';
  const preset = $derived(presets?.find(p => p.id === choice));
  const denied = $derived(!!need('POST', `${route}/start`) || rank(ui.auth?.principal?.role) < rank('operator'));
  const needsApp = $derived(preset?.sign_in?.registered_app && !settings?.apps?.[choice]);
  const claudeOff = $derived(choice === 'claude' && !settings?.allow_claude);
  const signedIn = $derived((providers ?? []).filter(p => ['oauth', 'antigravity'].includes(p.auth?.type)));
  const qr = $derived.by(() => {
    if (!safeLink(attempt?.verification_url)) return '';
    try {
      const code = qrcode(0, 'M');
      code.addData(attempt.verification_url);
      code.make();
      return code.createDataURL(4, 16);
    } catch { return ''; }
  });

  function safeLink(text) {
    try { const u = new URL(text); return u.protocol === 'https:' && !u.username && !u.password; }
    catch { return false; }
  }
  function defaultCallback() {
    const uri = new URL(callbackPath, globalThis.location.origin);
    if (uri.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(uri.hostname)) {
      // Use the paste path if the controller has no HTTPS URL.
      uri.hostname = '127.0.0.1';
    }
    return uri.href;
  }
  async function load() {
    try {
      [presets, settings] = await Promise.all([api('/providers/presets/oauth'), api(`${route}/settings`)]);
      error = '';
    } catch (err) { error = err.message; }
  }
  $effect(() => { if (open && presets === null) load(); });
  $effect(() => {
    const id = attempt?.id;
    if (!id || attempt.status !== 'pending') return;
    let cancelled = false;
    let timer;
    async function poll() {
      try {
        const next = await api(`${route}/attempts/${enc(id)}`);
        if (cancelled) return;
        if (next.status === 'pending') {
          // Preserve the sign-in link while the controller exchanges the code.
          if (next.method) attempt = next;
          else timer = setTimeout(poll, 1000);
        } else await progress(next);
      } catch (err) { if (!cancelled) { error = err.message; attempt = null; } }
    }
    timer = setTimeout(poll, 1000);
    return () => { cancelled = true; clearTimeout(timer); };
  });
  function choose(id) {
    choice = id; name = presets?.find(p => p.id === id)?.name ?? ''; model = '';
    resource = ''; project = ''; client = ''; secret = ''; tenant = ''; retry = null;
    callback = defaultCallback();
    error = ''; notice = ''; attempt = null; pasted = '';
  }
  async function progress(next) {
    attempt = next;
    if (next.status === 'complete') {
      notice = 'Provider connected.';
      retry = null;
      await onChanged?.();
    }
  }
  async function act(action) {
    if (busy || denied) return;
    busy = true; error = ''; notice = '';
    try { await action(); }
    catch (err) { error = err.message; }
    finally { busy = false; }
  }
  const start = () => act(async () => {
    pasted = ''; attempt = null;
    await progress(await post(`${route}/start`, {
      preset: choice, name, model, resource, project, provider_id: retry?.id,
      callback_uri: callback,
    }, 16000));
  });
  const paste = () => act(async () => {
    const value = pasted.trim(); pasted = '';
    await progress(await post(`${route}/attempts/${enc(attempt.id)}/paste`, {redirect: value}, 90000));
  });
  const configure = () => act(async () => {
    try {
      await put(`${route}/apps/${enc(choice)}`, {client_id: client, client_secret: secret, tenant, redirect_uri: callback});
      notice = 'OAuth app saved.';
      client = ''; tenant = '';
      await load();
    } finally { secret = ''; }
  });
  const switchClaude = enabled => act(async () => {
    await put(`${route}/settings/claude`, {enabled});
    await load(); await onChanged?.();
  });
  async function signInAgain(p) {
    const id = p.auth?.preset ?? 'gemini-cli';
    open = true;
    if (!presets) await load();
    choose(id); retry = p; name = p.name; model = p.model;
    document.getElementById('provider-sign-in')?.scrollIntoView();
  }
  const signOut = p => act(async () => {
    const outcome = await api(`/providers/${enc(p.id)}/oauth`, {method: 'DELETE', timeout: 30000});
    notice = outcome.vendor_revocation === 'revoked' ? 'Signed out. The vendor revoked the credential.'
      : outcome.vendor_revocation === 'failed' ? 'Signed out here. The vendor could not revoke the credential. Revoke it in your vendor account.'
      : 'Signed out here. Revoke access in your vendor account if necessary.';
    await onChanged?.();
  });
  async function copy(text, what) {
    try { await navigator.clipboard.writeText(text); notice = `Copied: ${what}.`; }
    catch { notice = `Could not copy the ${what}. Copy it from this panel.`; }
  }
</script>

<section class="panel" id="provider-sign-in" aria-labelledby="provider-sign-in-title">
  <header><h2 id="provider-sign-in-title">Provider sign-in</h2>
    <button class="btn small" aria-expanded={open} aria-controls="provider-oauth-form" onclick={() => (open = !open)}>{open ? 'Close sign-in form' : 'Add a sign-in'}</button>
  </header>
  <div class="body stack">
    {#if signedIn.length}
      <ul class="plain stack tight" aria-label="Connected provider sign-ins">
        {#each signedIn as p (p.id)}
          {@const state = auth[p.id]?.status?.status}
          <li class="item-card cluster">
            <b>{p.name}</b>
            {#if state === 'sign_in_expired'}<span class="badge" data-tone="warn">Sign-in expired</span>
            {:else if state === 'signed_out'}<span class="badge plain">Signed out</span>{/if}
            <button class="btn small" disabled={busy || denied} onclick={() => signInAgain(p)}>Sign in again</button>
            {#if state !== 'signed_out'}<ConfirmButton small label="Sign out" confirmLabel="Confirm sign out" disabled={busy || denied} onconfirm={() => signOut(p)} />{/if}
          </li>
        {/each}
      </ul>
    {/if}
    {#if denied}<p class="hint">Sign in to Entropy as an operator to manage provider sign-in. If panel sign-in is off, turn it on in Control Center, Access.</p>{/if}
    {#if error}{@const pe = plainError(error)}<div class="note bad" role="alert"><p>{pe.text}</p><div class="cluster">{#if !presets}<button class="btn small" onclick={load}>Retry</button>{/if}<ErrorDetails detail={pe.detail} /></div></div>{/if}
    {#if notice}<p class="note" role="status">{notice}</p>{/if}
    {#if open}
      <div class="form narrow" id="provider-oauth-form">
        <p class="hint">The controller stores tokens encrypted. This panel never receives them.</p>
        <p class="note warn">Agents can send requests with this credential when they use this provider. They cannot read the credential.</p>
        <Combo label="Sign-in preset" value={choice} onchange={choose} options={presetOptions(presets)} loading={presets === null && !error}
          placeholder="Search sign-in presets" empty="The controller lists no sign-in presets." />
        {#if preset}
          <p class="hint">{presetFlow(preset.auth)}{preset.sign_in?.unofficial ? ' (unofficial)' : ''}</p>
          {#if preset.sign_in?.unofficial}
            <p class="note warn">This unofficial sign-in uses the vendor's CLI or editor client ID. It can stop working or conflict with the vendor's terms.</p>
          {/if}
          {#if choice === 'claude'}
            <div class="note warn stack tight">
              <p>Anthropic states: <q>Anthropic does not permit third-party developers to offer Claude.ai login into their own applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users.</q>
                <a href="https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use" target="_blank" rel="noreferrer">Read Anthropic's terms</a>.</p>
              {#if claudeOff}
                <ConfirmButton small label="Enable unofficial Claude sign-in" confirmLabel="Confirm enable" disabled={denied || busy} onconfirm={() => switchClaude(true)} />
              {:else}
                <button class="btn small" disabled={denied || busy} onclick={() => switchClaude(false)}>Disable unofficial Claude sign-in</button>
              {/if}
            </div>
          {/if}
          {#if preset.sign_in?.registered_app}
            {#if needsApp}<p class="note warn">Register an OAuth app first.</p>{/if}
            <details class="disclosure" open={needsApp}>
              <summary>OAuth app settings</summary>
              <div class="dbody form">
                {#if choice === 'entra'}<p class="hint">Register a public client with device code sign-in enabled.</p>{/if}
                <label class="field"><span>OAuth app client ID</span><input bind:value={client} autocomplete="off"></label>
                {#if choice !== 'entra'}<label class="field"><span>OAuth app client secret</span><input type="password" bind:value={secret} autocomplete="new-password"></label>{/if}
                {#if choice === 'entra'}<label class="field"><span>Microsoft Entra tenant ID</span><input bind:value={tenant} autocomplete="off"></label>{/if}
                {#if choice === 'google_vertex'}<label class="field"><span>Registered controller callback URL</span><input bind:value={callback} autocomplete="off"></label>{/if}
                <button class="btn small" disabled={busy || denied || !client.trim()} onclick={configure}>Save OAuth app</button>
              </div>
            </details>
          {/if}
          {#if !retry && (preset.sign_in?.registered_app || choice === 'openrouter' || choice === 'claude')}
            <button class="btn small" disabled={!onKey} onclick={() => onKey?.(preset)}>Use API key instead</button>
            {#if !onKey}<p class="hint">Adding an API key needs the admin role.</p>{/if}
          {/if}
          {#if choice === 'openrouter'}
            <label class="field"><span>Controller callback URL</span><input bind:value={callback} autocomplete="off"></label>
            <p class="hint">Use HTTPS or a loopback address. If the browser cannot reach the callback, paste the full redirect address to finish.</p>
          {/if}
          {#if !retry}
            <label class="field"><span>Provider name</span><input bind:value={name} autocomplete="off"></label>
            <label class="field"><span>Model</span><input bind:value={model} autocomplete="off"></label>
            {#if choice === 'entra'}<label class="field"><span>Azure OpenAI resource name</span><input bind:value={resource} autocomplete="off"></label>{/if}
            {#if choice === 'google_vertex'}<label class="field"><span>Google Cloud project ID</span><input bind:value={project} autocomplete="off"></label>{/if}
            {#if choice === 'gemini-cli' || choice === 'gemini_cli'}<label class="field"><span>Google Cloud project ID (if required by your account)</span><input bind:value={project} autocomplete="off"></label>{/if}
          {:else}<p>Connect {retry.name} again.</p>{/if}
          <button class="btn primary" disabled={busy || denied || !model.trim() || needsApp || claudeOff || attempt?.status === 'pending'} onclick={start}>
            {retry ? 'Start sign-in again' : 'Start sign-in'}</button>
        {/if}
        {#if attempt?.status === 'pending' && attempt.method === 'device'}
          <div class="note stack tight" data-provider-device>
            <p>Enter this code on the provider's page: <code>{attempt.user_code}</code></p>
            <div class="cluster">
              <button class="btn small" onclick={() => copy(attempt.user_code, 'user code')}>Copy code</button>
              {#if safeLink(attempt.verification_url)}
                <a class="btn small" href={attempt.verification_url} target="_blank" rel="noreferrer">Open verification page</a>
                <button class="btn small" onclick={() => copy(attempt.verification_url, 'verification link')}>Copy verification link</button>
              {/if}
            </div>
            {#if qr}<img src={qr} alt="QR code for the provider verification page" class="qr">{/if}
            <p role="status">Waiting for the provider. The controller checks every {attempt.interval} seconds.</p>
          </div>
        {:else if attempt?.status === 'pending' && attempt.method === 'pkce'}
          <div class="note stack tight" data-provider-pkce>
            {#if safeLink(attempt.authorize_url)}<a class="btn small" href={attempt.authorize_url} target="_blank" rel="noreferrer">Open provider sign-in</a>{/if}
            <p>{attempt.paste_code ? 'Copy the code from the provider page.' : 'If the callback cannot reach the controller, copy the full redirect address from the browser.'}</p>
            <label class="field"><span>{attempt.paste_code ? 'Authorization code' : 'Redirect address'}</span>
              <input type="password" bind:value={pasted} autocomplete="off" spellcheck="false">
            </label>
            <button class="btn small" disabled={busy || !pasted.trim()} onclick={paste}>Finish sign-in</button>
          </div>
        {:else if attempt?.message}
          <p role="alert" class="note bad">{attempt.message}</p>
        {/if}
      </div>
    {/if}
  </div>
</section>

<style>
  .qr { width: min(100%, 160px); height: auto; image-rendering: pixelated; }
</style>
