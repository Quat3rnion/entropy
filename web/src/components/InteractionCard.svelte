<script>
  // One operator interaction (M7.31): a question form, a rendered page (openui-lang or sandboxed HTML) or a private secret request. The same
  // card is used in the chat stream, recorded chat sessions, card transcripts, the inspector and the inbox. It reads the row from the
  // controller when it has only an ID (a transcript entry) and again when the stream reports it resolved. Answers need the operator role.
  // A secret value lives only in the password field until Save: it is cleared before the request is sent, and is never shown or logged.
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import Markdown from './Markdown.svelte';
  import OpenUI from './OpenUI.svelte';
  import HtmlFrame from './HtmlFrame.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import RootRequest from './RootRequest.svelte';
  import {ui, submit, need, interactionResolved} from '../lib/store.svelte.js';
  import {api, post, outcomeUnknown} from '../lib/api.js';
  import {relTime, clock, redactText} from '../lib/format.js';
  import {normalizeRow, rowFromFrame, titleOf, KIND_LABEL, questionsOf, emptyForm, pick, questionProblems, questionAnswer, answeredView, optionLabel,
    awaitOf, renderAnswer, interactionPath, answerPath, declinePath, secretPath} from '../lib/interactions.js';
  /** id: the interaction; seed: {kind, payload, state} from a live frame; row: a full row already read; onresolved(row) after an answer. */
  let {id, seed = null, row: given = null, onresolved = null, where = 'chat'} = $props();
  const uid = 'ia-' + Math.random().toString(36).slice(2, 8);
  let row = $state(null), loadErr = $state(''), absent = $state(false), err = $state(''), gone = $state(false), tried = $state(false), sending = $state(false);
  let form = $state({items: [], note: ''}), secret = $state(''), secretEl = $state();
  let lastSeedState = '';

  async function load() {
    const want = id; loadErr = ''; absent = false;
    try { const r = normalizeRow(await api(interactionPath(want))); if (want === id && r) { row = r; } }
    catch (e) { if (want !== id) return; if (e.status === 404) absent = true; else loadErr = e.message; }
  }
  // Start from what we have: a full row, a live frame, or only the ID.
  $effect(() => {
    id; given; untrack(() => {
      if (given) row = normalizeRow(given);
      else if (seed?.payload && !row) row = rowFromFrame({id, kind: seed.kind, payload: seed.payload});
      // A root request shows its agent, time and run state, which only the stored row has.
      if (!row || !given && !seed?.payload || !given && row.kind === 'root') load();
    });
  });
  // The stream reported a resolution (or the payload was only a frame): read the stored row for its outcome.
  $effect(() => {
    const st = seed?.state ?? '';
    if (st && st !== lastSeedState) { const first = lastSeedState === ''; lastSeedState = st; if (!first || st !== 'pending') untrack(load); }
  });
  let formFor = '';
  $effect(() => { const r = row; if (r && r.kind === 'question' && formFor !== r.id) { formFor = r.id; form = emptyForm(r.payload); tried = false; } });

  const kind = $derived(row?.kind ?? seed?.kind ?? 'unknown');
  const pending = $derived(row?.state === 'pending');
  const title = $derived(row ? titleOf(row) : 'Interaction');
  const questions = $derived(row?.kind === 'question' ? questionsOf(row.payload) : []);
  const problems = $derived(row?.kind === 'question' ? questionProblems(row.payload, form) : []);
  const wait = $derived(row?.kind === 'render' ? awaitOf(row.payload) : 'now');
  const answerable = $derived(pending && !(row?.kind === 'render' && wait === 'none'));
  // No answer came, so the result is not known. Once the stored row has left the pending state, that state is the result.
  const unknown = $derived(outcomeUnknown(err));
  const needAns = $derived(need('POST', answerPath(id)));
  const can = $derived(answerable && !needAns && !sending);
  const stateTone = {pending: 'warn', answered: 'ok', declined: 'unknown', expired: 'unknown'};
  const stateText = {pending: 'waiting for you', answered: 'answered', declined: 'declined', expired: 'expired'};

  async function act(fn, ok) {
    if (sending) return false; sending = true; err = ''; gone = false;
    let r = null;
    const done = await submit(async () => { r = normalizeRow(await fn()); return r; }, ok, title);
    sending = false;
    if (done && r) { row = r; onresolved?.(r); interactionResolved(r); return true; }
    if (!done) {
      const msg = ui.failure || 'Another action is still running. Try again when it finishes.';
      if (/\(409\)$/.test(msg)) { gone = true; await load(); } else { err = msg; if (outcomeUnknown(msg)) await load(); }
    }
    return false;
  }
  function sendQuestion(e) {
    e?.preventDefault(); tried = true;
    const body = questionAnswer(row.payload, form);
    if (!body) { document.getElementById(`${uid}-q${problems.findIndex(Boolean)}`)?.focus(); return; }
    act(() => post(answerPath(id), body), `Answered "${title}".`);
  }
  const decline = () => act(() => post(declinePath(id), {}), `Declined "${title}".`);
  const sendRender = (data, summary) => act(() => post(answerPath(id), {answer: data ?? null, ...(summary ? {summary} : {})}), `Answered "${title}".`);
  async function uiAction(r) { const b = renderAnswer(r.button, r.value, r.values); return act(() => post(answerPath(id), {answer: {...b.answer, ...(r.choices?.length ? {choices: r.choices} : {})}, summary: r.text}), `Answered "${title}".`); }
  async function saveSecret(e) {
    e?.preventDefault();
    if (!secret || !can) return;
    // Take the value out of the page state and the field before the request; it exists only in this function's frame until fetch sends it.
    let value = secret; secret = ''; if (secretEl) secretEl.value = '';
    const body = JSON.stringify({value}); value = '';
    await act(() => api(secretPath(id), {method: 'POST', body}), `Stored the secret for "${title}".`);
  }
  const fmtAnswer = a => { try { return JSON.stringify(a, null, 2); } catch { return String(a); } };
</script>

<div class="ia" id={uid} data-interaction={id} data-kind={kind} data-state={row?.state ?? 'loading'} data-where={where}>
  <div class="ia-head">
    <span class="badge" data-tone={stateTone[row?.state] ?? 'unknown'} data-ia-state><span class="shape" aria-hidden="true"></span>{row ? stateText[row.state] : 'loading'}</span>
    <span class="badge plain" data-ia-kind>{KIND_LABEL[kind] ?? 'interaction'}</span>
    <b class="ia-title wrap-any" id="{uid}-t">{title}</b>
    {#if row?.agent}<span class="faint xs">from {row.agent}</span>{/if}
    {#if row?.created_at}<time class="faint xs" datetime={row.created_at} title={clock(row.created_at)}>{relTime(row.created_at, ui.now)}</time>{/if}
    <InfoNote topic="agent requests">An agent asked for your decision. {where === 'card' ? 'The card waits as blocked; answering makes it eligible again, but does not start it.' : 'The run may wait for the answer; if it stops waiting, the answer reaches the agent on its next turn.'}</InfoNote>
  </div>

  {#if loadErr && !row}<div class="note bad" role="alert" data-ia-load-error><p>The interaction could not be read: {loadErr}</p><button type="button" class="btn small" onclick={load}>Retry</button></div>
  {:else if absent && !row}<p class="note warn" role="status" data-ia-absent>The controller has no record of this interaction (HTTP 404). It may come from another controller, or the endpoint is missing.</p>
  {:else if !row}<p class="hint">Loading the interaction...</p>
  {:else if kind === 'question'}
    {#if pending}
      <form class="ia-form" onsubmit={sendQuestion} aria-labelledby="{uid}-t" novalidate>
        {#each questions as q, qi (qi)}
          {@const it = form.items[qi]}
          <fieldset class="ia-q" id="{uid}-q{qi}" tabindex="-1" aria-describedby={tried && problems[qi] ? `${uid}-p${qi}` : undefined} disabled={!can}>
            <legend>{#if q.header}<span class="badge plain ia-chip" data-ia-header>{q.header}</span>{/if}<span class="ia-qtext">{q.question}</span>{#if q.multiple}<span class="faint xs"> (choose any)</span>{/if}</legend>
            {#each q.options as o (o.label)}
              {@const ol = optionLabel(o.label)}
              <label class="check ia-opt" data-recommended={ol.recommended ? 'true' : undefined}>
                <input type={q.multiple ? 'checkbox' : 'radio'} name="{uid}-o{qi}" checked={!!it?.picked.includes(o.label)} onchange={e => { form = pick(form, qi, q, o.label, e.currentTarget.checked); }}>
                <span class="ia-opt-b"><span class="ia-opt-l">{ol.text}{#if ol.recommended}{' '}<span class="badge" data-tone="info" data-ia-recommended><span class="shape" aria-hidden="true"></span>Recommended</span>{/if}</span>
                  {#if o.description}<span class="hint xs block">{o.description}</span>{/if}</span></label>
            {/each}
            {#if q.options.length}
              <label class="check ia-opt"><input type={q.multiple ? 'checkbox' : 'radio'} name="{uid}-o{qi}" checked={!!it?.other} onchange={e => { form = pick(form, qi, q, null, e.currentTarget.checked); }} data-ia-other>
                <span class="ia-opt-b"><span class="ia-opt-l">Other answer</span><span class="hint xs block">Answer in your own words instead.</span></span></label>
            {/if}
            {#if it?.other}
              <label class="field ia-free"><span>{q.options.length ? 'Your answer' : 'Answer'}</span><textarea rows="2" bind:value={form.items[qi].text} data-ia-text></textarea></label>
            {/if}
            {#if tried && problems[qi]}<p class="hint bad-t xs" id="{uid}-p{qi}" data-problem>{problems[qi]}</p>{/if}
          </fieldset>
        {/each}
        <label class="field"><span>Note (optional)</span><textarea rows="2" bind:value={form.note} disabled={!can} data-ia-note></textarea></label>
        <div class="cluster">
          <button type="submit" class="btn primary" disabled={!can} data-ia-send>{sending ? 'Sending...' : 'Send'}</button>
          <button type="button" class="btn" disabled={!can} onclick={decline} data-ia-decline>Decline</button>
          <RoleNeed need={needAns} what="answering" />
        </div>
      </form>
    {:else}
      <dl class="kv small-kv ia-answers" data-ia-answers>
        {#each answeredView(row.payload, row.answer) as a, i (i)}<dt>{a.header || `Question ${i + 1}`}</dt><dd><span class="block faint xs">{a.question}</span>{#if row.state === 'answered'}<span data-ia-answer>{a.text || 'no answer'}</span>{:else}<span class="faint">{stateText[row.state]}</span>{/if}</dd>{/each}
        {#if row.answer?.note}<dt>Note</dt><dd class="pre-wrap" data-ia-answer-note>{row.answer.note}</dd>{/if}
      </dl>
    {/if}
  {:else if kind === 'render'}
    {#if typeof row.payload.ui === 'string'}
      <OpenUI source={row.payload.ui} label={title} onaction={answerable && !needAns ? uiAction : null} disabled={!can}
        actionNote={wait === 'none' ? 'Display only: the agent does not wait for an answer.' : !pending ? 'This page is no longer waiting for an answer.' : needAns ? 'Answering needs the operator role.' : ''} />
    {:else if typeof row.payload.html === 'string'}
      <HtmlFrame html={row.payload.html} {title} canSubmit={wait !== 'none'} pending={answerable && !needAns && !sending} onsubmit={answerable && !needAns ? sendRender : null} />
    {:else}<p class="note warn slim" role="status">The page has neither ui nor html, so there is nothing to show.</p>{/if}
    {#if answerable}
      <div class="cluster"><button type="button" class="btn small" disabled={!can} onclick={decline} data-ia-decline>Decline</button><RoleNeed need={needAns} what="answering" />
        <span class="hint xs">{typeof row.payload.html === 'string' ? 'Answer with the controls on the page.' : 'Answer with a button in the block.'}</span></div>
    {:else if wait === 'none'}<p class="hint xs" data-ia-display>Display only. The agent does not wait for an answer.</p>
    {:else if row.state === 'answered'}
      <p class="note ok slim" role="status" data-ia-render-answer>Answered{row.summary ? `: ${row.summary}` : '.'}</p>
      {#if row.answer !== null && row.answer !== undefined}<details class="disclosure flat"><summary>Answer data</summary><div class="dbody"><pre>{redactText(fmtAnswer(row.answer))}</pre></div></details>{/if}
    {/if}
  {:else if kind === 'secret'}
    <div class="ia-secret">
      {#if row.payload.reason}<Markdown text={row.payload.reason} label="Why the secret is needed" compact />{/if}
      {#if pending}
        <form class="ia-form" onsubmit={saveSecret} autocomplete="off">
          <label class="field"><span>{row.payload.label || 'Secret'}{#if row.payload.env}{' '}<code class="faint">{row.payload.env}</code>{/if}</span>
            <input bind:this={secretEl} type="password" bind:value={secret} autocomplete="off" spellcheck="false" autocapitalize="off" placeholder={row.payload.placeholder || ''} disabled={!can} data-ia-secret-input></label>
          <p class="hint xs">The value goes to the controller only, encrypted at rest in this project. It is never shown again, and agents get its name, not the value.</p>
          <div class="cluster">
            <button type="submit" class="btn primary" disabled={!can || !secret} data-ia-save>{sending ? 'Saving...' : 'Save'}</button>
            <button type="button" class="btn" disabled={!can} onclick={() => { secret = ''; decline(); }} data-ia-decline>Decline</button>
            <RoleNeed need={needAns} what="answering" />
          </div>
        </form>
      {:else if row.state === 'answered'}<p class="note ok slim" role="status" data-ia-stored>Stored as <code>{row.answer?.name ?? 'a named secret'}</code>.</p>{/if}
    </div>
  {:else if kind === 'root'}<RootRequest {row} onrow={r => { const ended = row.state === 'pending' && r.state !== 'pending'; row = r; if (ended) { onresolved?.(r); interactionResolved(r); } }} />
  {:else}<p class="note warn slim" role="status">This controller sent an interaction kind this page does not know.</p>{/if}

  {#if row && row.state === 'declined'}<p class="note slim" role="status" data-ia-declined>Declined. The agent was told that you declined.</p>{/if}
  {#if row && row.state === 'expired'}<p class="note slim" role="status">Expired before an answer arrived.</p>{/if}
  {#if gone}<p class="note warn slim" role="status" data-ia-gone>This interaction is no longer pending (HTTP 409). Its latest state is shown.</p>{/if}
  {#if err && !unknown}<p class="note bad slim" role="alert" data-row-error data-ia-error>Not sent: {err}</p>
  {:else if err && pending}<div class="note warn slim stack tight" role="alert" data-row-error data-ia-error data-ia-unknown>
    <p><b>Result not known.</b> {err}</p>
    <p>{#if loadErr || absent}The state of this request could not be read. {loadErr}{:else}The controller still shows this request as waiting.{/if} {kind === 'secret' ? 'The secret was removed from the field. Check the state before you enter it again.' : 'Your answer is still here. Check the state before you send it again.'}</p>
    <div><button type="button" class="btn small" onclick={load}>Check the state</button></div>
  </div>{/if}
</div>
