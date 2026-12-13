<script>
  import StateArt from './StateArt.svelte';
  // Notifications: records the controller leaves when a run finishes, blocks, fails or asks a question (GET /api/notifications, POST /api/notifications/:id/read).
  import PushSettings from './PushSettings.svelte';
  import InfoNote from './InfoNote.svelte';
  import {ui, submit, selectCard} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {relTime, clock, redactText, shortId} from '../lib/format.js';
  import {noteTone, notificationPageQuery, notificationCountQuery, NOTE_PAGE, sortNotes} from '../lib/settings.js';

  let {onunread} = $props();
  let unread = $state(false), list = $state(null), err = $state(''), actionErr = $state('');
  // 6.04: cursor is the exclusive "at|id" continuation of the last loaded row; null starts
  // at page one. Refresh replaces page one; Load older appends; a failed older page keeps
  // the rows already loaded so the reader can retry.
  let cursor = $state(null), older = $state(false), more = $state(false);
  let token = 0;
  async function load(append = false) {
    const my = ++token; err = '';
    try {
      const r = await api('/notifications' + notificationPageQuery(unread, append ? cursor : null));
      if (my !== token) return;
      list = append ? [...(list ?? []), ...r] : r;
      const last = r[r.length - 1];
      cursor = r.length && last ? `${last.at}|${last.id}` : null;
      older = r.length === NOTE_PAGE;
      void countUnread(my);
    } catch (e) { if (my === token) { err = e.message; if (!append) list = null; } }
  }
  // 6.04: the nav shows how many are unread whatever the filter is; the controller answers
  // the exact unread count so no page of rows is downloaded just to count it.
  async function countUnread(my) {
    try { const r = await api('/notifications' + notificationCountQuery(true)); if (my === token) onunread?.(Number.isInteger(r?.count) ? r.count : null); }
    catch { if (my === token) onunread?.(null); }
  }
  const loadOlder = async () => { more = true; try { await load(true); } finally { more = false; } };
  // 3.09: the effect also runs when the panel mounts, so it is the only first read (an onMount read doubled the list and the count).
  $effect(() => { unread; list = null; cursor = null; older = false; load(false); });
  const rows = $derived(sortNotes(list));
  const missing = $derived(err && /\(404\)/.test(err));
  const known = id => !!id && (ui.cardList ?? []).some(c => c.id === id);
  const markRead = n => { actionErr = ''; return submit(async () => { await post(`/notifications/${enc(n.id)}/read`, {}); await load(); }, 'Marked read.', n.title).then(ok => { if (!ok) actionErr = ui.failure; return ok; }); };
  const openCard = id => { ui.view = 'board'; selectCard(id); };
  // SH-10: the controller writes full IDs into the text. Show a loaded card by its title and any other ID in its short form; the full text stays in the tooltip.
  const FULL_ID = /\b(card|attempt|run|ses|prj)-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/g;
  const readable = text => text.replace(FULL_ID, id => { const c = id.startsWith('card-') && (ui.cardList ?? []).find(x => x.id === id); return c ? `"${c.title}"` : shortId(id); });
</script>

<section class="panel" aria-labelledby="nt-h">
  <header><h2 id="nt-h">Notifications {#if list}<span class="count" data-count>{list.length}</span>{/if}</h2>
    <div class="cluster"><label class="check"><input type="checkbox" bind:checked={unread}> Unread only</label><button class="btn small" onclick={() => load(false)}>Refresh</button></div></header>
  <div class="body">
    {#key ui.auth.principal?.id}<PushSettings />{/key}
    <p class="hint">Marking one read changes no card.<InfoNote topic="notifications">The controller leaves notifications for card runs and linked forge items. Marking one read only records that you saw it. Nothing on this page changes a card.</InfoNote></p>
    {#if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-note-error>{missing ? 'This controller has no notification endpoint (HTTP 404). ' : 'Notifications could not be read. '}{err}</p>{/if}
    {#if list}
      {#if !rows.length}<div class="empty left" data-empty><StateArt name={unread ? 'complete' : 'inbox'} /><h3>{unread ? 'Nothing unread' : 'No notifications'}</h3><p>{unread ? 'Every notification has been read. Clear Unread only to see them all.' : 'A run that finishes, blocks, fails or asks a question will leave one here.'}</p></div>
      {:else}
        <ul class="plain divided-list" aria-label="Notifications, newest first">
        {#each rows as n (n.id)}
          <li class="item-card" class:unread={!n.read} data-note={n.id} data-read={String(n.read)} data-kind={n.kind}>
            <div class="between"><b data-note-title>{redactText(n.title)}</b>
              <span class="badges"><span class="badge" data-tone={noteTone(n.kind)}><span class="shape" aria-hidden="true"></span>{n.kind}</span>
                <span class="badge" data-tone={n.read ? 'unknown' : 'accent'} data-read-state><span class="shape" aria-hidden="true"></span>{n.read ? 'read' : 'unread'}</span></span></div>
            {#if n.body}<p class="pre-wrap" data-note-body title={redactText(n.body)}>{readable(redactText(n.body))}</p>{/if}
            <p class="xs faint"><time datetime={n.at} title={clock(n.at)}>{relTime(n.at, ui.now)}</time>{#if n.card_id}{' '}| card <code>{shortId(n.card_id)}</code>{/if}{#if n.session_id}{' '}| session <code>{shortId(n.session_id)}</code>{/if}</p>
            <div class="cluster row-acts">
              {#if !n.read}<button class="btn small" disabled={ui.busy} onclick={() => markRead(n)} aria-label="Mark {redactText(n.title)} as read">Mark read</button>{/if}
              {#if known(n.card_id)}<button class="btn small" onclick={() => openCard(n.card_id)}>Open the card</button>{/if}
            </div>
          </li>
        {/each}
      </ul>
      {#if older}<div class="cluster" style="margin-top: var(--s-3)"><button class="btn small" disabled={more} onclick={loadOlder}>{more ? 'Loading...' : 'Load older notifications'}</button><span class="xs faint">The controller keeps the rest of the history.</span></div>{/if}
      {/if}
    {:else if !err}<p class="hint">Loading notifications...</p>{/if}
    {#if actionErr}<p class="note bad" role="alert" data-note-action-error>{actionErr}</p>{/if}
  </div>
</section>
