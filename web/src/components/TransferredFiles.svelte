<script>
  import {untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import {api, enc, apiUrl} from '../lib/api.js';
  import {agentOptions} from '../lib/format.js';
  import {need} from '../lib/store.svelte.js';
  import {isReviewerSession} from '../lib/sessions.js';
  import {fmtBytes} from '../lib/workstations.js';

  let {project, card, session} = $props();
  let rows = $state(null), loadError = $state('');
  let agents = $state(null), agentError = $state('');
  let recipient = $state(''), body = $state(''), input = $state();
  let sending = $state(false), sendError = $state(''), sent = $state(false);
  const readPath = $derived('/messages?' + new URLSearchParams({project, ...(card && {card}), ...(session && {session})}));
  const canSend = $derived(!isReviewerSession(session) && !need('POST', '/messages'));
  const files = $derived(rows?.flatMap(message => message.files.map(file => ({...file, sender: message.sender}))));
  let loadCount = 0;

  async function load() {
    const count = ++loadCount;
    try {
      const data = await api(readPath);
      if (count === loadCount) { rows = data; loadError = ''; }
    } catch (err) {
      if (count === loadCount) { rows = null; loadError = err.message; }
    }
  }
  $effect(() => { readPath; untrack(load); return () => { loadCount++; }; });
  $effect(() => {
    if (!canSend) return;
    const request = new AbortController();
    api(`/agents?project=${enc(project)}`, {signal: request.signal})
      .then(data => { if (!request.signal.aborted) agents = agentOptions(data.agents, data.global); })
      .catch(err => { if (!request.signal.aborted) agentError = err.message; });
    return () => request.abort();
  });

  async function send(event) {
    event.preventDefault();
    const file = input?.files?.[0];
    if (!file || !recipient || sending || !canSend) return;
    sending = true; sendError = ''; sent = false;
    try {
      const form = new FormData();
      form.append('metadata', JSON.stringify({project, card, session, recipient, body: body.trim()}));
      form.append('files', file);
      await api('/messages', {method: 'POST', body: form, timeout: 10 * 60 * 1000});
      input.value = ''; body = ''; sent = true;
      await load();
    } catch (err) {
      sendError = err.message;
    } finally {
      sending = false;
    }
  }
</script>

<section class="stack" aria-label="Transferred files">
  <div class="between">
    <h3>Files</h3>
    <button class="btn small" type="button" onclick={load}>Refresh files</button>
  </div>
  {#if loadError}<p class="note bad" role="alert">Could not read transferred files: {loadError}</p>
  {:else if !files}<p class="hint" role="status">Loading transferred files...</p>
  {:else if !files.length}<p class="hint">No transferred files in this {card ? 'card' : 'session'}.</p>
  {:else}
    <ul class="plain stack tight">
      {#each files as file (file.transfer_id)}
        <li class="cluster">
          {#if file.transfer_id}
            <a class="file-name" href={apiUrl(`/transfers/${enc(file.transfer_id)}/content`)} download>{file.name}</a>
          {:else}
            <span class="file-name">{file.name}</span>
          {/if}
          <span class="hint">{fmtBytes(file.size)} · From {file.sender}</span>
        </li>
      {/each}
    </ul>
  {/if}
  {#if canSend}
    <details class="disclosure">
      <summary>Send file to agent</summary>
      <form class="dbody form" aria-label="Send file to agent" onsubmit={send}>
        <Combo label="Recipient agent" bind:value={recipient} options={agents ?? []}
          loading={agents === null && !agentError} error={agentError} empty="No agents are available in this project." placeholder="Search agents in this project" />
        <label class="field"><span>File</span><input type="file" required bind:this={input} disabled={sending} /></label>
        <label class="field"><span>Message (optional)</span><textarea bind:value={body} disabled={sending} rows="2"></textarea></label>
        <div><button class="btn primary" disabled={!recipient || sending}>{sending ? 'Sending...' : 'Send file'}</button></div>
        {#if sendError}<p class="note bad" role="alert">{sendError}</p>{/if}
        {#if sent}<p class="hint" role="status">File sent.</p>{/if}
      </form>
    </details>
  {/if}
</section>

<style>
  .file-name { min-width: 0; overflow-wrap: anywhere; }
</style>
