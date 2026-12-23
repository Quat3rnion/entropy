<script>
  import {untrack} from 'svelte';
  import {api, enc, post} from '../lib/api.js';
  import {safeUrl} from '../lib/forge.js';
  import {feedGroups, feedForm, guideReason} from '../lib/forgeFeed.js';
  import {clock, redactText} from '../lib/format.js';
  import {forgeLinksOf, need, refreshBoard, submit, ui} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  import InfoNote from './InfoNote.svelte';

  let {card} = $props();
  let events = $state(null), error = $state(''), failed = $state({});
  let serial = 0;
  const path = $derived(`/cards/${enc(card.id)}/forge/activity`);
  const restricted = $derived(need('POST', `${path}/id/read`));
  const groups = $derived(feedGroups(forgeLinksOf(card.id), events));

  async function read() {
    const token = ++serial;
    try {
      const result = await api(path);
      if (token === serial) { events = result; error = ''; }
    } catch (e) { if (token === serial) error = e.message; }
  }
  $effect(() => {
    // The board poll updates the unread count and tells the open feed to reload.
    ui.board?.cards?.find(row => row.id === card.id)?.forge_unread;
    untrack(read);
    return () => { serial++; };
  });
  // The reason for the mark depends on who can guide runs in this project. A failed read leaves the general reason.
  // A detail poll makes a new card object: the id keeps the effect below from another read.
  let mode = $state('');
  const project = $derived(card.project_id);
  const marked = $derived(!!events?.some(event => event.not_on_allowlist));
  $effect(() => {
    if (!marked) return;
    let active = true; mode = '';
    api(`/projects/${enc(project)}/forge/activity`).then(r => { if (active) mode = feedForm(r).mode; }).catch(() => {});
    return () => { active = false; };
  });
  async function mark(event) {
    failed[event.id] = '';
    const id = path;
    const ok = await submit(async () => {
      await post(`${id}/${enc(event.id)}/read`, {});
      if (path === id) await read();
      await refreshBoard();
    }, 'Forge event marked read.', card.title);
    if (!ok && path === id) failed[event.id] = ui.failure;
  }
</script>

<section class="stack tight" aria-label="Forge activity" data-forge-activity>
  <div class="between"><h3>Forge activity</h3><button class="btn small" onclick={read}>Refresh activity</button></div>
  {#if error}<p class="note {error.includes('(404)') ? 'warn' : 'bad'}" role={error.includes('(404)') ? 'status' : 'alert'}>{error}</p>{/if}
  {#if !events && !error}<p class="hint">Loading forge activity...</p>
  {:else if events && !groups.length}<p class="hint">No linked forge items. Link an issue or pull request in Links.</p>{/if}
  {#each groups as group (group.url)}
    <div class="stack tight">
      <h4 class="cluster">{redactText(group.title)}
        {#if group.unread}<span class="badge" data-tone="info">{group.unread} unread</span>{/if}
        {#if group.url}<a class="small" href={group.url} target="_blank" rel="noopener noreferrer">Open item on forge</a>{/if}
      </h4>
      {#if !group.events.length}<p class="hint">No events recorded for this item.</p>
      {:else}<ul class="plain stack tight">
        {#each group.events as event (event.id)}
          <li class="item-card" data-forge-event={event.id} data-read={String(event.read)}>
            <div class="cluster"><b>{event.label}</b>
              {#if !event.read}<span class="badge" data-tone="info">Unread</span>{/if}
              {#if event.not_on_allowlist}<span class="cluster"><span class="badge" data-tone="warn" data-cannot-guide>Cannot guide a run</span><InfoNote topic="why this event cannot guide a run">{guideReason(mode)} The event shows here and in notifications. It sends no text to an agent and does not return the card to Ready.</InfoNote></span>{/if}
            </div>
            <p class="sub">{redactText(event.author || 'Unknown author')} | <time datetime={event.at}>{clock(event.at)}</time></p>
            {#if event.text}
              <!-- svelte-ignore a11y_no_noninteractive_tabindex (Keyboard users must be able to scroll the log.) -->
              <pre tabindex="0" aria-label="Untrusted forge text" class="forge-activity-text">{redactText(event.text)}</pre>
            {/if}
            <div class="cluster">
              {#if safeUrl(event.url)}<a href={safeUrl(event.url)} target="_blank" rel="noopener noreferrer">Open event on forge</a>{/if}
              {#if !event.read}<button class="btn small" disabled={ui.busy || !!restricted} onclick={() => mark(event)}>Mark read</button>{/if}
            </div>
            {#if failed[event.id]}<p class="note bad" role="alert" data-row-error>{failed[event.id]}</p>{/if}
          </li>
        {/each}
      </ul>{/if}
    </div>
  {/each}
  {#if groups.some(g => g.unread)}<RoleNeed need={restricted} what="Mark forge events read" />{/if}
</section>
