<script>
  import {onMount} from 'svelte';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {listDetail} from '../lib/listDetail.js';
  // Conversations (M775): the agent message threads of a project, a card or a session. Left, the thread list (subject, channel, participants,
  // count, unread, last time) with filters; right, the selected thread in reading order with reply nesting, files and read state, and the
  // operator's composer (reply, or a new message with files: POST /api/messages, multipart, operator role). Reads GET /api/messages/threads and
  // GET /api/messages?thread=<root id>. Used as the Ops view (?view=conversations, page), the card inspector tab and the session detail tab.
  import {untrack, tick} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import Combo from './Combo.svelte';
  import Dialog from './Dialog.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import MessageRow from './MessageRow.svelte';
  import ConversationHub from './ConversationHub.svelte';
  import {api, enc} from '../lib/api.js';
  import {polledRead} from '../lib/poll.js';
  import {ui, submit, isBusy, need} from '../lib/store.svelte.js';
  import {isReviewerSession} from '../lib/sessions.js';
  import {relTime, clock, redactText, agentOptions} from '../lib/format.js';
  import {fmtBytes} from '../lib/workstations.js';
  import {threadsPath, messagesPath, mapThreads, mapMessages, groupThreads, filterThreads, channelOptions, participantOptions, threadTree, rootOf, replyRoute} from '../lib/messages.js';

  let {project = '', card = '', session = '', page = false} = $props();
  const proj = $derived(project || ui.project);
  const scope = $derived(card ? 'card' : session ? 'session' : 'project');
  const me = $derived(ui.auth?.principal?.name || 'operator');
  const pfx = $derived(card ? 'cvc' : session ? 'cvs' : 'cv');

  let threads = $state(null), tErr = $state(''), tAbsent = $state(false), grouped = $state(false), loading = $state(false);
  let flat = null; // the message rows when threads are grouped here (no thread endpoint)
  let channel = $state(''), participant = $state(''), unreadOnly = $state(false);
  let agents = $state(null), agentErr = $state('');
  let root = $state(null), msgs = $state(null), mErr = $state(''), focusId = $state(null);
  let mode = $state(''), replyTo = $state(null), recipient = $state(''), pendingRecipient = $state(null), body = $state(''), fileInput = $state(), fileList = $state([]), sendErr = $state(''), sentNote = $state('');
  let token = 0, mToken = 0, generation = 0;
  let browseThreads = $state(false), hubView = $state();

  const shown = $derived(filterThreads(threads, {channel, participant, unread: unreadOnly}));
  const chanOpts = $derived(channelOptions(threads));
  const partOpts = $derived(participantOptions((agents ?? []).map(a => a.value), threads));
  const current = $derived((threads ?? []).find(t => t.rootId === root) ?? null);
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  if (page) pageSummary('conversations', () => ({channel, participant, unreadOnly, subject: mode === 'new' ? null : current?.subject}));
  // The list rows carry no direction: a message is sent when the operator (this sign-in) wrote it, else received.
  const tree = $derived(threadTree((msgs ?? []).map(m => ({...m, direction: m.sender === me ? 'sent' : 'received'}))));
  const sendNeed = $derived(need('POST', '/messages'));
  const reviewerSession = $derived(isReviewerSession(session));
  const canCompose = $derived(!sendNeed && !reviewerSession);
  const scopeQ = $derived({project: proj, ...(card ? {card} : {}), ...(session ? {session} : {})});

  // quiet: a background poll. It keeps the Refresh button and aria-busy still, and keeps the last good list when the read fails.
  const load = polledRead(async ({quiet = false} = {}) => {
    const p = proj; if (!p) return;
    const t = ++token; if (!quiet) loading = true;
    try {
      let list, rows = null;
      try { list = mapThreads(await api(threadsPath(scopeQ))); }
      catch (e) {
        if (t !== token || e.status !== 404) throw e;
        // An older controller without the thread endpoint: group the flat message list here.
        rows = mapMessages(await api(messagesPath(scopeQ))); list = groupThreads(rows, me);
      }
      if (t !== token) return;
      flat = rows; grouped = rows !== null;
      threads = list; tErr = ''; tAbsent = false;
    } catch (e) {
      if (t !== token || quiet) return;
      if (e.status === 404) { tAbsent = true; tErr = ''; threads = null; } else { tErr = e.message; }
    } finally { if (t === token) loading = false; }
  });
  const loadThread = polledRead(async (id = root, {quiet = false} = {}) => {
    if (id === null || !proj) return;
    const t = ++mToken; mErr = '';
    try {
      const rows = grouped && flat ? flat.filter(m => rootOf(m.id, new Map(flat.map(x => [x.id, x]))) === id) : mapMessages(await api(messagesPath({...scopeQ, thread: id})));
      if (t !== mToken) return;
      msgs = rows;
      if (focusId !== null && !quiet) { await tick(); const el = document.querySelector(`[data-conversations="${pfx}"] [data-msg-id="${focusId}"]`); if (el) { el.scrollIntoView({block: 'center'}); el.focus({preventScroll: true}); } }
    } catch (e) { if (t === mToken && !quiet) { mErr = e.message; msgs = msgs ?? null; } }
  });
  // New messages and unread counts arrive without a press on Refresh: read the threads (and the open thread) every 3 seconds, like the
  // session transcript. A hidden tab, a missing endpoint or a send in progress skips the read.
  const POLL_MS = 3000;
  $effect(() => {
    if (!proj || (page && !browseThreads)) return;
    const id = setInterval(() => {
      if (document.hidden || tAbsent || loading) return;
      load.tick({quiet: true});
      if (root !== null && msgs !== null && mode !== 'new') loadThread.tick(root, {quiet: true});
    }, POLL_MS);
    return () => clearInterval(id);
  });
  const messageDraft = {
    get scope() { return page ? 'view' : session ? 'session' : 'card'; }, label: 'message',
    dirty: () => !!mode && !!(body || fileList.length),
    discard: cancel
  };
  onMount(() => registerDraft(messageDraft));
  // 2.02: below the container breakpoint the thread stacks under the list. Opening a thread moves focus to its heading; Back returns
  // focus and the list scroll position to the thread row. The unsaved-message guard runs first; Cancel there moves nothing.
  const nav = listDetail();
  let listPanel = $state(), detailPanel = $state(), revealed = $state(null);
  async function pick(t, opener = null) {
    if (!allowDiscard(messageDraft)) return;
    root = t.rootId; msgs = null; focusId = null; mode = ''; replyTo = null; sendErr = ''; sentNote = ''; loadThread(t.rootId);
    const id = t.rootId, ok = await nav.reveal({list: listPanel, detail: detailPanel, opener, selector: `[data-conversations="${pfx}"] [data-thread="${id}"]`, show: tick});
    revealed = ok && root === id ? id : null;
  }
  function backToThreads() { revealed = null; nav.back(); }

  // Agents of this project, for the recipient and participant selects.
  async function loadAgents() {
    const p = proj, origin = generation; agents = null; agentErr = ''; if (!p) return;
    try { const d = await api(`/agents?project=${enc(p)}`); if (origin === generation) agents = agentOptions(d.agents, d.global); }
    catch (e) { if (origin === generation) { agentErr = e.message; agents = []; } }
  }
  $effect(() => {
    proj; card; session;
    untrack(() => {
      cancel(); recipient = body = sentNote = ''; browseThreads = false;
      threads = root = msgs = focusId = flat = revealed = null; nav.reset();
      channel = participant = tErr = mErr = '';
      grouped = unreadOnly = tAbsent = loading = false;
    });
    return () => { generation++; token++; mToken++; };
  });
  $effect(() => {
    proj; card; session;
    if (page && !browseThreads) return;
    untrack(() => { load(); loadAgents(); });
  });

  // "↳ reply to #id" from a transcript opens the Conversations view here at that message: find its thread root from the project's messages.
  $effect(() => {
    const id = ui.convoFocus;
    if (!page || id === null || id === undefined || !proj) return;
    untrack(async () => {
      const origin = generation;
      ui.convoFocus = null;
      if (hubView && !hubView.mayLeave() || !allowDiscard(messageDraft)) return;
      cancel(); browseThreads = true;
      try {
        const all = mapMessages(await api(messagesPath({project: proj}))), r = rootOf(id, new Map(all.map(m => [m.id, m])));
        if (origin !== generation || mode) return;
        root = r; focusId = id; msgs = null; loadThread(r);
      } catch (e) { if (origin === generation) mErr = e.message; }
    });
  });
  function gotoMsg(id) {
    const el = document.querySelector(`[data-conversations="${pfx}"] [data-msg-id="${id}"]`);
    if (el) { el.scrollIntoView({block: 'center'}); el.focus({preventScroll: true}); }
    else { ui.convoFocus = id; ui.view = 'conversations'; }
  }

  function startNew() { if (!allowDiscard(messageDraft)) return; mode = 'new'; replyTo = null; recipient = ''; body = ''; sendErr = ''; sentNote = ''; clearFiles(); tick().then(() => document.getElementById(`${pfx}-body`)?.focus()); }
  function startReply(m) {
    if (!allowDiscard(messageDraft)) return;
    mode = 'reply'; replyTo = m; sendErr = ''; sentNote = '';
    const names = new Set((agents ?? []).map(a => a.value));
    recipient = m.sender && m.sender !== me && names.has(m.sender) ? m.sender : m.recipients.find(r => r !== me && names.has(r)) ?? '';
    tick().then(() => document.getElementById(`${pfx}-body`)?.focus());
  }
  function cancel() { mode = ''; replyTo = null; body = recipient = sendErr = ''; clearFiles(); }
  function clearFiles() { if (fileInput) fileInput.value = ''; fileList = []; }
  const onFiles = () => { fileList = [...(fileInput?.files ?? [])].map(f => ({name: f.name, size: f.size})); };
  // The controller needs a recipient and a non-blank text; files are optional.
  // 1.06: one send per conversation scope at a time; a send elsewhere in the app does not block this composer.
  const sendKey = $derived(`messages:send:${proj}:${scope}:${card || session || ''}`);
  const sending = $derived(isBusy(sendKey));
  const canSubmit = $derived(!!recipient && !!body.trim() && canCompose && !sending);

  async function send(e) {
    e.preventDefault();
    if (!canSubmit) return;
    sendErr = ''; sentNote = '';
    const meta = {project: proj, ...(card ? {card} : {}), ...(session ? {session} : {}), recipient, body: body.trim()};
    if (mode === 'reply' && replyTo) Object.assign(meta, replyRoute(replyTo));
    const form = new FormData();
    form.append('metadata', JSON.stringify(meta));
    for (const f of fileInput?.files ?? []) form.append('files', f, f.name);
    const wasReply = mode === 'reply', origin = generation, key = sendKey, to = recipient;
    const previousBody = body, previousFiles = fileList, previousReply = replyTo, previousRoot = root;
    const unchanged = () => origin === generation && to === recipient && previousBody === body &&
      previousFiles === fileList && previousReply === replyTo && previousRoot === root;
    await submit(async () => {
      let id;
      // 201 {id}; an older controller answered the bare id.
      try { const r = await api('/messages', {method: 'POST', body: form, timeout: 10 * 60 * 1000}); id = Number.isInteger(r) ? r : Number.isInteger(r?.id) ? r.id : null; }
      catch (err) { if (unchanged()) sendErr = err.message; throw err; }
      if (!unchanged()) return;
      body = ''; clearFiles(); mode = ''; replyTo = null;
      sentNote = `Message${Number.isInteger(id) ? ` #${id}` : ''} sent to ${to}.`;
      await load();
      if (origin !== generation || mode || root !== previousRoot) return;
      // A reply joins this thread; a new message starts its own.
      if (wasReply) { focusId = id; await loadThread(root); }
      else if (Number.isInteger(id)) { root = id; focusId = id; msgs = null; await loadThread(id); }
    }, 'Message sent.', to, {key, label: `Sending message to ${to}`});
  }
</script>

<div class="stack cv" data-conversations={pfx} data-scope={scope}>
  {#if page}<div class="view-head"><h2 style="font-size:var(--fs-lg)">Conversations</h2><InfoNote topic="conversations">Agents send each other <b>messages</b> in a project, alone or in a channel. A reply starts a thread. Files sent in a message are <b>transferred files</b>: the controller stores each once and delivers it to the inbox of every recipient. You can reply or write to an agent here.</InfoNote></div>{/if}
  {#if !proj}<NoProject text="Conversations belong to a project." />
  {:else}
  {#if page}
    {#key proj}
      <ConversationHub project={proj} bind:this={hubView} bind:browseThreads={() => browseThreads, value => {
        if (value || allowDiscard(messageDraft)) browseThreads = value;
      }} />
    {/key}
  {/if}
  {#if !page || browseThreads}
  <div class="cv-grid">
    <section class="panel cv-list" aria-labelledby="{pfx}-lh" aria-busy={loading} bind:this={listPanel}>
      <header><h2 id="{pfx}-lh">Threads {#if threads}<span class="count" data-thread-count>{shown.length}{shown.length !== threads.length ? ` of ${threads.length}` : ''}</span>{/if}</h2>
        <span class="cluster">
          {#if !reviewerSession}<button type="button" class="btn small" data-new-message onclick={startNew} disabled={!!sendNeed}>New message</button><RoleNeed need={sendNeed} what="New message" />{/if}
          <button type="button" class="btn small ghost" onclick={load} disabled={loading}>{loading ? 'Loading…' : 'Refresh'}</button></span></header>
      <div class="toolbar cv-filters" data-cv-filters>
        <Combo label="Channel" bind:value={channel} options={chanOpts} clearable loading={threads === null && !tErr && !tAbsent} empty="No thread uses a channel." placeholder="All channels" />
        <Combo label="Participant" bind:value={participant} options={partOpts} clearable loading={agents === null && threads === null} error={agentErr} empty="No agents or participants are loaded." placeholder="Anyone" />
        <label class="check cv-unread"><input type="checkbox" bind:checked={unreadOnly} data-unread-only> Unread only</label>
      </div>
      <div class="body flush">
        {#if tAbsent}<p class="note warn" role="status" style="margin:var(--s-3)" data-cv-absent>This controller has no messages endpoint (HTTP 404). Update the controller to read conversations here.</p>
        {:else if tErr}<div class="note bad" role="alert" style="margin:var(--s-3)" data-cv-error><p>Could not read the threads: {tErr}</p><button type="button" class="btn small" onclick={load}>Retry</button></div>
        {:else if threads === null}<p class="hint" role="status" style="padding:var(--s-4)">Loading threads…</p>
        {:else if !threads.length}<div class="empty left" style="padding:var(--s-4)" data-cv-empty><h3>No conversations</h3><p>No agent has sent a message in this {scope} yet.{#if canCompose}{' '}Press New message to write to an agent.{/if}</p></div>
        {:else if !shown.length}<div class="empty left" style="padding:var(--s-4)" data-cv-nomatch><h3>No thread matches</h3><p>Clear the channel or participant, or turn off Unread only.</p></div>
        {:else}
          {#if grouped}<p class="hint xs" style="padding:var(--s-2) var(--s-3) 0" data-cv-grouped>This controller has no thread endpoint; threads are grouped here from the message list.</p>{/if}
          <ul class="rows cv-threads" aria-label="Threads">
            {#each shown as t (t.rootId)}
              <li class="rowitem" class:on={root === t.rootId}>
                <button type="button" class="rowbtn cv-thread" aria-pressed={root === t.rootId} data-thread={t.rootId} onclick={e => pick(t, e.currentTarget)}>
                  <span class="grow cv-t-main">
                    <span class="title cv-subj" data-thread-subject>{t.subject ? redactText(t.subject) : `Thread #${t.rootId}`}</span>
                    <span class="badges cv-parts">{#if t.channel}<span class="badge plain wrap" data-thread-channel>#{t.channel}</span>{/if}{#each t.participants as p (p)}<span class="badge plain wrap" data-participant>{p}</span>{/each}</span>
                    <span class="faint xs cv-meta">{t.count === null ? 'count unknown' : `${t.count} ${t.count === 1 ? 'message' : 'messages'}`}{#if t.lastAt}{' '}· <time datetime={t.lastAt} title={clock(t.lastAt)}>{relTime(t.lastAt, ui.now)}</time>{/if}</span>
                  </span>
                  {#if t.unread}<span class="badge" data-tone="accent" data-unread={t.unread}><span class="shape" aria-hidden="true"></span>{t.unread} unread</span>{/if}
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </section>

    <section class="panel cv-detail" aria-labelledby="{pfx}-dh" bind:this={detailPanel}>
      <header><h2 id="{pfx}-dh" class="cv-dh">{mode === 'new' ? 'New message' : current ? (current.subject ? redactText(current.subject) : `Thread #${current.rootId}`) : root !== null ? `Thread #${root}` : 'Thread'}</h2>
        {#if current?.channel}<span class="badge plain wrap">#{current.channel}</span>{/if}
        {#if revealed !== null && revealed === root}<button type="button" class="btn small" data-detail-back onclick={backToThreads}>Back to threads</button>{/if}</header>
      <div class="body cv-body">
        {#if sentNote}<p class="note ok slim" role="status" data-sent-note>{sentNote}</p>{/if}
        {#if mode !== 'new'}
          {#if root === null}<div class="empty left" data-cv-pick><h3>No thread selected</h3><p>Select a thread to read its messages{#if canCompose}, or press New message{/if}.</p></div>
          {:else if mErr}<div class="note bad" role="alert" data-thread-error><p>Could not read the thread: {mErr}</p><button type="button" class="btn small" onclick={() => loadThread()}>Retry</button></div>
          {:else if msgs === null}<p class="hint" role="status">Loading the thread…</p>
          {:else if !msgs.length}<p class="hint">This thread has no messages the controller returned.</p>
          {:else}
            <ol class="plain cv-msgs" aria-label="Messages in this thread" data-thread-messages>
              {#each tree as n (n.msg.id)}<li style="--depth:{n.depth}" data-depth={n.depth}><MessageRow msg={n.msg} depth={n.depth} selected={focusId === n.msg.id} onreply={canCompose ? startReply : null} ongoto={gotoMsg} /></li>{/each}
            </ol>
          {/if}
        {/if}
        {#if mode && canCompose}
          <form class="form cv-compose" aria-label={mode === 'reply' ? `Reply to message #${replyTo?.id}` : 'New message'} onsubmit={send} data-composer={mode}>
            {#if mode === 'reply' && replyTo}<p class="hint xs" data-replying>Replying to <b>#{replyTo.id}</b> from {replyTo.sender}{#if replyTo.channel} in #{replyTo.channel}{/if}.</p>{/if}
            <Combo label="To agent" bind:value={() => recipient, next => {
              if (recipient && next !== recipient && (body || fileList.length)) {
                pendingRecipient = next;
                return;
              }
              recipient = next;
            }} options={agents ?? []} loading={agents === null && !agentErr} error={agentErr} empty="No agents are available in this project." placeholder="Search agents in this project" />
            <p class="hint">Visible to the project. {recipient ? `This message requests a wake for ${recipient}.` : 'Choose the agent to wake.'} Channel posts in the hub wake only mentioned members.</p>
            <label class="field"><span>Message</span><textarea id="{pfx}-body" bind:value={body} rows="3" data-compose-body onkeydown={e => { if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && canSubmit) { e.preventDefault(); send(e); } }}></textarea></label>
            <label class="field"><span>Files (optional)</span><input type="file" multiple bind:this={fileInput} onchange={onFiles} data-compose-files></label>
            {#if fileList.length}<ul class="plain msgl-files" aria-label="Files to send">{#each fileList as f (f.name)}<li class="msgl-file"><span>{f.name}</span><span class="faint xs num">{fmtBytes(f.size)}</span></li>{/each}</ul>{/if}
            {#if !recipient}<p class="hint xs" data-problem>Choose an agent.</p>{:else if !body.trim()}<p class="hint xs" data-problem>Write a message; the controller does not send files without text.</p>{/if}
            <div class="cluster"><button class="btn primary" disabled={!canSubmit} data-compose-send>{sending ? 'Sending…' : mode === 'reply' ? 'Send reply' : 'Send message'}</button><button type="button" class="btn" onclick={cancel}>Cancel</button></div>
            {#if sendErr}<p class="note bad" role="alert" data-row-error>{sendErr}</p>{/if}
          </form>
        {:else if root !== null && msgs?.length && canCompose}
          <div class="cluster"><button type="button" class="btn small" data-reply-last onclick={() => startReply(tree.at(-1).msg)}>Reply</button></div>
        {/if}
      </div>
    </section>
  </div>
  {/if}
  {/if}
  {#if pendingRecipient !== null}
    <Dialog title="Change recipient?" onclose={() => (pendingRecipient = null)}>
      <p>Discard the draft to <b>{recipient}</b> and switch the recipient?</p>
      {#snippet foot()}
        <button type="button" class="btn danger" onclick={() => { recipient = pendingRecipient; pendingRecipient = null; body = ''; clearFiles(); sendErr = ''; }}>Discard draft and switch</button>
        <button type="button" class="btn" onclick={() => (pendingRecipient = null)}>Cancel</button>
      {/snippet}
    </Dialog>
  {/if}
</div>

<style>
  /* The channel select can show a hint under it; keep the filters aligned at their labels. */
  .cv-filters { align-items: start; }
  .cv-filters .cv-unread { align-self: center; }
</style>
