<script>
  // The chat composer: one box with the + menu, a text area that grows with its text, and the actions (Send, or Stop and Queue during a run), and
  // one small line below it (picker and meter snippets of the page). File upload (picker, drag and drop, pasted images) goes through
  // POST /api/chat/attachments. It has /command, $skill and @tool completion, and send and history keys. Everything that comes and goes sits above
  // the box, so the actions and the line keep their place.
  // Uploads need a recorded session (the endpoint stores files per session id; an id is never typed or invented). The controller never returns stored bytes,
  // so an attachment preview uses the bytes this page still holds. Command previews show unexpanded templates from the controller.
  // M7.32: chips are sent as attachment_ids (serializeInput removes them from the text); the controller tells the model about the files itself.
  import {tick, untrack} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import InfoNote from './InfoNote.svelte';
  import Dialog from './Dialog.svelte';
  import ChatPop from './ChatPop.svelte';
  import {ui, need, cardChoices, projectRows} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const opNeed = $derived(need('POST', '/chat'));
  import {api, post, del, enc, outcomeUnknown} from '../lib/api.js';
  import {humanSize, relTime, cardOptions, filterOptions, redactText, shortId} from '../lib/format.js';
  import {tokenAt, suggest, applySuggestion, commandWithArguments, commandHint} from '../lib/orchestrator.js';
  import {activeSkills, dropSkill} from '../lib/context.js';
  import {MAX_LABEL, fileProblem, officeKind, imageFileName, isImage, tokenFor, chipsInText, removeToken, insertToken, serializeInput, pickerStep, pickerAccept, pushHistory, historyKey, recall, joinAbs, isAbs, cardRef} from '../lib/attachments.js';
  import {composerAction} from '../lib/steering.js';
  import PendingQueue from './PendingQueue.svelte';

  let {text = $bindable(''), draft = null, unrecorded = null, sid = '', project = '', historyScope, commands = null, skills = null, tools = null, sending = false,
    onsend, onslash, onstart, cmdErr = '', cmdLoading = false, skillErr = '', toolErr = '', streaming = false, onstop, picker, meter,
    agents = [], stopping = false, locked = '', specialist = '', guidanceSession = '', queueRevision = 0, oninject, jump = null,
    acp = false, mini = false, sendDisabled = false} = $props();
  let injecting = $state(false);

  let caret = $state(0), dismissed = $state(false), active = $state(0), area = $state(), fileInput = $state();
  let chips = $state([]), undo = $state(null), records = $state(null), recErr = $state(''), uploading = $state([]), uploadErr = $state(''), dragOver = $state(false);
  let menu = $state(false), menuEl = $state(), plus = $state(), preview = $state(null), office = $state(null), refKind = $state(''), refList = $state(null), refErr = $state('');
  let hist = $state({index: null, draft: ''}), refQ = $state('');
  const local = new Map();
  const uid = Math.random().toString(36).slice(2, 7);

  const invokedCommand = $derived(acp ? null : commandWithArguments(text, commands));
  const token = $derived(acp || streaming || dismissed || ['project', 'global'].includes(invokedCommand?.source) ? null : tokenAt(text, caret));
  const items = $derived(suggest(token, commands ?? [], skills ?? [], token?.kind === 'command' && !token.query ? Infinity : 8, tools ?? [], agents ?? []));
  const open = $derived(items.length > 0);
  const slashDraft = $derived(text.trimStart().startsWith('/'));
  // A queued or steered message is not a command, so a run shows no command help. The box then keeps its place while the operator types.
  const hint = $derived(acp || streaming ? '' : commandHint(text, commands));
  const previewItem = $derived(items[active] ?? invokedCommand);
  const previewCommand = $derived(
    !streaming && ['project', 'global'].includes(previewItem?.source) && !previewItem.conflict ? previewItem.name : ''
  );
  let previewOpen = $state(false), template = $state(null), templateError = $state('');
  $effect(() => { if (!previewCommand) previewOpen = false; });
  $effect(() => {
    if (!previewOpen || !previewCommand) return;
    const name = previewCommand, p = project;
    let current = true;
    template = null; templateError = '';
    api(`/commands/${enc(name.slice(1))}?project=${enc(p)}`).then(r => {
      if (!current) return;
      if (typeof r?.body !== 'string') throw new Error('Unexpected command template.');
      template = r.body;
    }).catch(e => { if (current) templateError = e.message; });
    return () => { current = false; };
  });
  const live = $derived(chipsInText(text, chips));
  let draftState = $state(''), epoch = 0, edits = 0;
  $effect(() => {
    const session = sid, current = draft, visit = ++epoch;
    hist = {index: null, draft: ''}; draftState = '';
    // Without a session the text is only in this tab's memory (unrecordedText in chatDraft.js).
    text = current?.text ?? unrecorded?.text ?? '';
    if (!current) return;
    const off = current.subscribe(state => {
      draftState = state;
      if (state === 'restored') text = current.text;
    });
    const rev = current.revision, before = edits;
    void current.load().then(value => {
      if (visit === epoch && before === edits && current.revision === rev && session === sid) text = value;
    });
    const leave = () => { void current.flush(true); };
    const hidden = () => { if (document.visibilityState === 'hidden') leave(); };
    document.addEventListener('visibilitychange', hidden);
    window.addEventListener('pagehide', leave);
    return () => {
      epoch++;
      document.removeEventListener('visibilitychange', hidden);
      window.removeEventListener('pagehide', leave);
      void current.flush();
      off();
    };
  });
  function setText(value) {
    text = value; edits++;
    if (unrecorded) unrecorded.text = value;
    if (!draft || need('PUT', '/sessions/id/draft')) return;
    // Persist only the typed prompt. Inline chip tokens and uploaded records
    // stay in the attachment flow. Preserve indentation and trailing newlines.
    let plain = value;
    for (const chip of chips) while (plain.includes(chip.token)) plain = removeToken(plain, chip.token).text;
    if (plain !== draft.text) draft.edit(plain);
  }
  // 2.11: put the text of an interrupted turn back into the message box. It never sends and never replaces
  // other text: a newer draft, a draft that is still loading or a send in flight wins.
  export function restoreText(value) {
    if (locked || opNeed || !project) return 'locked';
    if (sending || injecting || draftState === 'loading') return 'newer';
    if (text === value) { area?.focus(); return 'same'; }
    if (text.trim() || chips.length) return 'newer';
    dismissed = true; hist = {index: null, draft: ''};
    void put(value, value.length);
    return 'restored';
  }
  export function discardDraft() {
    if (draft && !need('DELETE', '/sessions/id/draft') && (draft.present || draftState === 'loading')) draft.discard();
    clearInput();
  }
  /** Empty the message box only. A saved draft of the session stays on the controller. */
  export function clearInput() {
    if (unrecorded) unrecorded.text = '';
    text = ''; chips = []; undo = null; caret = 0; hist = {index: null, draft: ''}; area?.focus();
  }
  // M7.27: only the skills this message names ($name) show as chips; removing one removes its tokens from the text.
  const usedSkills = $derived(acp ? [] : activeSkills(text, skills ?? []));
  function removeSkill(n) { const next = dropSkill(text, n); put(next, Math.min(area?.selectionStart ?? next.length, next.length)); }
  const dir = $derived(projectRows().rows.find(r => r.id === project)?.directory ?? '');

  async function loadRecords() {
    if (!sid) { records = null; recErr = ''; return; } const id = sid;
    try { const r = await api(`/chat/attachments?session=${enc(id)}`); if (id === sid) { records = r; recErr = ''; } } catch (e) { if (id === sid) recErr = e.message; }
  }
  $effect(() => { sid; untrack(() => { if (!holdBusy) { held = null; holdErr = ''; } }); chips = []; undo = null; uploadErr = ''; local.forEach(v => v.url && URL.revokeObjectURL(v.url)); local.clear(); records = null; loadRecords(); });
  $effect(() => () => local.forEach(v => v.url && URL.revokeObjectURL(v.url)));

  const sync = () => { caret = area?.selectionStart ?? text.length; };
  function oninput() { dismissed = false; active = 0; hist = {index: null, draft: ''}; undo = null; sync(); }
  async function put(next, at) { setText(next); await tick(); area?.focus(); area?.setSelectionRange(at, at); caret = at; }
  export function fillPrompt(prompt) {
    if (locked || sending || streaming || text || opNeed || draftState === 'loading') return;
    dismissed = true; hist = {index: null, draft: ''};
    return put(prompt, prompt.length);
  }

  function accept(i = active) {
    const item = items[i]; if (!item || !token) return;
    const r = applySuggestion(text, token, item); dismissed = false; active = 0; put(r.text, r.caret);
  }
  $effect(() => { if (!acp && project && slashDraft) onslash?.(); });

  // ---- keys ----
  function keydown(e) {
    if (open) {
      const step = pickerStep(e);
      if (step) {
        e.preventDefault(); active = (active + step + items.length) % items.length;
        document.getElementById(`sug-${uid}-${active}`)?.scrollIntoView({block: 'nearest'});
        return;
      }
      if (pickerAccept(e)) { e.preventDefault(); accept(); return; }
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); dismissed = true; return; }
    }
    const h = historyKey(e, area, hist);
    if (h) { const r = recall(ui.chatHistory[historyScope], hist, h, text); if (r.text !== text || r.state !== hist) { e.preventDefault(); hist = r.state; put(r.text, r.text.length); } return; }
    const action = composerAction(e, streaming);
    if (action) { e.preventDefault(); send(action); }
  }

  async function send(action = (streaming ? 'queue' : 'send')) {
    if (sending || injecting || !text.trim() || !project || opNeed || locked || sendDisabled || (acp && held)) return;
    const message = text, visit = epoch, owner = draft, kept = unrecorded;
    // Draft cleanup never runs here for a send: the send handler owns it and
    // only fires after the controller accepted the turn for good. A refused or
    // broken send keeps the draft, so the prompt is never lost.
    const accepted = () => {
      ui.chatHistory[historyScope] = pushHistory(ui.chatHistory[historyScope], message);
      if (kept?.text === message) kept.text = '';
      if (visit !== epoch || text !== message) return false;
      hist = {index: null, draft: ''}; text = ''; caret = 0;
      return true;
    };
    if (action !== 'send') {
      if (!guidanceSession || stopping) return;
      if (live.length) { uploadErr = 'Steer and Queue take text only. Remove the attachments or wait to send.'; return; }
      injecting = true; uploadErr = '';
      const done = owner?.submitting(true);
      try {
        if (await oninject?.(action, message.trim())) {
          // An accepted steer or queue is terminal for this text: clean up now.
          done?.();
          accepted();
        }
      } finally { injecting = false; }
      await tick(); area?.focus();
      return;
    }
    const r = serializeInput(text, chips, records ?? []);
    if (r.missing.length) { uploadErr = `${r.missing.map(c => c.name).join(', ')} is not in the controller's attachment list any more, so it was not sent. Remove it from the message or attach it again.`; return; }
    uploadErr = '';
    // M7.32: the files go as attachment_ids; the text carries no path. The records travel with the turn, so its thumbnails show at once.
    const done = owner?.submitting(mini || acp || r.input !== owner.text || /^[/@]/.test(r.input));
    const ok = await onsend(r.input, {ids: r.ids, records: r.sent}, done);
    if (ok && accepted()) { chips = chips.filter(c => !r.sent.some(x => x.id === c.id)); undo = null; }
    await tick(); area?.focus();
  }

  // ---- upload ----
  const toBase64 = file => new Promise((res, rej) => { const fr = new FileReader(); fr.onerror = () => rej(new Error('The file could not be read.')); fr.onload = () => res(String(fr.result).split(',')[1] ?? ''); fr.readAsDataURL(file); });
  // 2.11: files pasted, dropped or picked before a recorded session exists stay in this tab's memory (never in browser
  // storage) until the operator confirms starting a session for them. Cancel drops them; nothing is uploaded or sent.
  let held = $state.raw(null), holdBusy = $state(false), holdErr = $state(''), holdEl = $state();
  function addFiles(files) {
    if (acp) { uploadErr = 'ACP does not support attachments. No file was uploaded.'; return; }
    uploadErr = ''; const list = [...(files ?? [])];
    if (!list.length) return;
    const queue = []; for (const f of list) { const p = fileProblem(f); if (p) { uploadErr = p; continue; } queue.push(f); }
    if (!sid) {
      if (queue.length) { held = [...(held ?? []).filter(h => !queue.some(f => f.name === h.name && f.size === h.size)), ...queue]; holdErr = ''; tick().then(() => holdEl?.focus()); }
      return;
    }
    attachNow(queue);
  }
  function attachNow(queue) {
    const first = queue.find(f => officeKind(f.name, f.type));
    if (first) { office = {file: first, rest: queue.filter(f => f !== first)}; return; }
    queue.forEach(upload);
  }
  function cancelHeld() { held = null; holdErr = ''; area?.focus(); }
  async function confirmHeld() {
    if (!held || holdBusy || sid) return;
    const files = held;
    holdBusy = true; holdErr = '';
    try {
      const r = await onstart?.();
      if (!r?.id) { holdErr = outcomeUnknown(r?.error) ? `Result not known. ${r.error} Look for the new session in the session list. The files are not uploaded; they stay here until you try again or cancel.` : `No session was started, so nothing was attached: ${r?.error || 'the controller did not answer'}. The files stay here until you try again or cancel.`; return; }
      // The new session reaches this composer as the sid prop; its effects reset the chips and the draft epoch first.
      await tick();
      if (held !== files) return;
      if (sid !== r.id) { holdErr = 'Chat changed to another session before the files could be attached. Nothing was uploaded.'; return; }
      held = null;
      attachNow(files);
    } finally { holdBusy = false; }
  }
  async function upload(file) {
    const key = uid + Math.random(), session = sid, visit = epoch;
    // Start saving the typed prompt before the upload can complete. The
    // attachment token belongs only to this tab, not the restored draft.
    void draft?.flush();
    uploading = [...uploading, {key, name: file.name}];
    try {
      const data = await toBase64(file), mime = file.type || 'application/octet-stream';
      if (visit !== epoch) return;
      const rec = await post('/chat/attachments', {session_id: session, name: file.name || imageFileName(mime), mime, data}, 120000);
      if (visit !== epoch) return;
      local.set(rec.id, {file, url: isImage(mime) ? URL.createObjectURL(file) : ''});
      attach(rec);
      await loadRecords();
    } catch (e) { uploadErr = `${file.name}: ${e.message}`; }
    finally { uploading = uploading.filter(u => u.key !== key); }
  }
  function attach(rec, atCaret = true) {
    const t = tokenFor(rec.name, chips.map(c => c.token)); chips = [...chips.filter(c => c.id !== rec.id), {id: rec.id, token: t, name: rec.name}];
    const r = insertToken(text, t, atCaret ? area?.selectionStart ?? text.length : text.length); put(r.text, r.caret);
  }
  function picked(e) { addFiles(e.currentTarget.files); e.currentTarget.value = ''; }
  function paste(e) {
    const files = [...(e.clipboardData?.files ?? [])]; if (!files.length) return;
    e.preventDefault(); addFiles(files.map(f => (f.name ? f : new File([f], imageFileName(f.type), {type: f.type}))));
  }
  const hasFiles = e => [...(e.dataTransfer?.types ?? [])].includes('Files');
  const dragover = e => { if (!hasFiles(e)) return; e.preventDefault(); dragOver = true; };
  const drop = e => { if (!hasFiles(e)) return; e.preventDefault(); dragOver = false; addFiles(e.dataTransfer.files); };

  // ---- chips ----
  function removeChip(c) { const r = removeToken(text, c.token); undo = {chip: c, at: r.at}; setText(r.text); tick().then(() => area?.focus()); }
  function undoRemove() { if (!undo) return; const r = insertToken(text, undo.chip.token, undo.at); undo = null; put(r.text, r.caret); }
  const record = id => (records ?? []).find(r => r.id === id);
  function show(c) { const rec = record(c.id); preview = {id: c.id, name: c.name, rec, local: local.get(c.id) ?? null, text: null}; const l = local.get(c.id); if (l && /^text\/|json|xml|javascript|yaml|csv|markdown/i.test(l.file.type) || (l && /\.(txt|md|log|json|ya?ml|toml|csv|rs|js|ts|py|sh|css|html)$/i.test(l.file.name))) l.file.slice(0, 4000).text().then(t => { if (preview?.id === c.id) preview = {...preview, text: t}; }); }
  async function removeRecord(rec) {
    try { await del(`/chat/attachments/${enc(rec.id)}`); const c = chips.find(x => x.id === rec.id); if (c) { setText(removeToken(text, c.token).text); chips = chips.filter(x => x.id !== rec.id); } local.get(rec.id)?.url && URL.revokeObjectURL(local.get(rec.id).url); local.delete(rec.id); uploadErr = ''; }
    catch (e) { uploadErr = `${rec.name}: ${e.message}`; }
    await loadRecords();
    // The list goes with its last file: keep the focus in the composer.
    if (!records?.length && !recErr) area?.focus();
  }

  // ---- + menu ----
  function openMenu() { menu = true; tick().then(() => menuEl?.querySelector('[role=menuitem]:not([aria-disabled=true])')?.focus()); }
  function closeMenu(back = true) { menu = asked = false; if (back) plus?.focus(); }
  function menuKey(e, close = closeMenu) {
    const its = [...e.currentTarget.querySelectorAll('[role=menuitem]')], i = its.indexOf(document.activeElement);
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); }
    else if (pickerStep(e)) { e.preventDefault(); its[(i + pickerStep(e) + its.length) % its.length]?.focus(); }
    else if (e.key === 'Home') { e.preventDefault(); its[0]?.focus(); } else if (e.key === 'End') { e.preventDefault(); its.at(-1)?.focus(); }
    else if (e.key === 'Tab') close(false);
  }
  // Discard draft asks once more in its place, so one press never deletes a text.
  let asked = $state(false);
  const canDiscard = $derived(!!sid && !!draft && !locked && !!text && !need('DELETE', '/sessions/id/draft'));
  function discardFromMenu() { if (sending || injecting) return; if (!asked) { asked = true; return; } closeMenu(false); discardDraft(); }

  // ---- Queue and Steer ----
  let ways = $state(false), waysEl = $state(), waysBtn = $state(), plusWrap = $state(), splitWrap = $state();
  const guideOff = $derived(injecting || stopping || !!opNeed || !guidanceSession);
  function openWays() { ways = true; tick().then(() => waysEl?.querySelector('[role=menuitem]')?.focus()); }
  function closeWays(back = true) { ways = false; if (back) waysBtn?.focus(); }
  $effect(() => { if (!streaming || !text.trim() || guideOff) ways = false; });
  $effect(() => {
    if (!menu && !ways) return;
    const outside = e => {
      if (menu && !plusWrap?.contains(e.target)) closeMenu(false);
      if (ways && !splitWrap?.contains(e.target)) closeWays(false);
    };
    window.addEventListener('pointerdown', outside, true);
    return () => window.removeEventListener('pointerdown', outside, true);
  });
  const pickFile = () => { closeMenu(false); fileInput?.click(); };
  async function openRef(kind) {
    closeMenu(false); refKind = kind; refQ = ''; refList = null; refErr = '';
    if (kind === 'file') { try { refList = await api(`/fs/project?project=${enc(project)}&path=`); } catch (e) { refErr = e.message; refList = []; } }
  }
  // A saved draft is the normal case and shows only in the + menu. A row above the box names a draft that is not saved, and the uploads that exist.
  const draftProblem = $derived(!sid || !draft || locked ? '' : draftState === 'loading' ? 'Loading draft…' : draftState === 'local' ? 'Draft storage unavailable. Edits stay in this tab.'
    : text && draft.present && need('PUT', '/sessions/id/draft') ? 'Read-only draft.' : '');
  const uploadsRow = $derived(!!sid && !acp && (!!records?.length || !!recErr));
  const refOptions = $derived(refKind === 'file' ? (refList ?? []).map(e => ({value: e.path, label: e.name, sub: `${e.kind === 'directory' ? 'directory' : humanSize(e.size ?? 0)} | ${joinAbs(dir, e.path)}`})) : cardOptions(cardChoices()));
  const refShown = $derived(filterOptions(refOptions, refQ).slice(0, 40));
  function refKey(e) { if (e.key === 'ArrowDown') { e.preventDefault(); e.currentTarget.closest('.dialog-body').querySelector('.pk-row')?.focus(); } }
  function insertRef(value) {
    let t = ''; if (refKind === 'file') { const e = (refList ?? []).find(x => x.path === value); if (e && isAbs(joinAbs(dir, e.path))) t = joinAbs(dir, e.path); } else { const c = cardChoices().find(x => x.id === value); if (c) t = cardRef(c); }
    refKind = ''; if (!t) return; const r = insertToken(text, t, area?.selectionStart ?? text.length); put(r.text, r.caret);
  }
  // The text area starts with one line and grows with the text, up to six lines (field-sizing in style.css). A browser without field-sizing gets
  // the same from here. width: the lines wrap again when the box or its actions change.
  const grows = typeof CSS === 'undefined' || CSS.supports('field-sizing', 'content');
  let width = $state(0);
  $effect(() => {
    text; width;
    if (grows || !area) return;
    area.style.height = '';
    area.style.height = `${area.scrollHeight}px`;
  });
</script>

{#snippet up()}<svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path d="M8 13V3.5M3.8 7.5 8 3.3l4.2 4.2" fill="none" stroke="currentColor" stroke-width="1.8" /></svg>{/snippet}
{#snippet chevron()}<svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="M2.5 7.5 6 4l3.5 3.5" fill="none" stroke="currentColor" stroke-width="1.6" /></svg>{/snippet}

<form class="composer" class:run={streaming && !mini} class:drag={dragOver} data-draft={draftState || undefined} onsubmit={e => { e.preventDefault(); send(); }} aria-label="Message composer" ondragover={dragover} ondragleave={() => (dragOver = false)} ondrop={drop}>
  {#if jump}<div class="composer-head">{@render jump()}</div>{/if}

  {#if draftProblem || uploadsRow}
    <div class="session-tools">
      {#if draftProblem}<span class="hint xs" role="status" data-draft-status>{draftProblem}</span>{/if}
      {@render uploads()}
    </div>
  {/if}
  {#if live.length || undo}
    <ul class="att-chips plain" aria-label="Attachments in this message">
      {#each live as c (c.id)}
        <li class="att-chip" data-chip={c.name}>
          <button type="button" class="ac-open" onclick={() => show(c)} aria-label="Preview {c.name}"><span class="ac-ico" aria-hidden="true">{isImage(record(c.id)?.mime) ? 'img' : 'file'}</span><span class="ac-n truncate">{c.name}</span>{#if record(c.id)}<span class="faint xs">{humanSize(record(c.id).size)}</span>{/if}</button>
          <button type="button" class="ac-x" onclick={() => removeChip(c)} aria-label="Remove {c.name} from the message">x</button>
        </li>
      {/each}
      {#if undo}<li class="att-undo" role="status"><span class="xs">Removed {undo.chip.name} from the message.</span> <button type="button" class="link xs" onclick={undoRemove}>Undo</button></li>{/if}
    </ul>
  {/if}
  {#if held}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="note info slim stack tight held" role="group" aria-labelledby="held-{uid}" tabindex="-1" bind:this={holdEl} data-held-files
      onkeydown={e => { if (e.key === 'Escape' && !holdBusy) { e.preventDefault(); e.stopPropagation(); cancelHeld(); } }}>
      <b id="held-{uid}">Attach {held.length === 1 ? held[0].name : `${held.length} files`}?</b>
      <p class="xs wrap-any">Files are stored per recorded session, and this chat is not recorded yet. {held.length === 1 ? 'The file waits' : 'The files wait'} in this tab only. Start a session to upload {held.length === 1 ? 'it' : 'them'}. Nothing is sent to the model until you press Send.</p>
      {#if held.length > 1}<ul class="plain xs held-names">{#each held as f, i (i)}<li class="truncate">{f.name} <span class="faint">{humanSize(f.size)}</span></li>{/each}</ul>{/if}
      {#if holdErr}<p class="xs bad-t" role="alert">{holdErr}</p>{/if}
      <div class="cluster">
        <button type="button" class="btn small primary" disabled={acp || holdBusy || !!opNeed || !!locked} aria-busy={holdBusy} onclick={confirmHeld}>{holdBusy ? 'Starting...' : 'Start a session and attach'}</button>
        <button type="button" class="btn small ghost" disabled={holdBusy} onclick={cancelHeld}>Cancel</button>
      </div>
    </div>
  {/if}
  {#if uploading.length}<p class="hint xs" role="status" data-uploading>Uploading {uploading.map(u => u.name).join(', ')}...</p>{/if}

  {#if streaming && guidanceSession}<PendingQueue session={guidanceSession} revision={queueRevision} />{/if}
  {#if usedSkills.length}
    <ul class="skill-chips plain" aria-label="Skills in this message">
      {#each usedSkills as n (n)}<li class="skill-chip" data-active-skill={n}><span class="truncate">${n}</span><button type="button" class="sk-x" onclick={() => removeSkill(n)} aria-label="Remove skill {n} from the message">x</button></li>{/each}
    </ul>
  {/if}
  {#if uploadErr}<p class="note bad" role="alert" data-upload-error>{uploadErr}</p>{/if}
  {#if cmdErr}<p class="hint err">Slash commands could not be loaded, so they are not suggested: {cmdErr}</p>{:else if cmdLoading}<p class="hint xs" role="status">Loading slash commands from the controller...</p>{/if}
  {#if skillErr}<p class="hint err">Skills could not be loaded, so only the built-in skill is suggested: {skillErr}</p>{/if}
  {#if toolErr}<p class="hint err">Tools could not be loaded, so they are not suggested: {toolErr}</p>{/if}
  <div class="c-dock" data-composer-toolbar>
  <div class="composer-box" data-composer-surface>
    {#if open}
      <ul class="suggest" id="sug-{uid}" role="listbox" aria-label={token?.kind === 'command' ? 'Slash commands' : token?.kind === 'tool' ? (items.some(x => x.kind === 'agent') ? 'Agents and tools' : 'Tools') : 'Skills'}>
        {#each items as it, i (it.kind + ':' + it.name)}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <li id="sug-{uid}-{i}" data-sug-kind={it.kind} role="option" aria-selected={i === active} class:on={i === active} onmousedown={e => { e.preventDefault(); accept(i); }}>
            <b>{it.insert}</b>
            {#if it.source === 'project' || it.source === 'global'}<span class="badge plain">{it.source}</span>{/if}
            {#if it.kind === 'agent'}<span class="badge plain" data-sug-agent>agent</span>{:else if token?.kind === 'tool'}<span class="badge plain">tool</span>{/if}
            {#if it.description}<span class="faint xs">{it.description}</span>{/if}
            {#if it.argument_hint}<code class="faint xs">{it.argument_hint}</code>{/if}
            {#if it.conflict}<span class="faint xs">{it.conflict}</span>{/if}
          </li>
        {/each}
      </ul>
    {/if}
    {#if !acp}<div class="plus-wrap" bind:this={plusWrap}>
      <button type="button" class="c-act" bind:this={plus} aria-haspopup="menu" aria-expanded={menu} aria-label="Attach or reference" title="Attach or reference" onclick={() => (menu ? closeMenu() : openMenu())}><svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path d="M8 3v10M3 8h10" stroke="currentColor" stroke-width="1.8" /></svg></button>
      {#if menu}
        <!-- svelte-ignore a11y_interactive_supports_focus -->
        <div class="plus-menu" role="menu" aria-label="Attach or reference" bind:this={menuEl} onkeydown={e => menuKey(e)}>
          <button type="button" role="menuitem" aria-disabled={!sid} tabindex="-1" onclick={() => (sid ? pickFile() : null)}>Attach a local file...<span class="faint xs">up to {MAX_LABEL}; its content may be sent to the providers you configured</span></button>
          <button type="button" role="menuitem" aria-disabled={!dir} tabindex="-1" onclick={() => (dir ? openRef('file') : null)}>Reference a project file...<span class="faint xs">{dir ? 'inserts its absolute path' : 'the project has no directory'}</span></button>
          <button type="button" role="menuitem" aria-disabled={!cardChoices().length} tabindex="-1" onclick={() => (cardChoices().length ? openRef('card') : null)}>Reference a card...<span class="faint xs">{cardChoices().length ? 'inserts its title and short id' : 'the project has no cards'}</span></button>
          {#if canDiscard}<button type="button" role="menuitem" class:ask={asked} aria-disabled={sending || injecting} tabindex="-1" onclick={discardFromMenu}>{asked ? 'Confirm discard' : 'Discard draft'}<span class="faint xs">{asked ? 'deletes the text and its saved copy' : draftState === 'saving' ? 'the draft is being saved' : draft.present ? 'the draft is saved on the controller' : 'clears the message box'}</span></button>{/if}
          {#if !sid}<p class="pm-note xs">Files are stored per recorded session. <button type="button" class="link xs" role="menuitem" tabindex="-1" onclick={() => { closeMenu(false); onstart?.(); }}>Start a recorded session</button></p>{/if}
          <span class="sr" role="status">{asked ? 'Press Confirm discard again to delete this draft.' : ''}</span>
        </div>
      {/if}
      <input type="file" multiple hidden bind:this={fileInput} onchange={picked} aria-label="Choose files to attach" data-file-input>
    </div>{/if}
    <label class="field"><span class="sr">Message to the orchestrator</span>
      <textarea id="message-{uid}" bind:this={area} bind:clientWidth={width} bind:value={() => text, setText} rows="1" role="combobox" aria-label={acp ? 'ACP prompt' : 'Message to the orchestrator'} aria-autocomplete="list" aria-expanded={open} aria-controls={open ? `sug-${uid}` : undefined}
        aria-describedby={hint ? `command-hint-${uid}` : undefined}
        aria-activedescendant={open ? `sug-${uid}-${active}` : undefined} aria-haspopup="listbox" spellcheck="false"
        disabled={!!locked} placeholder={locked || (acp ? 'Message the ACP agent' : specialist ? `Message ${specialist}` : 'Message the orchestrator or type /')} oninput={oninput} onkeydown={keydown} onkeyup={sync} onclick={sync} onselect={sync} onpaste={paste}></textarea></label>
    <div class="c-acts" data-composer-actions>
      <RoleNeed need={opNeed} what={streaming ? 'Guide or stop the run' : 'Send'} />
      {#if streaming}
        {#if text.trim()}
          <span class="c-split" bind:this={splitWrap} onfocusout={e => { if (ways && e.relatedTarget && !e.currentTarget.contains(e.relatedTarget)) closeWays(false); }}>
            <button type="button" class="c-act c-queue" data-queue disabled={guideOff} title="Queue: send this message after the current work (Enter)" onclick={() => send('queue')}><span class="c-queue-t">Queue</span>{@render up()}</button>
            <button type="button" class="c-act c-more" data-queue-more bind:this={waysBtn} disabled={guideOff} aria-haspopup="menu" aria-expanded={ways} aria-label="Other ways to send" title="Other ways to send" onclick={() => (ways ? closeWays() : openWays())}>{@render chevron()}</button>
            {#if ways}
              <!-- svelte-ignore a11y_interactive_supports_focus -->
              <div class="plus-menu" role="menu" aria-label="Other ways to send" bind:this={waysEl} onkeydown={e => menuKey(e, closeWays)}>
                <button type="button" role="menuitem" tabindex="-1" data-steer onclick={() => { closeWays(false); send('steer'); }}>Steer<span class="faint xs">interrupts the run with this message (Ctrl+Enter)</span></button>
              </div>
            {/if}
          </span>
        {/if}
        <button type="button" class="c-act danger" data-stop disabled={stopping || !!opNeed} aria-busy={stopping} title={stopping ? 'The run stops' : 'Stop the run'} onclick={() => { onstop?.(); area?.focus(); }}>
          {#if stopping}<span class="spin" aria-hidden="true"></span>{:else}<svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><rect x="3.5" y="3.5" width="9" height="9" rx="1.5" fill="currentColor" /></svg>{/if}<span class="sr">{stopping ? 'Stopping...' : 'Stop'}</span></button>
      {:else}<button class="c-act primary" disabled={sending || sendDisabled || (acp && !!held) || !text.trim() || !!opNeed || !!locked} aria-busy={sending} title="Send (Enter)">
          {#if sending}<span class="spin" aria-hidden="true"></span>{:else}{@render up()}{/if}<span class="sr">{sending ? 'Sending...' : 'Send'}</span></button>{/if}
    </div>
    {#if dragOver}<div class="drop-hint" aria-hidden="true">Drop files to attach</div>{/if}
  </div>
  {#if hint || previewCommand}
    <div class="c-cmd">
      {#if previewCommand}
        {#key `${project}/${previewCommand}`}
          <ChatPop bind:open={previewOpen} label="Template for {previewCommand}" btnLabel="Preview {previewCommand}">
            {#snippet button()}Preview template{/snippet}
            <button class="btn small ghost" type="button" aria-label="Close template preview" onclick={() => (previewOpen = false)}>Close</button>
            {#if templateError}<p class="note bad" role="alert">{templateError}</p>
            {:else if template === null}<p class="hint xs" role="status">Loading template...</p>
            {:else}<pre class="md-plain command-template">{template}</pre>{/if}
          </ChatPop>
        {/key}
      {/if}
      {#if hint}<p id="command-hint-{uid}" class="command-hint hint xs wrap-any" data-command-hint>{hint}</p>{/if}
    </div>
  {/if}
  <div class="c-line" data-composer-line>{@render picker?.()}{@render meter?.()}</div>
  </div>
</form>

{#snippet uploads()}
      {#if uploadsRow}<details class="up-list">
        <summary>Uploads<span class="sr"> in this session</span> {#if records}<span class="count">{records.length}</span>{/if}</summary>
        {#if recErr}<p class="note bad" role="alert">The attachment list could not be read: {recErr}</p>
        {:else if !records}<p class="hint xs">Loading...</p>
        {:else if !records.length}<p class="hint xs">Nothing uploaded in this session.</p>
        {:else}
          <ul class="plain stack tight" aria-label="Uploaded files">
            {#each records as r (r.id)}
              <li class="item-card up-item" data-attachment={r.name}>
                <div class="between"><b class="truncate">{r.name}</b><span class="faint xs">{humanSize(r.size)} | {r.mime} | <time datetime={r.created_at}>{relTime(r.created_at, ui.now)}</time></span></div>
                <p class="xs faint wrap-any">sha256 <code>{r.sha256.slice(0, 12)}</code> | stored on the controller host at <code>{r.path}</code></p>
                <div class="cluster"><button type="button" class="btn small" onclick={() => attach(r, false)} aria-label="Insert {r.name} into the message">Insert</button>
                  <button type="button" class="btn small" onclick={() => show({id: r.id, name: r.name})} aria-label="Details of {r.name}">Details</button>
                  <ConfirmButton small label="Delete" confirmLabel="Confirm delete" onconfirm={() => removeRecord(r)} /></div>
              </li>
            {/each}
          </ul>
        {/if}
      </details>{/if}
{/snippet}

{#if preview}
  <Dialog title="Attachment: {preview.name}" onclose={() => (preview = null)} label="Close the attachment preview">
    {@const rec = preview.rec ?? record(preview.id)}
    {#if rec}<dl class="kv small-kv" data-preview-meta><dt>Name</dt><dd>{rec.name}</dd><dt>Type</dt><dd>{rec.mime}</dd><dt>Size</dt><dd>{humanSize(rec.size)} ({rec.size} bytes)</dd><dt>SHA-256</dt><dd><code class="wrap-any">{rec.sha256}</code></dd><dt>Stored at</dt><dd><code class="wrap-any">{rec.path}</code> <span class="faint xs">on the controller host</span></dd></dl>
    {:else}<p class="note warn">This attachment is not in the controller's list any more.</p>{/if}
    {#if preview.local?.url}<img class="att-img" src={preview.local.url} alt="Preview of {preview.name}">
    {:else if preview.text !== null && preview.local}<pre class="md-plain" aria-label="First 4000 characters of {preview.name}">{redactText(preview.text)}</pre>
    {:else}<p class="hint" data-no-preview>{preview.local ? 'No preview is shown for this type of file.' : 'The controller does not return stored bytes, so there is no content preview after the page was reloaded.'}</p>{/if}
  </Dialog>
{/if}

<style>
  .session-tools { display: flex; align-items: center; flex-wrap: wrap; gap: var(--gap-in); }
  .session-tools details { min-width: 0; }
  .session-tools details[open] { flex-basis: 100%; }
  .session-tools summary { padding-block: var(--s-1); }
  .c-cmd { display: flex; flex-wrap: wrap; align-items: center; gap: var(--s-1) var(--s-2); padding-top: var(--s-1); }
  .command-hint { flex: 1 1 12rem; margin: 0; }
  .plus-menu .ask { color: var(--bad); }
  .held { margin: 0; }
  .held-names { margin: 0; max-height: 6.5em; overflow: auto; }
  /* A short phone during a run: the composer stays above the footer, so Queue and Stop are always in view. */
  @media (max-width: 760px) and (max-height: 600px) {
    .composer.run { position: sticky; bottom: var(--foot-h); }
  }
  .command-template { max-height: 240px; overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere; }
</style>

{#if office}
  <Dialog title="Attach {office.file.name}" onclose={() => (office = null)} label="Cancel attaching this document">
    {@const k = officeKind(office.file.name, office.file.type)}
    <p><b>{k?.label ?? 'Document'}</b>, {humanSize(office.file.size)}. Choose what to attach.</p>
    <div class="item-card"><b>Attach the original</b><p class="xs">Uploads the file as it is. The controller stores the bytes. A model can only use it if a tool or the provider can read this format.</p>
      <button type="button" class="btn primary small" data-autofocus onclick={() => { const o = office; office = null; upload(o.file); o.rest.forEach(upload); }}>Attach original</button></div>
    <div class="item-card"><b>Convert to text</b><p class="xs" data-no-convert>Not available. This page cannot extract text from {k?.label ?? 'this document'}, and the controller has no converter, so nothing would be produced. Only the original can be attached.</p>
      <button type="button" class="btn small" disabled>Convert to text</button></div>
  </Dialog>
{/if}

{#if refKind}
  <Dialog title={refKind === 'file' ? 'Reference a project file' : 'Reference a card'} onclose={() => (refKind = '')} label="Close the reference picker">
    {#if refErr}<p class="note bad" role="alert">The project files could not be listed: {refErr}</p>{/if}
    <label class="field"><span>{refKind === 'file' ? 'Search the project root' : 'Search cards'}</span><input data-autofocus bind:value={refQ} autocomplete="off" spellcheck="false" onkeydown={refKey}></label>
    <p class="hint xs">{refKind === 'file' ? 'Top level of the project directory.' : 'Cards of this project.'}<InfoNote topic="references">{refKind === 'file' ? 'Lists the top level of the project directory. The text inserted is the absolute path on the controller host.' : 'Inserts the card title and its short id.'}</InfoNote></p>
    {#if refKind === 'file' && refList === null && !refErr}<p class="hint">Loading...</p>
    {:else if !refShown.length}<p class="hint">{refOptions.length ? 'Nothing matches.' : refKind === 'file' ? 'The project root has no entries.' : 'This project has no cards.'}</p>
    {:else}<ul class="plain pk-list" aria-label={refKind === 'file' ? 'Project files' : 'Cards'}>
      {#each refShown as o, i (o.value)}<li><button type="button" class="pk-row" data-ref={o.label} onclick={() => insertRef(o.value)}><span class="grow"><span class="truncate block">{o.label}</span><span class="faint xs truncate block">{o.sub}</span></span></button></li>{/each}
    </ul>{/if}
  </Dialog>
{/if}
