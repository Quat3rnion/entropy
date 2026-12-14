<script>
  import {onDestroy} from 'svelte';
  import ForgeCredential from './ForgeCredential.svelte';
  import ForgeAuthOff from './ForgeAuthOff.svelte';
  import {controllerReason} from '../lib/forge.js';
  import {ui, need} from '../lib/store.svelte.js';
  import {enc, noteStatus, apiUrl} from '../lib/api.js';
  import {redactText} from '../lib/format.js';

  let {project, repository} = $props();
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('gitlab', () => ({provider: 'GitHub', repository}));
  const uid = $props.id();
  const base = $derived(`/projects/${enc(project)}/forge/github`);
  const credential = $derived(`${base}/credential`);
  const whoami = $derived(`${base}/whoami`);
  const principal = $derived(ui.auth.principal);
  const admin = $derived(principal?.id && ['owner', 'admin'].includes(principal.role));
  const credentialNeed = $derived(need('GET', credential, {signedIn: true}) || need('PUT', credential, {signedIn: true}) || need('POST', `${credential}/remove`, {signedIn: true}));
  const testNeed = $derived(need('GET', whoami));
  const authOff = $derived(ui.auth.status === 'ready' && !ui.auth.required);
  let account = $state(''), error = $state(''), reason = $state(''), testing = $state(false), changing = $state(false), generation = 0;
  function reset() { generation++; account = ''; error = ''; reason = ''; testing = false; }
  onDestroy(() => { generation++; });
  async function test() {
    if (testing || changing || testNeed) return;
    reset(); testing = true;
    const g = generation, p = project, id = principal?.id, role = principal?.role;
    const current = () => g === generation && p === ui.project && id === ui.auth.principal?.id && role === ui.auth.principal?.role;
    try {
      const res = await fetch(apiUrl(whoami), {cache: 'no-store', redirect: 'error', credentials: 'same-origin', signal: AbortSignal.timeout(12000)});
      if (!current()) return;
      if (!res.ok) {
        noteStatus(whoami, res.status);
        if (res.status === 404) { error = 'The connection test is unavailable on this controller. Check that the controller supports GitHub connection tests, then retry here.'; return; }
        const detail = await res.json().catch(() => ({}));
        if (current()) reason = controllerReason({detail});
        throw new Error();
      }
      const data = await res.json();
      if (typeof data?.username !== 'string' || !data.username.trim()) throw new Error();
      if (current()) account = redactText(data.username);
    } catch { if (current()) error = 'Test failed. Check the controller host sign-in or the project token, then try again.'; }
    finally { if (current()) testing = false; }
  }
</script>

<section class="panel" aria-labelledby="{uid}-title">
  <header><h2 id="{uid}-title">GitHub connection</h2>
    <button type="button" class="btn small" disabled={testing || changing || !!testNeed} onclick={test}>{testing ? 'Testing...' : 'Test connection'}</button>
  </header>
  <div class="body">
    <p>Repository: <strong>{repository}</strong></p>
    {#if error}<div class="note warn" role="alert">{error}{#if reason}<p class="reason">The controller said: <span data-whoami-reason>{reason}</span></p>{/if}</div>
    {:else}<p class={account ? 'note ok' : 'hint'} role="status">{testNeed ? 'The controller did not grant access to test this connection.' : testing ? 'Testing the connection...' : account ? `Connected as ${account}.` : 'Not tested.'}</p>{/if}
    <section class="stack tight" aria-labelledby="{uid}-host"><h3 id="{uid}-host">Controller host sign-in</h3>
      <p class="hint">Run <code>gh auth login --hostname github.com</code> on the controller host as the account that runs the controller. A saved project token takes priority over this sign-in. Select <b>Test connection</b> to check the account.</p>
    </section>
    {#if admin && !credentialNeed}
      <ForgeCredential {project} github onchange={() => { changing = true; reset(); }} onsettled={() => changing = false} />
    {:else if authOff}
      <section class="stack tight" aria-labelledby="{uid}-pat"><h3 id="{uid}-pat">Personal access token</h3><ForgeAuthOff /></section>
    {:else}
      <section class="stack tight" aria-labelledby="{uid}-pat"><h3 id="{uid}-pat">Personal access token</h3>
        <p class="hint">{admin ? 'This controller does not offer project token management for this account. Use host sign-in or update the controller.' : 'Only a signed-in Admin or Owner can add, replace or remove a token for this Entropy project.'}</p>
      </section>
    {/if}
    <p class="hint">To browse and link GitHub issues or pull requests, open a card and select <b>Links</b>. This connection panel does not import cards or publish changes to GitHub.</p>
  </div>
</section>

<style>
  strong, [role=status], .reason { overflow-wrap: anywhere; }
  .reason { margin: var(--s-1) 0 0; }
</style>
