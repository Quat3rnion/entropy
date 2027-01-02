<script>
  import {untrack, tick} from 'svelte';
  import {listDetail} from '../lib/listDetail.js';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, del, enc, post, put} from '../lib/api.js';
  import {eventPath, eventCost, citationOptions, factNormal, storedFactText} from '../lib/eventMemory.js';
  import {profileOptions, profilesPath} from '../lib/profiles.js';
  import {need, submit, ui} from '../lib/store.svelte.js';
  import {relTime, clock} from '../lib/format.js';

  let {project} = $props();
  let profiles = $state([]), profile = $state(''), board = $state(false);
  let status = $state(null), rows = $state([]), facts = $state([]), episodes = $state([]);
  let q = $state(''), searched = $state(''), end = $state(null), detail = $state(null);
  let error = $state(null), issue = $state(''), sourceError = $state(''), loading = $state(false);
  let edit = $state(null), text = $state(''), citations = $state([]);
  let purgeSeq = $state(null), purgeText = $state('');
  let projectToken = 0, readToken = 0, detailToken = 0;
  const base = $derived(project && profile ? eventPath(project, profile) : '');
  const boardBase = $derived(project ? eventPath(project, '') : '');
  const eventBase = $derived(board ? boardBase : base);
  const selectProfiles = $derived(profileOptions(profiles));
  const availableCitations = $derived(citationOptions(rows, edit?.citations));
  const boardRole = $derived(need('GET', `${boardBase}/events`));
  const editPath = $derived(edit?.id ? `${base}/facts/${enc(edit.id)}` : `${base}/facts`);
  const editRole = $derived(need(edit?.id ? 'PUT' : 'POST', editPath));

  async function loadProfiles(current) {
    const token = ++projectToken;
    profiles = []; profile = ''; board = false; sourceError = '';
    if (!current) return;
    try {
      const data = await api(profilesPath(current));
      if (token !== projectToken) return;
      profiles = data.profiles;
      profile = profileOptions(profiles)[0]?.value ?? '';
    } catch (e) { if (token === projectToken) sourceError = e.message; }
  }
  async function read(path, events, term = '', older = null) {
    const token = ++readToken;
    detailToken++; detail = null; error = null; loading = !!path;
    purgeSeq = null; purgeText = '';
    if (!path) return;
    try {
      const next = await api(path);
      if (token !== readToken) return;
      status = next; searched = term; end = older;
      if (!next.has_history) { rows = []; facts = []; episodes = []; return; }
      const suffix = term ? `?q=${enc(term)}` : older === null ? '' : `?to=${older}`;
      const [l2, l0, l1] = await Promise.all([
        api(`${events}/events${suffix}`), api(`${path}/facts`), api(`${path}/episodes`)
      ]);
      if (token !== readToken) return;
      rows = l2.hits; facts = l0; episodes = l1;
    } catch (e) {
      if (token === readToken) { error = e; rows = []; facts = []; episodes = []; }
    } finally { if (token === readToken) loading = false; }
  }
  $effect(() => {
    const current = project;
    untrack(() => loadProfiles(current));
    return () => { projectToken++; };
  });
  $effect(() => {
    const path = base, events = eventBase;
    untrack(() => {
      status = null; q = ''; edit = null; issue = '';
      rows = []; facts = []; episodes = [];
      read(path, events);
    });
    return () => { readToken++; detailToken++; };
  });

  // 2.02: the event details render below a list of up to 30 events (and above the facts). After a read, focus moves to the details
  // heading and the details scroll into view; Close returns focus and the scroll position to the button that opened them.
  const nav = listDetail();
  let listEl = $state(), detailEl = $state();
  async function inspect(path, seq, to = seq, opener = null, selector = '') {
    const token = ++detailToken;
    detail = null; issue = ''; nav.reset();
    try {
      const data = await api(`${path}/events?from=${seq}&to=${to}`);
      if (token !== detailToken) return;
      detail = data;
      await nav.reveal({list: listEl ?? opener, detail: () => detailEl, opener, selector, show: tick});
    } catch (e) { if (token === detailToken) issue = e.message; }
  }
  function closeDetail() { detail = null; nav.back(); }
  async function write(fn, notice) {
    const token = readToken;
    issue = '';
    const ok = await submit(fn, notice, 'Event-log memory');
    if (token !== readToken) return;
    if (!ok) issue = ui.failure;
    else { edit = null; await read(base, eventBase, searched, end); }
  }
  let factConflict = $state.raw(null);
  const factForm = fact => ({text: fact?.text ?? '', citations: fact?.citations.map(String) ?? []});
  function editFact(fact = null) {
    edit = fact ?? {}; ({text, citations} = factForm(fact)); factConflict = null;
  }
  // The save sends the whole fact without a version, so it is compared with the stored one first.
  async function putFact(body) {
    const id = edit.id, before = edit.text, list = `${base}/facts`, url = editPath;
    let wrote = false;
    const seen = row => (wrote && row.text !== before ? {...row, text: storedFactText(row.text, body.text)} : row);
    try {
      await saveOver({what: 'fact', form: factForm(body), original: factForm(edit), normal: factNormal, write: () => { wrote = true; return put(url, body); },
        read: async () => { const row = (await api(list)).find(f => f.id === id); return row ? {form: factForm(seen(row)), row} : null; }});
    } catch (e) {
      if (e.newer && edit?.id === id) { edit = e.newer.row; ({text, citations} = e.newer.form); factConflict = conflictRows(e.newer.changes, {text: 'Fact', citations: 'Cited events'}); }
      throw e;
    }
  }
  function saveFact() {
    if (editRole || !text.trim() || !citations.length) return;
    const body = {text: text.trim(), citations: citations.map(Number)};
    write(() => edit?.id ? putFact(body) : post(editPath, body), 'Cited fact saved.');
  }
</script>

<section class="panel" aria-labelledby="em-heading">
  <header><h2 id="em-heading">Event-log memory</h2>
    <button class="btn small" disabled={!base || loading} onclick={() => read(base, eventBase, searched, end)}>Refresh</button>
  </header>
  <div class="body stack">
    <Combo label="Profile" bind:value={profile} options={selectProfiles} error={sourceError}
      empty={project ? 'No active profiles loaded.' : 'Select a project first.'} placeholder="Search profiles" />
    {#if error?.status === 404}<p class="note warn" role="status">This controller does not have an event-memory endpoint.</p>
    {:else if error}<p class="note bad" role="alert">{error.message}</p>
    {:else if loading}<p class="hint" role="status">Loading event-log memory…</p>
    {:else if status}
      <p class="hint">Profile mode: {status.memory_mode === 'event_log' ? 'Event log' : 'Classic'}.</p>
      {#if status.recording.state === 'off'}<p class="note warn">Event recording is off. Existing records stay available. To start recording, set <code>ENTROPY_EVENT_LOG=1</code> on the controller.</p>
      {:else if status.recording.state === 'degraded'}<p class="note warn">{status.recording.error}</p>{/if}
      {#if !status.has_history}<p class="hint">No event log is available.</p>
      {:else}
        {#if issue}<p class="note bad" role="alert">{issue}</p>{/if}
        <h3>Event log <span class="faint xs">raw events</span></h3>
        <form class="cluster" onsubmit={e => { e.preventDefault(); read(base, eventBase, q.trim()); }}>
          <label class="field"><span>Search events and summaries</span><input bind:value={q} maxlength="500" placeholder="Word or phrase" /></label>
          <button class="btn small" disabled={loading}>Search</button>
          <button type="button" class="btn small" onclick={() => { q = ''; read(base, eventBase); }}>Latest events</button>
        </form>
        <label class="check"><input type="checkbox" bind:checked={board} disabled={!!boardRole} /> Show board events with no recorded profile</label>
        <RoleNeed need={boardRole} what="read board events" />
        {#if !rows.length}<p class="hint">{searched ? 'No results for this search.' : 'No events recorded for this selection.'}</p>
        {:else}
          <ul class="plain stack tight" aria-label="Events" bind:this={listEl}>
            {#each rows as row (`${row.seq}:${row.kind}`)}
              {@const purgePath = `${eventBase}/events/${row.seq}`}
              {@const purgeRole = need('DELETE', purgePath)}
              <li class="item-card">
                <div class="between"><b>#{row.seq} · {row.kind}</b>{#if row.at}<time datetime={row.at} title={clock(row.at)}>{relTime(row.at, ui.now)}</time>{/if}</div>
                {#if row.snippet}<p class="wrap-any">{row.snippet}</p>{/if}
                <div class="cluster">
                  {#if row.kind !== 'purged'}<button class="btn small" data-read-event={row.seq} aria-label="Read event #{row.seq}" onclick={e => inspect(eventBase, row.seq, row.seq, e.currentTarget, `[data-read-event="${row.seq}"]`)}>Read event</button>{/if}
                  {#if row.kind !== 'purged' && row.kind !== 'episode' && !purgeRole && purgeSeq !== row.seq}
                    <button class="btn small danger" disabled={ui.busy} onclick={() => { purgeSeq = row.seq; purgeText = ''; }}>Purge</button>
                  {/if}
                </div>
                {#if row.kind !== 'episode' && purgeSeq === row.seq && !purgeRole}
                  <form class="stack tight" onsubmit={e => {
                    e.preventDefault();
                    if (purgeText === 'PURGE') write(() => del(purgePath), 'Event purged.');
                  }}>
                    <p class="note warn">This removes the event and the facts and summaries that cite it. You cannot undo it.</p>
                    <label class="field"><span>Type PURGE to confirm</span><input bind:value={purgeText} autocomplete="off" maxlength="5" /></label>
                    <div class="cluster">
                      <button class="btn small danger" disabled={ui.busy || purgeText !== 'PURGE'}>Confirm purge</button>
                      <button class="btn small" type="button" onclick={() => (purgeSeq = null)}>Cancel</button>
                    </div>
                  </form>
                {/if}
              </li>
            {/each}
          </ul>
          {#if !searched && rows.length >= 30 && rows.at(-1).seq > 1}
            <button class="btn small" onclick={() => read(base, eventBase, '', rows.at(-1).seq - 1)}>Older events</button>
          {/if}
        {/if}
        {#if detail}
          <section class="item-card" aria-labelledby="em-detail-h" bind:this={detailEl} data-event-detail>
            <div class="between"><h4 id="em-detail-h" tabindex="-1">Event details</h4><button class="btn small" data-detail-back onclick={closeDetail}>Close</button></div>
            {#each detail.hits as row (row.seq)}
              <b>#{row.seq} · {row.kind}</b>
              <pre class="wrap-any">{JSON.stringify(row.body, null, 2)}</pre>
            {:else}<p class="hint">No events in this range.</p>{/each}
            {#if detail.truncated}<p class="hint">Some content did not fit in this view.</p>{/if}
          </section>
        {/if}
        <h3>Cited facts <span class="faint xs">distilled from events</span></h3>
        {#if !facts.length}<p class="hint">No facts for this profile.</p>{/if}
        {#each facts as fact (fact.id)}
          {@const factPath = `${base}/facts/${enc(fact.id)}`}
          <div class="item-card">
            <p class="wrap-any">{fact.text}</p>
            <div class="cluster"><span class="badge plain">{fact.status}</span>
              {#each fact.citations as seq (seq)}<button class="btn small" onclick={e => inspect(base, seq, seq, e.currentTarget)}>Read #{seq}</button>{/each}
              {#if fact.stale_seq}<button class="btn small" onclick={e => inspect(base, fact.stale_seq, fact.stale_seq, e.currentTarget)}>Read correction #{fact.stale_seq}</button>{/if}
            </div>
            <div class="cluster">
              {#if !need('PUT', factPath)}
                {#if fact.status !== 'accepted'}<button class="btn small" disabled={ui.busy} onclick={() => write(() => put(factPath, {accept: true}), 'Fact accepted.')}>Accept</button>{/if}
                <button class="btn small" disabled={ui.busy || board} onclick={() => editFact(fact)}>Edit</button>
              {/if}
              {#if !need('DELETE', factPath)}<ConfirmButton label="Delete fact" confirmLabel="Confirm delete" small disabled={ui.busy} onconfirm={() => write(() => del(factPath), 'Fact deleted.')} />{/if}
            </div>
          </div>
        {/each}
        {#if !edit && !board && !need('POST', `${base}/facts`)}<button class="btn small" disabled={ui.busy || !availableCitations.length} onclick={() => editFact()}>New cited fact</button>{/if}
        {#if edit && !board}
          <form class="item-card stack" onsubmit={e => { e.preventDefault(); saveFact(); }}>
            <label class="field"><span>Fact</span><textarea bind:value={text} rows="2" maxlength="800" required></textarea></label>
            <Combo label="Cited events" multiple bind:values={citations} options={availableCitations} empty="Load events to select citations." />
            {#if factConflict}{#key factConflict}<EditConflict what="fact" save="Save fact" rows={factConflict} disabled={ui.busy} onuse={() => editFact(edit)} />{/key}{/if}
            <div class="cluster"><button class="btn small primary" disabled={ui.busy || !!editRole || !citations.length || !text.trim()}>Save fact</button>
              <button type="button" class="btn small" onclick={() => (edit = null)}>Cancel</button></div>
          </form>
        {/if}
        <h3>Episode summaries <span class="faint xs">grouped sessions</span></h3>
        {#each episodes as episode (episode.id)}
          <div class="item-card">
            <b>{episode.card ? 'Card run' : 'Session'} · #{episode.from_seq}–#{episode.to_seq}</b>
            <p class="wrap-any">{episode.summary}</p>
            <span class="hint">Summary cost: {eventCost(episode.cost)}</span>
            <button class="btn small" onclick={e => inspect(base, episode.from_seq, episode.to_seq, e.currentTarget)}>Read events</button>
          </div>
        {:else}<p class="hint">No episode summaries for this profile.</p>{/each}
      {/if}
    {/if}
  </div>
</section>
