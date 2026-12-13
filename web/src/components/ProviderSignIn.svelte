<script>
  import qrcode from 'qrcode-generator';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {api, post, put, enc, apiUrl} from '../lib/api.js';
  import {need, ui} from '../lib/store.svelte.js';
  import {presetFlow, presetOptions, plainError} from '../lib/management.js';
  import ErrorDetails from './ErrorDetails.svelte';

  // M7.40: the Providers page opens this panel from Add provider (begin) or from a provider card (again). Signed-in providers and
  // their Sign out action are on the provider cards.
  let {open = $bindable(false), onChanged, onKey} = $props();
  let presets = $state(null), settings = $state(null);
  let error = $state(''), notice = $state(''), busy = $state(false);
  let choice = $state(''), name = $state(''), resource = $state(''), project = $state('');
  let client = $state(''), secret = $state(''), tenant = $state(''), callback = $state('');
  let unknownPreset = $state('');
  let attempt = $state(null), pasted = $state(''), retry = $state(null), closeButton = $state();
  const route = '/providers/oauth';
  const callbackPath = '/providers/oauth/callback';
  const preset = $derived(presets?.find(p => p.id === choice));
  const denied = $derived(!ui.auth?.principal || !!need('POST', `${route}/start`, {signedIn: true}));
  const needsApp = $derived(preset?.sign_in?.registered_app && !settings?.apps?.[choice]);
  const claudeOff = $derived(choice === 'claude' && !settings?.allow_claude);
  // 5.04: a preset whose sign-in can never supply a model catalogue must not be offered as
  // working (t_1ccc9771). Reconnecting an existing provider skips discovery, so the retry
  // flow stays available for a preset the controller marks unavailable.
  const unavailable = $derived(!!preset?.sign_in && preset.sign_in.models_available === false && !retry);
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
    // The callback must land on this panel's API base (5.16): under a path prefix the root '/api' form escapes it.
    const uri = new URL(apiUrl(callbackPath), globalThis.location.href);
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
    choice = id; name = presets?.find(p => p.id === id)?.name ?? ''; unknownPreset = '';
    resource = ''; project = ''; client = ''; secret = ''; tenant = ''; retry = null;
    callback = defaultCallback();
    error = ''; notice = ''; attempt = null; pasted = '';
  }
  async function progress(next) {
    // The poll and Cancel can both return the same completed attempt.
    if (attempt?.status === 'complete' && attempt.id === next.id) return;
    attempt = next;
    if (next.status === 'complete') {
      const count = Array.isArray(next.models) ? next.models.length : null;
      const source = next.model_source === 'provider' ? 'from the provider' : next.model_source === 'models.dev'
        ? 'from the models.dev catalogue (not verified for this account)' : '';
      notice = retry || count === null ? 'Provider connected.' :
        `Provider added with ${count} ${count === 1 ? 'model' : 'models'}${source ? ` ${source}` : ''}. Inference was not tested.`;
      await onChanged?.();
      closeButton?.focus();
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
      preset: choice, name, resource, project, provider_id: retry?.id,
      callback_uri: callback,
    }, 16000));
  });
  const paste = () => act(async () => {
    const value = pasted.trim(); pasted = '';
    await progress(await post(`${route}/attempts/${enc(attempt.id)}/paste`, {redirect: value}, 90000));
  });
  // 5.04: cancellation is explicit. The controller stops the attempt; the panel stops polling.
  // The controller may have finished the sign-in while this cancel was in flight: honour the
  // real outcome. Completion refreshes once and offers no duplicate retry; other terminal
  // outcomes render the controller's reason instead of a cancellation that lost the race.
  const cancel = () => act(async () => {
    const outcome = await post(`${route}/attempts/${enc(attempt.id)}/cancel`, {}, 9000);
    if (outcome.status === 'complete') await progress(outcome);
    else if (outcome.status === 'cancelled') {
      attempt = null;
      notice = 'Sign-in cancelled.';
    } else attempt = outcome;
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
  const show = () => setTimeout(() => document.getElementById('provider-sign-in')?.scrollIntoView({block: 'nearest'}), 0);
  export async function begin(id) {
    open = true;
    if (!presets) await load();
    choose(id); show();
  }
  export async function again(p) {
    // A legacy Antigravity record has no preset field; the controller maps it to the antigravity preset. Never guess another vendor (CC-8).
    const id = p.auth?.preset || (p.auth?.type === 'antigravity' ? 'antigravity' : '');
    open = true;
    if (!presets) await load();
    if (!id || (presets && !presets.some(x => x.id === id))) {
      choose(''); retry = p; name = p.name; show();
      unknownPreset = id ? `The controller lists no sign-in preset named ${id} for ${p.name}. Sign-in cannot start again from this page.`
        : `The controller did not report the sign-in preset of ${p.name}, so this page cannot start its sign-in again. Remove the provider and add it again, or update the controller.`;
      return;
    }
    choose(id); retry = p; name = p.name; show();
  }
  async function copy(text, what) {
    try { await navigator.clipboard.writeText(text); notice = `Copied: ${what}.`; }
    catch { notice = `Could not copy the ${what}. Copy it from this panel.`; }
  }
</script>

{#if open}
<section class="panel" id="provider-sign-in" aria-labelledby="provider-sign-in-title">
  <header><h2 id="provider-sign-in-title">{attempt?.status === 'complete' ? 'Sign-in complete' : retry ? `Sign in to ${retry.name} again` : preset ? `Sign in to ${preset.name}` : 'Provider sign-in'}</h2>
    <button type="button" bind:this={closeButton} class="btn small ghost" onclick={() => { open = false; attempt = null; retry = null; document.querySelector('[data-add-provider]')?.focus(); }}>Close</button>
  </header>
  <div class="body stack">
    {#if unknownPreset}<p class="note bad" role="alert" data-unknown-preset>{unknownPreset}</p>{/if}
    {#if denied}<p class="hint">Sign in to Entropy as an operator to manage provider sign-in. If panel sign-in is off, turn it on in Control Center, Access.</p>{/if}
    {#if error}{@const pe = plainError(error)}<div class="note bad" role="alert"><p>{pe.text}</p><div class="cluster">{#if !presets}<button class="btn small" onclick={load}>Retry</button>{/if}<ErrorDetails detail={pe.detail} /></div></div>{/if}
    {#if notice}<p class="note" class:ok={attempt?.status === 'complete'} role="status">{notice}</p>{/if}
    {#if attempt?.status !== 'complete'}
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
          {#if unavailable}
            <p class="note warn" data-signin-unavailable>Sign-in is unavailable: the controller has no way to list this provider's models. A completed sign-in would not add a provider.</p>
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
            <p class="hint">After sign-in, the controller adds this provider with its model list. It does not choose a default model.</p>
            {#if choice === 'entra'}<label class="field"><span>Azure OpenAI resource name</span><input bind:value={resource} autocomplete="off"></label>{/if}
            {#if choice === 'google_vertex'}<label class="field"><span>Google Cloud project ID</span><input bind:value={project} autocomplete="off"></label>{/if}
            {#if choice === 'gemini-cli' || choice === 'gemini_cli'}<label class="field"><span>Google Cloud project ID (if required by your account)</span><input bind:value={project} autocomplete="off"></label>{/if}
          {:else}<p>Connect {retry.name} again.</p>{/if}
          <button class="btn primary" disabled={busy || denied || needsApp || claudeOff || unavailable || attempt?.status === 'pending'} onclick={start}>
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
              <button class="btn small" disabled={busy || denied} onclick={cancel}>Cancel sign-in</button>
            </div>
            {#if qr}<img src={qr} alt="QR code for the provider verification page" class="qr">{/if}
            {#if attempt.slow_down}
              <p class="note warn" data-slow-down>The provider asked the controller to slow down. It checks less often now.</p>
            {/if}
            <p role="status">Waiting for the provider. The controller checks every {attempt.interval} seconds.</p>
          </div>
        {:else if attempt?.status === 'pending' && attempt.method === 'pkce'}
          <div class="note stack tight" data-provider-pkce>
            {#if safeLink(attempt.authorize_url)}<a class="btn small" href={attempt.authorize_url} target="_blank" rel="noreferrer">Open provider sign-in</a>{/if}
            <p>{attempt.paste_code ? 'Copy the code from the provider page.' : 'If the callback cannot reach the controller, copy the full redirect address from the browser.'}</p>
            <label class="field"><span>{attempt.paste_code ? 'Authorization code' : 'Redirect address'}</span>
              <input type="password" bind:value={pasted} autocomplete="off" spellcheck="false"
                onkeydown={e => { if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); if (!busy && pasted.trim()) paste(); } }}>
            </label>
            <div class="cluster">
              <button class="btn small" disabled={busy || !pasted.trim()} onclick={paste}>Finish sign-in</button>
              <button class="btn small" disabled={busy || denied} onclick={cancel}>Cancel sign-in</button>
            </div>
          </div>
        {:else if attempt?.message}
          <div class="note bad stack tight" role="alert" data-signin-status={attempt.status}>
            <p>{attempt.message}</p>
            <p class="hint">You can start sign-in again from this form.</p>
          </div>
        {/if}
      </div>
    {/if}
  </div>
</section>
{/if}

<style>
  .qr { width: min(100%, 160px); height: auto; image-rendering: pixelated; }
</style>
