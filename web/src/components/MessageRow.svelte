<script>
  // One agent message as a conversation line (M775): in the chat stream, recorded chats, card and session transcripts and the Conversations view.
  // The header says who wrote to whom (`sender → recipients` or `→ #channel`), the id, the time when known and, for a sent message, the read
  // state (✓ delivered, ✓✓ read; the readers are in a popup). The text is sanitised Markdown clamped to six lines. Files are chips with the size
  // and a download link; a received file also shows the inbox path it was delivered to. Sent and received lines differ in tint, bar and label.
  import Markdown from './Markdown.svelte';
  import InfoNote from './InfoNote.svelte';
  import {routeText, readState, readText, readerText, deliveredPath} from '../lib/messages.js';
  import {fmtBytes} from '../lib/workstations.js';
  import {relTime, clock, redactText} from '../lib/format.js';
  import {toolExact} from '../lib/tool-text.js';
  import {enc, apiUrl} from '../lib/api.js';
  import {ui} from '../lib/store.svelte.js';
  /** msg: messageOf(); readBy: [{address, readAt}] when loaded; onreply(msg) shows a Reply button; ongoto(id) handles "reply to #id". */
  let {msg, readBy = undefined, onreply = null, ongoto = null, depth = 0, selected = false, toolPreview = false, delivery = ''} = $props();
  const label = (s, mask = false) => toolPreview ? toolExact(redactText(s)) : mask ? redactText(s) : s;
  const sent = $derived(msg.direction === 'sent');
  const r = $derived(readState(readBy ?? msg.readBy ?? undefined, msg.recipients));
  const to = $derived(msg.channel ? `#${msg.channel}` : msg.recipients.join(', ') || 'no recipient');
  const name = $derived(`Message #${msg.id}, ${sent ? 'sent' : 'received'}, ${routeText(msg)}`);
  let box = $state(), more = $state(false), over = $state(false);
  $effect(() => {
    if (!box || typeof ResizeObserver === 'undefined') return;
    const check = () => { if (!more) over = box.scrollHeight > box.clientHeight + 2; };
    const ro = new ResizeObserver(check); ro.observe(box); check();
    return () => ro.disconnect();
  });
  function goto() {
    const id = msg.replyTo;
    if (ongoto) return ongoto(id);
    const el = document.querySelector(`[data-msg-id="${id}"]`);
    if (el) { el.scrollIntoView({block: 'center'}); el.focus({preventScroll: true}); return; }
    // Not on this page: open its thread in Conversations.
    ui.convoFocus = id; ui.view = 'conversations';
  }
</script>

<article class="msgl" data-msg-id={msg.id} data-direction={msg.direction} data-depth={depth || undefined} data-selected={selected ? 'true' : undefined} aria-label={label(name)} tabindex="-1">
  <div class="msgl-h">
    <span class="msgl-dir" data-msg-dir><span aria-hidden="true">{sent ? '\u2197' : '\u2199'}</span> {sent ? 'sent' : 'received'}</span>
    <span class="msgl-route" data-msg-route>{#if msg.channel}<b>{label(msg.sender || 'unknown sender', true)}</b> <span aria-hidden="true">→</span><span class="sr">to channel</span> <b class="msgl-ch">#{label(msg.channel, true)}</b>{:else}<b>{label(msg.sender || 'unknown sender', true)}</b> <span aria-hidden="true">→</span><span class="sr">to</span> <span class="msgl-to">{label(to, true)}</span>{/if}</span>
    <code class="faint xs" data-msg-id-label>#{msg.id}</code>
    {#if msg.at}<time class="faint xs" datetime={msg.at} title={clock(msg.at)}>{relTime(msg.at, ui.now)}</time>{/if}
    {#if delivery}<span class="hint xs">Delivery: {delivery}</span>{/if}
    {#if (sent || Array.isArray(readBy ?? msg.readBy)) && (!delivery || r.readers.length)}
      {#if r.state === 'read' || r.state === 'partial'}
        <InfoNote topic="who read message #{msg.id}" triggerLabel="{readText(r)}. Show who read message #{msg.id}" btnClass="msgl-read-btn" data-msg-readers>
          {#snippet trigger()}<span class="msgl-read" data-read={r.state}>{readText(r)}</span>{/snippet}
          {#each r.readers as x, k (x.address)}{k ? '; ' : ''}<span data-reader={x.address}>{label(readerText(x, clock))}</span>{/each}{#if r.unread.length}; not read yet: {label(r.unread.join(', '))}{/if}.
        </InfoNote>
      {:else}<span class="msgl-read" data-read={r.state} title={r.state === 'unknown' ? 'The controller stored and delivered this message. Read state is not loaded here.' : 'Delivered; nobody has read it yet.'}>{readText(r)}</span>{/if}
    {/if}
  </div>
  {#if msg.replyTo !== null}<button type="button" class="link xs msgl-reply" data-reply-to={msg.replyTo} onclick={goto}>↳ reply to #{msg.replyTo}</button>{/if}
  {#if msg.body}
    <div class="msgl-body" class:clamp={!more} bind:this={box} data-msg-body><Markdown text={msg.body} {toolPreview} compact label="message #{msg.id}" /></div>
    {#if over || more}<button type="button" class="link xs msgl-more" aria-expanded={more} data-msg-more onclick={() => (more = !more)}>{more ? 'less' : 'more'}</button>{/if}
  {:else if !msg.files.length}<p class="hint xs">No text.</p>{/if}
  {#if msg.files.length}
    <ul class="plain msgl-files" aria-label="Files of message #{msg.id}">
      {#each msg.files as f, k (f.transferId || f.name + k)}
        {@const path = sent ? '' : deliveredPath(msg, f, k)}
        <li class="msgl-file" data-msg-file={f.name}>
          {#if f.transferId}<a href={apiUrl(`/transfers/${enc(f.transferId)}/content`)} download={f.name} aria-label="Download {label(f.name)}, {fmtBytes(f.size)}">{label(f.name)}</a>{:else}<span>{label(f.name)}</span>{/if}
          <span class="faint xs num">{fmtBytes(f.size)}</span>
          {#if path}<code class="xs msgl-path" title="Delivered to the recipient's inbox" data-inbox-path>{label(path)}</code>{/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#if onreply}<div class="msgl-acts"><button type="button" class="btn small ghost" data-msg-reply onclick={() => onreply(msg)} aria-label="Reply to message #{msg.id} from {msg.sender}">Reply</button></div>{/if}
</article>
