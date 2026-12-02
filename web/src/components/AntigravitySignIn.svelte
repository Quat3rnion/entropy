<script>
  // Sign in with Google (Antigravity): GET /api/providers/antigravity/start, Google in a new tab, then POST /api/providers/antigravity/exchange
  // with the code and state from the address Google redirects to. The body always names the provider, so the controller creates it and keeps
  // the long-lived refresh pair encrypted on the host: nothing sensitive is shown here. A legacy answer that carries a refresh pair is discarded.
  import InfoNote from './InfoNote.svelte';
  import {ui, need, submit} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const roleNeed = $derived(need('POST', '/providers'));
  import {api, post, enc} from '../lib/api.js';
  import {endpointProblem} from '../lib/management.js';
  import {blankSignIn, parseCallback, exchangePayload, exchangeView} from '../lib/capabilities.js';
  let {onCreated} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let f = $state(blankSignIn()), start = $state(null), startErr = $state(''), opened = $state(false), result = $state(null), err = $state('');
  const parsed = $derived(f.pasted.trim() ? parseCallback(f.pasted) : null);
  const problem = $derived(!f.name.trim() ? 'Enter a name.' : endpointProblem(f.endpoint, 'hosted') || (!parsed ? 'Paste the address from the browser.' : parsed.error || ''));
  async function begin() {
    startErr = ''; start = null; result = null; err = ''; opened = false;
    try { start = await api('/providers/antigravity/start' + (ui.project ? `?project=${enc(ui.project)}` : '')); } catch (e) { startErr = e.message; return; }
    // The verifier travels inside the state parameter; the page does not keep it.
    start = {url: String(start?.url ?? ''), redirect: String(start?.redirect_uri ?? '')};
    if (!/^https:\/\/accounts\.google\.com\//.test(start.url)) { startErr = 'The controller returned an address that is not a Google sign-in page, so it is not opened.'; start = null; return; }
    window.open(start.url, '_blank', 'noopener,noreferrer'); opened = true;
  }
  async function exchange() {
    if (problem) return; err = ''; result = null;
    const ok = await submit(async () => { const raw = await post('/providers/antigravity/exchange', exchangePayload(f, parsed), 60000); const v = exchangeView(raw); result = v; f.pasted = '';
      if (v.created) await onCreated?.(v.provider); return v; },
      v => (v.created ? `Signed in with Google. Provider ${v.provider.name} was created on the controller.` : v.leaked ? 'The controller answered in the old way, with a credential. It was discarded.' : 'The controller answered without creating a provider.'), 'Google sign-in');
    if (!ok) err = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="ag-h-{uid}" data-antigravity>
  <header><h2 id="ag-h-{uid}">Sign in with Google (Antigravity)</h2></header>
  <div class="body form narrow">
    <p class="hint">Creates a <b>Gemini</b> provider that signs in with your Google account (Gemini Code Assist). The controller stores the sign-in encrypted and never shows it to this page.</p>
    <ol class="steps-list">
      <li>Open the Google sign-in page and approve access.</li>
      <li>Google then sends the browser to <code>{start?.redirect || 'http://localhost:51121/oauth-callback'}</code>. That page does not load; that is expected. Copy the whole address from the browser bar.</li>
      <li>Paste it below and press Create provider.</li>
    </ol>
    <div class="cluster"><button type="button" class="btn primary" disabled={ui.busy || !!roleNeed} onclick={begin} data-ag-start>Open the Google sign-in page</button><RoleNeed need={roleNeed} what="Google sign-in" /></div>
    {#if startErr}<p class="note bad" role="alert" data-ag-start-error>The sign-in could not start: {startErr}</p>{/if}
    {#if start}<p class="note info" role="status" data-ag-opened>The sign-in page {opened ? 'was asked to open in a new tab' : 'is ready'}. If no tab opened (a pop-up blocker can stop it), <a href={start.url} target="_blank" rel="noopener noreferrer" data-ag-link>open the Google sign-in page</a>.</p>{/if}
    <label class="field"><span>Provider name</span><input bind:value={f.name} autocomplete="off" data-ag-name></label>
    <div class="split"><label class="field"><span>Endpoint</span><input bind:value={f.endpoint} autocomplete="off" spellcheck="false" inputmode="url" data-ag-endpoint></label>
      <label class="field"><span>Model</span><input bind:value={f.model} autocomplete="off" spellcheck="false" data-ag-model></label></div>
    <label class="field"><span>Address after sign-in</span><input bind:value={f.pasted} autocomplete="off" spellcheck="false" placeholder="http://localhost:51121/oauth-callback?state=...&code=..." data-ag-paste></label>
    <p class="hint xs">One-time code.<InfoNote topic="the sign-in code">The code in this address is a one-time sign-in grant: it works once, for a few minutes. Only the code and state are sent, once, to the controller; the field is cleared after.</InfoNote></p>
    {#if parsed?.error}<p class="hint bad-t" data-problem>{parsed.error}</p>{:else if parsed}<p class="faint xs" data-ag-parsed>Code and state found.</p>{/if}
    <div class="cluster"><button type="button" class="btn primary" disabled={ui.busy || !!problem || !!roleNeed} onclick={exchange} data-ag-exchange>Create provider</button>{#if problem && f.pasted.trim()}<span class="faint xs">Not ready: {problem}</span>{/if}</div>
    {#if err}<p class="note bad" role="alert" data-ag-error><b>Sign-in failed.</b> {err}</p>{/if}
    {#if result?.created}
      <div class="note ok" role="status" data-ag-created><p><b>Signed in.</b> Provider <b>{result.provider.name}</b> ({result.provider.model}) was created. Set its capabilities in the list above.</p>
        <dl class="kv small-kv">{#if result.email}<dt>Google account</dt><dd data-ag-email>{result.email}</dd>{/if}{#if result.project}<dt>Google Cloud project</dt><dd><code data-ag-project>{result.project}</code></dd>{/if}
          {#if result.expires}<dt>Access expires</dt><dd>{new Date(result.expires * 1000).toLocaleString()}</dd>{/if}</dl></div>
    {:else if result?.leaked}
      <p class="note warn" role="alert" data-ag-leaked><b>The controller sent a credential to this page.</b> It answered in the old way, with the long-lived Google refresh pair, instead of creating the provider. The page discarded it without showing or storing it. No provider was created. Update the controller, then sign in again.</p>
    {:else if result?.known}<p class="note warn" role="status">The controller answered without creating a provider. Nothing was stored.</p>{/if}
  </div>
</section>
