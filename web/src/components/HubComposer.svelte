<script>
  import {onMount, tick} from 'svelte';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import Combo from './Combo.svelte';
  import {api} from '../lib/api.js';
  import {submit, isBusy, ui} from '../lib/store.svelte.js';
  import {subjectOf} from '../lib/messages.js';
  import {redactText} from '../lib/format.js';
  import {fmtBytes} from '../lib/workstations.js';

  let {project, direct, room, roomKey, stale, names, cards, sessions, reply = $bindable(), refresh} = $props();
  let area, files, body = $state(''), selected = $state([]), card = $state(''), session = $state('');
  let error = $state(''), sent = $state(''), sending = $state(false), cursor = $state(null), active = $state(0);
  const prefix = $derived(cursor === null || direct ? null : body.slice(0, cursor).match(/(?:^|\s)@([^\s@]*)$/)?.[1]);
  const choices = $derived(prefix == null ? [] : names.filter(n => n.toLowerCase().startsWith(prefix.toLowerCase())).slice(0, 8));
  // Match complete, known handles only. An edit or deletion also updates the wake preview.
  const mentions = $derived(direct ? [] : names.filter(name =>
    new RegExp(`(?:^|\\s)@${name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?=$|\\s|[,:;!?)]|\\.(?:\\s|$))`, 'u').test(body)));
  function update() { cursor = area.selectionStart; active = 0; }
  function insert(name) {
    const text = `${name} `;
    const pos = cursor - prefix.length;
    body = body.slice(0, pos) + text + body.slice(cursor);
    cursor = null;
    tick().then(() => { area.focus(); area.setSelectionRange(pos + text.length, pos + text.length); });
  }
  function key(e) {
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && !choices.length) {
      if (!stale && !busy && body.trim()) { e.preventDefault(); send(e); }
      return;
    }
    if (e.isComposing || !choices.length) return;
    if (e.key === 'Escape') cursor = null;
    else if (e.key === 'Enter') insert(choices[active] ?? choices[0]);
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') active = (active + (e.key === 'ArrowUp' ? -1 : 1) + choices.length) % choices.length;
    else return;
    e.preventDefault(); e.stopPropagation();
  }
  // 1.06: one send per room at a time. The key is scoped to this project and room, so a send elsewhere does not block it.
  const sendKey = $derived(`messages:send:${project}:${direct ? 'agent' : 'channel'}:${roomKey ?? room}`);
  const busy = $derived(isBusy(sendKey));
  let mounted = false;
  const draft = {
    scope: 'view', get label() { return `message to ${direct ? '@' : '#'}${room}`; },
    dirty: () => !sending && !!(body || selected.length || card || session || reply),
    discard: () => { body = card = session = ''; selected = []; files.value = ''; reply = cursor = null; }
  };
  onMount(() => {
    mounted = true;
    const unregister = registerDraft(draft);
    return () => { mounted = false; unregister(); };
  });
  export function mayLeave() { return allowDiscard(draft); }
  async function send(e) {
    e.preventDefault();
    const key = sendKey;
    if (stale || !body.trim() || isBusy(key)) return;
    error = sent = ''; sending = true;
    const meta = {project, body: body.trim(), ...(direct ? {recipient: room} : {channel: room, room_key: roomKey, mentions})};
    if (reply) meta.reply_to = reply.id;
    if (card) meta.card = card;
    if (session) meta.session = session;
    const form = new FormData();
    form.append('metadata', JSON.stringify(meta));
    for (const file of selected) form.append('files', file, file.name);
    let failure = 'A message to this room is still sending. Wait for it to finish.';
    const ok = await submit(async () => {
      failure = '';
      let result;
      try { result = await api('/messages', {method: 'POST', body: form, timeout: 600000}); }
      catch (err) { failure = err.message; throw err; }
      if (!mounted) return;
      const id = result?.id ?? result;
      sent = `Message${Number.isInteger(id) ? ` #${id}` : ''} sent.`;
      body = card = session = ''; selected = []; files.value = ''; reply = cursor = null;
      await refresh();
    }, 'Message sent.', room, {key, label: `Sending message to ${direct ? room : `#${room}`}`});
    if (!ok) error = failure;
    sending = false;
  }
</script>

<form class="stack tight cv-compose" aria-label="Write to {room}" onsubmit={send}>
  {#if reply}
    <div class="between hint"><span>Replying to {reply.sender}: {redactText(subjectOf(reply.body))}</span>
      <button type="button" class="link" disabled={sending} onclick={() => reply = null}>Cancel reply</button>
    </div>
  {/if}
  <textarea id="hub-body" aria-label="Message" rows="3" bind:this={area} bind:value={body} disabled={sending}
    placeholder={direct ? `Message ${room}` : `Message #${room} · type @ to mention a member`}
    role="combobox" aria-autocomplete="list" aria-expanded={!!choices.length} aria-controls={choices.length ? 'hub-options' : undefined}
    aria-activedescendant={choices[active] ? `hub-option-${active}` : undefined}
    oninput={update} onclick={update} onkeydown={key} onblur={() => cursor = null}
    onkeyup={e => { if (['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) update(); }}></textarea>
  {#if choices.length}
    <div id="hub-options" class="cluster" role="listbox" aria-label="Mention a member">
      {#each choices as name, i}
        <button type="button" class="btn small" class:primary={active === i} role="option" aria-selected={active === i} tabindex="-1"
          id="hub-option-{i}" onmousedown={e => e.preventDefault()} onclick={() => insert(name)}>@{name}</button>
      {/each}
    </div>
  {/if}
  {#if !direct}<p class="hint">{mentions.length ? `Wakes ${mentions.join(', ')}.` : 'No agents will wake.'}</p>{/if}
  <details>
    <summary>Link work{card || session ? ' · linked' : ''}</summary>
    <div class="stack tight">
      <Combo label="Card" options={cards} bind:value={card} clearable disabled={sending} error={ui.cardsError} empty="No cards available." placeholder="Search cards" />
      <Combo label="Session" options={sessions} bind:value={session} clearable disabled={sending} error={ui.sessionsError} empty="No sessions available." placeholder="Search sessions" />
    </div>
  </details>
  <input hidden type="file" multiple aria-label="Files to transfer" bind:this={files} onchange={() => selected = [...files.files]} disabled={sending}>
  {#if selected.length}
    <ul class="plain hint">{#each selected as file}<li>{file.name} · {fmtBytes(file.size)}</li>{/each}</ul>
    <button class="link" type="button" disabled={sending} onclick={() => { selected = []; files.value = ''; }}>Clear files</button>
  {/if}
  <div class="between">
    <button class="btn" type="button" disabled={sending} onclick={() => files.click()}>Add files</button>
    <button class="btn primary" disabled={stale || busy || !body.trim()}>{sending ? 'Sending…' : reply ? 'Send reply' : 'Send message'}</button>
  </div>
  {#if selected.length && !body.trim()}<p class="hint">Write a message to send files.</p>{/if}
  {#if stale}<p class="hint">Draft for {direct ? '@' : '#'}{room}. Retry the hub to check the destination before sending.</p>{/if}
  {#if error}<p role="alert" class="note bad">{error}</p>{:else if sent}<p role="status" class="hint">{sent}</p>{/if}
</form>

<style>
  summary { cursor: pointer; color: var(--accent); font-size: var(--fs-sm); }
  textarea { width: 100%; }
  textarea::placeholder { color: var(--text-2); }
</style>
