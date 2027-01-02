<script>
  import {onMount, tick} from 'svelte';
  import {api, enc, post} from '../lib/api.js';
  import {ui, need, submit, selectCard, cardChoices} from '../lib/store.svelte.js';
  import {cardOptions, sessionOptions, redactText} from '../lib/format.js';
  import HubComposer from './HubComposer.svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {messagesPath, mapMessages, threadTree} from '../lib/messages.js';
  import MessageRow from './MessageRow.svelte';

  let {project, browseThreads = $bindable()} = $props();
  let hub = $state(null), problem = $state(''), query = $state('');
  let room = $state(''), direct = $state(false), rows = $state(null), error = $state('');
  let log = $state(), serial = 0, reading = false, stopped = false, atEnd = $state(true);
  let roomKey = $state(), composer = $state();
  export function mayLeave() { return !composer || composer.mayLeave(); }
  const identity = row => row.room_key ?? `legacy:${row.name}`;
  const channel = $derived(!direct && hub?.channels.find(c => c.name === room && c.room_key === roomKey));
  const duplicates = $derived.by(() => {
    const seen = new Set(), repeated = new Set();
    for (const {name} of hub?.channels ?? []) {
      if (seen.has(name)) repeated.add(name);
      seen.add(name);
    }
    return repeated;
  });
  function label(row) {
    if (!duplicates.has(row.name)) return row.name;
    const kind = row.room_key === '' ? 'project' : row.room_key.startsWith('card:') ? 'card' : 'named';
    return `${row.name} (${kind})`;
  }
  const agent = $derived(direct && hub?.agents.find(a => a.name === room));
  const cards = $derived(cardOptions(cardChoices().filter(c => c.project_id === project)));
  const sessions = $derived(sessionOptions((ui.sessions ?? []).filter(s => s.project === project)));
  const sendNeed = $derived(need('POST', '/messages'));
  const manageNeed = $derived(need('POST', '/messages/channels'));
  const reactNeed = $derived(need('POST', '/messages/reactions'));
  const joined = $derived(channel && channel.members.includes(hub.me));
  const members = $derived((hub?.agents ?? []).filter(a => channel && channel.members.includes(a.name)).map(a => a.name));
  const invitees = $derived((hub?.agents ?? []).filter(a => !members.includes(a.name)).map(a => ({value: a.name, label: a.name})));
  const details = $derived(new Map((rows ?? []).map(r => [r.id, r])));
  let reply = $state(null), creating = $state(false), newName = $state(''), invite = $state(''), managing = $state(false), failure = $state('');
  let expanded = $state(false);
  const reactions = ['👍', '❤️', '🎉', '👀'];
  const matches = row => row.name.toLowerCase().includes(query.trim().replace(/^[#@]/, '').toLowerCase());
  const tree = $derived(threadTree(mapMessages(rows).map(m => ({...m, direction: m.sender === hub.me ? 'sent' : 'received'}))));

  async function refresh() {
    if (reading) return;
    reading = true;
    try {
      if (need('GET', '/messages/hub')) throw new Error('The controller did not allow access to the channel list.');
      const data = await api(`/messages/hub?project=${enc(project)}`);
      if (stopped) return;
      const named = item => typeof item?.name === 'string' && item.name.length > 0;
      if (!Array.isArray(data?.channels) || !data.channels.every(c => named(c) && Array.isArray(c.members)
            && (c.room_key === undefined || typeof c.room_key === 'string'))
          || new Set(data.channels.map(identity)).size !== data.channels.length
          || (data.channels.some(c => c.room_key === undefined) && data.channels.some(c => c.room_key !== undefined))
          || !Array.isArray(data?.agents) || !data.agents.every(named) || !data.me) {
        throw new Error('The channel list is unavailable.');
      }
      hub = data; problem = '';
      if (!room) {
        direct = !hub.channels.length;
        room = (hub.channels[0] ?? hub.agents[0])?.name ?? '';
        roomKey = hub.channels[0]?.room_key;
      }
      if (!browseThreads && room) await timeline();
    } catch (e) {
      if (stopped) return;
      problem = e.status === 404 ? 'This controller has no conversation hub (HTTP 404). Use the thread list or update the controller.'
        : `Could not refresh channels and direct messages: ${e.message}`;
      if (!hub && e.status === 404) browseThreads = true;
    } finally { reading = false; }
  }
  async function timeline() {
    const id = ++serial;
    try {
      const result = await api(messagesPath({project, roomKey, [direct ? 'agent' : 'channel']: room}));
      if (id !== serial) return;
      if (!Array.isArray(result)) throw new Error('Messages are unavailable.');
      const follow = !log || log.scrollHeight - log.scrollTop - log.clientHeight <= 32;
      rows = roomKey === undefined ? result : result.filter(row => row.room_key === roomKey);
      error = '';
      await tick();
      if (id === serial && log && follow) { log.scrollTop = log.scrollHeight; atEnd = true; }
    } catch (e) { if (id === serial) error = e.message; }
  }
  function choose(row, dm) {
    if (direct === dm && room === row.name && (dm || roomKey === row.room_key)) { expanded = false; return; }
    if (!mayLeave()) return;
    room = row.name; roomKey = dm ? undefined : row.room_key; direct = dm; atEnd = true;
    rows = reply = null; error = failure = invite = ''; managing = expanded = false;
    timeline();
    tick().then(() => document.getElementById('room-heading')?.focus());
  }
  async function change(action, agent) {
    const name = action === 'create' ? newName.trim().replace(/^#/, '') : room;
    if (!name || manageNeed || ui.busy) return;
    if (action === 'leave' && !mayLeave()) return;
    failure = '';
    const room_key = action === 'create' ? undefined : roomKey;
    const ok = await submit(() => post('/messages/channels', {project, name, room_key, action, agent}), 'Channel updated.', name);
    if (!ok) { failure = ui.failure; return; }
    if (stopped) return;
    invite = '';
    await refresh();
    if (action === 'create') {
      newName = query = ''; creating = false;
      const created = hub.channels.find(c => c.name === name && (c.room_key === undefined || c.room_key === `named:${name}`));
      if (created) choose(created, false);
    }
  }
  async function react(id, emoji) {
    if (reactNeed || ui.busy) return;
    failure = '';
    const ok = await submit(() => post('/messages/reactions', {project, id, emoji}), 'Reaction updated.', room);
    if (!ok) failure = ui.failure;
    else if (!stopped) timeline();
  }
  function answer(msg) {
    reply = msg;
    tick().then(() => document.getElementById('hub-body')?.focus());
  }
  onMount(() => {
    tick().then(() => { if (!stopped) refresh(); });
    const timer = setInterval(() => {
      if (!document.hidden && !ui.busy && hub && !browseThreads) refresh();
    }, 3000);
    return () => { clearInterval(timer); stopped = true; serial++; };
  });
</script>

{#if problem}
  <div class="note warn slim between" role="status">{problem}
    <div class="cluster"><button class="btn small" onclick={refresh}>Retry hub</button>
      {#if !hub && !browseThreads}<button class="btn small" onclick={() => browseThreads = true}>Browse all threads</button>{/if}
    </div>
  </div>
{:else if !hub}<p class="hint" role="status">Loading conversations…</p>{/if}
{#if hub}
  {#if browseThreads}
    <div><button class="btn" onclick={() => { browseThreads = false; refresh(); }}>Back to channels and direct messages</button></div>
  {:else}
    <div class="hub panel">
      <button class="btn picker" aria-expanded={expanded} aria-controls="hub-nav" onclick={() => expanded = !expanded}>Choose conversation</button>
      <nav id="hub-nav" class:expanded aria-label="Project conversations">
        <input aria-label="Find a channel or agent" type="search" placeholder="Find a channel or agent" bind:value={query}>
        <div class="directory">
          {#each [false, true] as dm}
            <div class="between category">
              <h3>{dm ? 'Direct messages' : 'Channels'}</h3>
              {#if !dm && !manageNeed}
                <button class="link" disabled={ui.busy} aria-expanded={creating} onclick={() => creating = !creating}>{creating ? 'Cancel' : 'New channel'}</button>
              {/if}
            </div>
            {#if !dm && creating}
              <form class="stack tight" onsubmit={e => { e.preventDefault(); change('create'); }}>
                <label class="field"><span>Channel name</span><input bind:value={newName} disabled={ui.busy} required></label>
                <button class="btn small primary" disabled={ui.busy || !newName.trim().replace(/^#/, '')}>Create channel</button>
              </form>
            {/if}
            {#each (dm ? hub.agents : hub.channels).filter(matches) as row (identity(row))}
              <button class="destination" disabled={ui.busy} aria-pressed={dm ? agent === row : channel === row} onclick={() => choose(row, dm)}>
                <span>{dm ? `@${row.name}` : `#${label(row)}`}</span>
                {#if dm}<small class:busy={row.presence === 'busy'}>{row.presence || 'Unknown'}</small>{/if}
                {#if row.unread > 0}<span class="badge" data-tone="accent">{row.unread} unread</span>{/if}
              </button>
            {:else}<p class="hint">{query ? 'No matches' : dm ? 'No agents available' : 'No channels yet'}</p>{/each}
          {/each}
        </div>
        <button class="btn small" disabled={ui.busy} onclick={() => { if (mayLeave()) browseThreads = true; }}>Browse all threads</button>
      </nav>
      <section aria-labelledby="room-heading">
        <header>
          <h2 id="room-heading" tabindex="-1">{channel ? `#${label(channel)}` : agent ? `@${room}` : 'No conversation selected'}</h2>
          {#if agent}<span class="badge plain">{agent.presence || 'Unknown'}</span>{/if}
          {#if channel}
            <button class="btn small" aria-expanded={managing} onclick={() => managing = !managing}>{channel.members.length} members</button>
            <button class="btn small" disabled={ui.busy || !!manageNeed} onclick={() => change(joined ? 'leave' : 'join')}>{joined ? 'Leave' : 'Join channel'}</button>
            <RoleNeed need={manageNeed} what="Manage channels" />
          {/if}
        </header>
        {#if failure}<p class="note bad" role="alert">{failure}</p>{/if}
        {#if channel && managing}
          <ul class="plain stack tight" aria-label="Channel members">
            {#each channel.members as name}
              <li class="between"><span>{name}{name === hub.me ? ' (you)' : ''}</span>
                {#if members.includes(name) && !manageNeed}<button class="link" disabled={ui.busy} aria-label="Remove {name}" onclick={() => change('remove', name)}>Remove</button>{/if}
              </li>
            {:else}<li class="hint">No members yet.</li>{/each}
          </ul>
          {#if !manageNeed}
            <div class="cluster">
              <Combo label="Add agent" bind:value={invite} options={invitees} placeholder="Search agents" empty="No more agents available." />
              <button class="btn" disabled={ui.busy || !invitees.some(a => a.value === invite)} onclick={() => change('add', invite)}>Add to channel</button>
            </div>
          {/if}
        {/if}
        {#if room && (channel || agent)}
          <p class="scope">{direct ? `Visible to the project. Wakes ${room}.` : 'Only @mentioned agents wake.'} Busy agents receive messages at the next safe turn.</p>
          {#if error}<div class="note bad" role="alert">{error} <button class="btn small" onclick={timeline}>Retry</button></div>
          {:else if !rows}<p class="hint" role="status">Loading messages…</p>
          {:else}
            <ol class="plain cv-msgs" aria-label="Conversation timeline" bind:this={log} onscroll={() => { if (log) atEnd = log.scrollHeight - log.scrollTop - log.clientHeight <= 32; }}>
              {#each tree as {msg, depth} (msg.id)}
                {@const row = details.get(msg.id)}
                {@const card = cards.find(c => c.value === row.card)}
                {@const session = sessions.find(s => s.value === row.session)}
                <li style="--depth:{depth}">
                  <MessageRow {msg} {depth} delivery={typeof row.delivery === 'string' ? row.delivery : ''}
                    onreply={!sendNeed && (direct || joined) ? answer : null} />
                  <div class="cluster actions">
                    {#if card}<button class="link" onclick={() => { ui.view = 'board'; selectCard(card.value, 'conversations'); }}>Card: {redactText(card.label)}</button>{/if}
                    {#if session}<button class="link" onclick={() => { ui.session = session.value; ui.view = 'sessions'; }}>Session: {redactText(session.label)}</button>{/if}
                    {#if row.card && !card}<span class="hint">{ui.cardList === null && !ui.cardsError ? 'Loading card…' : 'Card unavailable'}</span>{/if}
                    {#if row.session && !session}<span class="hint">{ui.sessions === null && !ui.sessionsError ? 'Loading session…' : 'Session unavailable'}</span>{/if}
                    {#if !reactNeed || row.reactions?.length}
                    <details class="reaction-list">
                      <summary>Reactions{#if row.reactions?.length} <span class="count">{row.reactions.reduce((sum, r) => sum + r.count, 0)}</span>{/if}</summary>
                      <div class="cluster">
                    {#each [...new Set([...(row.reactions ?? []).map(r => r.emoji), ...reactions])] as emoji}
                      {@const reaction = row.reactions?.find(r => r.emoji === emoji)}
                      {#if reaction || !reactNeed}
                        <button class="btn small ghost" disabled={ui.busy || !!reactNeed} aria-pressed={!!reaction?.mine}
                          aria-label="React with {emoji}" onclick={() => react(msg.id, emoji)}>{emoji}{reaction ? ` ${reaction.count}` : ''}</button>
                      {/if}
                    {/each}
                      </div>
                    </details>
                    {/if}
                  </div>
                </li>
              {:else}<li class="empty left"><h3>No messages yet</h3></li>{/each}
            </ol>
            {#if !atEnd && rows?.length}
              <div class="cluster"><button type="button" class="btn small" onclick={() => { if (log) { log.scrollTop = log.scrollHeight; atEnd = true; log.focus({preventScroll: true}); } }}>Jump to latest</button></div>
            {/if}
          {/if}
          {#if sendNeed}<RoleNeed need={sendNeed} what="Send a message" />
          {:else if direct || joined}
            {#key JSON.stringify([direct, room, roomKey])}
              <HubComposer bind:this={composer} {project} {direct} {room} {roomKey} stale={!!problem} names={members} {cards} {sessions} bind:reply refresh={timeline} />
            {/key}
          {:else}<p class="hint">Join this channel to post or reply.</p>{/if}
        {:else}<p class="hint">Choose an available channel or agent.</p>{/if}
      </section>
    </div>
  {/if}
{/if}

<style>
  .hub { display: grid; grid-template-columns: minmax(15rem, 25%) minmax(0, 1fr); }
  nav, section { display: flex; flex-direction: column; gap: var(--gap-block); padding: var(--pad-panel); min-width: 0; }
  nav { border-right: 1px solid var(--line); background: var(--surface-2); }
  .directory { max-height: 55dvh; overflow: auto; padding: var(--s-1); }
  h3, .category, .actions { font-size: var(--fs-sm); color: var(--text-2); }
  .category { margin-bottom: var(--s-2); }
  .category:not(:first-child) { margin-top: var(--s-4); }
  .actions { margin-top: var(--s-1); gap: var(--s-1); }
  .reaction-list summary { cursor: pointer; padding: var(--s-1); min-height: var(--ctl-sm); }
  .actions [aria-pressed=true] { background: var(--accent-soft); border-color: var(--accent); }
  .destination { display: flex; align-items: center; gap: var(--s-2); width: 100%; text-align: left; padding: var(--s-2); border: 0; border-radius: var(--r-md); background: transparent; min-height: var(--ctl); }
  .destination:hover { background: var(--surface); }
  .destination:not(:disabled) { cursor: pointer; }
  input::placeholder { color: var(--text-2); }
  .destination[aria-pressed=true], .destination:active { background: var(--accent-soft); color: var(--accent); }
  .destination span:first-child { flex: 1; }
  .destination span:first-child, h2 { overflow-wrap: anywhere; }
  small, .scope { color: var(--text-2); font-size: var(--fs-sm); }
  .busy { color: var(--warn); }
  header { display: flex; align-items: center; flex-wrap: wrap; gap: var(--s-2); }
  .cv-msgs { max-height: 44dvh; overflow: auto; padding: var(--s-1); }
  .picker { display: none; }
  @container convo (max-width: 760px) {
    .picker { display: flex; margin: var(--s-3) var(--s-3) 0; }
    nav:not(.expanded) { display: none; }
    .hub { grid-template-columns: minmax(0, 1fr); }
    nav { border-right: 0; border-bottom: 1px solid var(--line); }
    .directory { max-height: 24dvh; }
    nav, section { padding: var(--s-3); gap: var(--gap-in); }
  }
</style>
