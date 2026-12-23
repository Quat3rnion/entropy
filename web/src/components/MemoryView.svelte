<script>
  // Agent memory: a map of entries and typed links, filters, recall, chains, and management (GET /api/memory/graph, /stats, /recall, /chain/:id, /explain/:id and the
  // entry and link writes). Entry ids come from the loaded graph; project, agent and session scopes come from the controller lists. Nothing here is invented:
  // an absent endpoint is said so, and recall is only run on request because the controller counts every recall as an access.
  import InfoNote from './InfoNote.svelte';
  import {onMount, tick} from 'svelte';
  import Combo from './Combo.svelte';
  import Tabs from './Tabs.svelte';
  import MemoryMap from './MemoryMap.svelte';
  import MemoryDetail from './MemoryDetail.svelte';
  import MemoryEntryForm from './MemoryEntryForm.svelte';
  import DreamHistory from './DreamHistory.svelte';
  import UserModel from './UserModel.svelte';
  import EventMemoryView from './EventMemoryView.svelte';
  import {ui, cardChoices, projectRows, refreshAgents} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import {shortId} from '../lib/format.js';
  import {allowDiscard} from '../lib/unsaved.js';
  import {KINDS, STATUS_FILTERS, LINK_KINDS, LINK_INFO, linkKey, graphQuery, recallQuery, recallTokens, chainQuery, applyFilters, tagPool, scopeOptions, sourceOptions, scopeLabel, scopeFromKey, entryOptions, kindOptions, chainView, chainLinkKeys, linkLabel, statusTone, percent, validLimit, LIMIT_MAX, LIMIT_DEBOUNCE_MS} from '../lib/memory.js';

  let graph = $state(null), graphErr = $state(''), stats = $state(null), statsErr = $state(''), loading = $state(false);
  let f = $state({scope: '', kind: '', tag: '', status: 'active', limit: 200}), tags = $state([]), sessions = $state([]);
  let sel = $state(''), panel = $state('detail'), mode = $state('map'), editing = $state(null), zoom = $state(1), userZoom = $state(false), wrap = $state();
  let chStart = $state(''), chTo = $state(''), chDepth = $state(4), chNodes = $state(16), chain = $state(null), chainErr = $state(''), chainBusy = $state(false);
  let rq = $state(''), rScope = $state(''), rLimit = $state(8), recall = $state(null), recallErr = $state(''), recallBusy = $state(false), recalled = $state('');
  const uid = Math.random().toString(36).slice(2, 7);
  let gtoken = 0;

  const rows = $derived(projectRows().rows);
  const agentNames = $derived([...(ui.agentsGlobal ? [ui.agentsGlobal] : []), ...(ui.agents ?? [])]);
  const ctx = $derived({projects: rows, agents: agentNames, sessions});
  const view = $derived(applyFilters(graph, f));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('memory', () => ({panel, mode, filters: filterText, entry: view.nodes.find(n => n.id === sel)?.title}));
  const ownerOptions = $derived({projects: scopeOptions({projects: rows}).filter(o => o.value.startsWith('project:')).map(o => ({...o, value: o.value.slice(8)})),
    agents: scopeOptions({agents: agentNames}).filter(o => o.value.startsWith('agent:')).map(o => ({...o, value: o.value.slice(6)})),
    sessions: scopeOptions({sessions}).filter(o => o.value.startsWith('session:')).map(o => ({...o, value: o.value.slice(8)}))});
  const scopeOpts = $derived(scopeOptions(ctx, shortId));
  const srcOpts = $derived(sourceOptions({sessions, cards: cardChoices()}, shortId));
  const missing = $derived(graphErr && /\(404\)/.test(graphErr));
  const hlIds = $derived(panel === 'chain' && chain ? chain.view.ids : panel === 'recall' && recall?.length ? new Set(recall.map(r => r.entry.id)) : null);
  const hlEdges = $derived(panel === 'chain' && chain ? chainLinkKeys(chain.view) : null);
  const limitHit = $derived(graph && f.limit > 0 && graph.nodes.length >= f.limit);
  const filtered = $derived(!!(f.scope || f.kind || f.tag || f.status !== 'active'));
  // 2.04: on a phone the filters close behind a disclosure, so the map is on the first screen. A summary line keeps the status, scope, limit,
  // the active count and Clear. The values live in `f`, so closing and opening never drops them.
  const NARROW = '(max-width: 760px)';
  let narrow = $state(typeof matchMedia !== 'undefined' && matchMedia(NARROW).matches), moreOpen = $state(false), moreBtn = $state();
  $effect(() => { const mq = matchMedia(NARROW), set = () => (narrow = mq.matches); set(); mq.addEventListener('change', set); return () => mq.removeEventListener('change', set); });
  const activeCount = $derived([f.scope, f.kind, f.tag, f.status !== 'active'].filter(Boolean).length);
  const filterText = $derived([f.status === 'all' ? 'All statuses' : (STATUS_FILTERS.find(s => s[0] === f.status)?.[1] ?? f.status), f.kind, f.tag && `tag ${f.tag}`,
    f.scope ? (scopeFromKey(f.scope) ? scopeLabel(scopeFromKey(f.scope), ctx, shortId) : f.scope) : 'any scope', `up to ${f.limit}`].filter(Boolean).join(' · '));
  function clearFilters() { f.scope = ''; f.kind = ''; f.tag = ''; f.status = 'active'; if (narrow) tick().then(() => moreBtn?.focus()); }
  const tabs = $derived([{id: 'detail', label: 'Entry'}, {id: 'chain', label: 'Chain'}, {id: 'recall', label: 'Recall'}, {id: 'dreams', label: 'Dreams'}, {id: 'entry', label: editing ? 'Edit' : 'New entry'}]);

  async function loadGraph() {
    const my = ++gtoken; loading = true;
    try {
      const g = await api('/memory/graph' + graphQuery(f));
      if (my !== gtoken) return; graph = g; graphErr = '';
      tags = [...new Set([...tags, ...tagPool(g.nodes)])].sort((a, b) => a.localeCompare(b));
      if (!userZoom) tick().then(fit);
    } catch (e) { if (my === gtoken) graphErr = e.message; } finally { if (my === gtoken) loading = false; }
  }
  async function loadStats() { try { stats = await api('/memory/stats'); statsErr = ''; } catch (e) { statsErr = e.message; } }
  async function loadSessions() { if (!ui.project) { sessions = []; return; } const p = ui.project; try { const r = await api(`/sessions?project=${enc(p)}`); if (p === ui.project) sessions = r; } catch { sessions = []; } }
  const reload = () => Promise.all([loadGraph(), loadStats()]);
  onMount(() => { reload(); refreshAgents(); loadSessions(); });
  $effect(() => { ui.project; loadSessions(); });
  $effect(() => { f.scope; f.kind; f.tag; f.status; f.limit; loadGraph(); });
  // "Load at most" is applied after typing stops, and only when it is a whole number from 1 to 2000: typing 2000 does not read 2, 20 and 200 first.
  let limitIn = $state(200);
  const limitBad = $derived(!validLimit(limitIn));
  $effect(() => { const v = limitIn; if (!validLimit(v) || v === f.limit) return; const t = setTimeout(() => (f.limit = v), LIMIT_DEBOUNCE_MS); return () => clearTimeout(t); });

  let positioned = false;
  async function fit() {
    if (!wrap) return;
    const w = wrap.clientWidth, el = wrap.querySelector('svg');
    const full = Number(el?.dataset.width || 0);
    if (!w || !full) return;
    zoom = Math.max(0.75, Math.min(1, Math.floor((w / full) * 20) / 20));
    if (!narrow || positioned) return;
    await tick();
    // At the readable zoom floor the top-left corner can be blank. Start
    // over a node, without moving the page or resetting a later user pan.
    const box = wrap?.querySelector('[data-map-scroll]');
    if (!box || positioned || userZoom || !el.isConnected) return;
    const nodes = [...el.querySelectorAll('[data-node]')];
    if (!nodes.length) return;
    const point = n => n.transform.baseVal.getItem(0).matrix;
    const first = nodes.reduce((a, b) => point(a).f <= point(b).f ? a : b);
    box.scrollLeft = point(first).e * zoom - box.clientWidth / 2;
    box.scrollTop = point(first).f * zoom - 48;
    positioned = true;
  }
  const zoomBy = d => { userZoom = true; zoom = Math.max(0.4, Math.min(1.6, Math.round((zoom + d) * 20) / 20)); };
  const fitNow = () => { userZoom = false; fit(); };

  let side = $state();
  // When the grid is one column, the side panel is below the map: bring it into view and move focus to its heading (UI review AI-5).
  async function reveal() {
    await tick(); if (!side || !wrap) return;
    const top = side.getBoundingClientRect().top;
    if (top <= wrap.getBoundingClientRect().top + 8 || (top >= 0 && top < innerHeight * 0.6)) return;
    side.scrollIntoView({block: 'start', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth'});
    side.querySelector('h2')?.focus({preventScroll: true});
  }
  // The open entry form owns its draft. Leaving it (another entry, another panel, a new form) asks first;
  // Cancel keeps the text, the selection and the panel.
  let form = $state();
  const leaveForm = () => panel !== 'entry' || !form?.draft || allowDiscard(form.draft);
  const setPanel = v => { if (v !== panel && v !== 'entry' && !leaveForm()) return; panel = v; };
  function open(id) { if (!id || !leaveForm()) return; sel = id; panel = 'detail'; editing = null; reveal(); }
  const close = () => { const was = sel; sel = ''; tick().then(() => { if (was) wrap?.querySelector(`[data-node="${CSS.escape(was)}"]`)?.focus(); }); };
  function startEdit(entry) { if (editing?.id !== entry.id && !leaveForm()) return; editing = entry; panel = 'entry'; }
  function newEntry() { if (editing && !leaveForm()) return; editing = null; panel = 'entry'; }
  function setChain(id, which) { if (which === 'start') chStart = id; else chTo = id; panel = 'chain'; chain = null; }
  async function saved() { const id = editing?.id; editing = null; panel = sel ? 'detail' : 'detail'; await reload(); if (id) sel = id; }
  async function changed() { await reload(); }

  async function runChain() {
    if (!chStart) return; chainBusy = true; chainErr = ''; const s = chStart, t = chTo;
    try { const r = await api(`/memory/chain/${enc(s)}${chainQuery({to: t, depth: chDepth, nodes: chNodes})}`); chain = {view: chainView(r, s, t), start: s, to: t, depth: chDepth}; }
    catch (e) { chain = null; chainErr = e.message; } finally { chainBusy = false; }
  }
  async function runRecall() {
    const q = recallQuery(rq, {scope: rScope, limit: rLimit}); if (!q) return; recallBusy = true; recallErr = ''; recalled = recallTokens(rq).join(' ');
    try { recall = await api('/memory/recall' + q); } catch (e) { recall = null; recallErr = e.message; } finally { recallBusy = false; }
  }
  const titleOf = id => (graph?.nodes ?? []).find(n => n.id === id)?.title;
  const startOpts = $derived(entryOptions(view.nodes)), toOpts = $derived(entryOptions(view.nodes, {skip: chStart}));
  const tone = t => (t === 'bad' ? 'bad' : t === 'warn' ? 'warn' : t === 'ok' ? 'ok' : 'unknown');
</script>

<div class="stack" data-memory>
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Memory</h2><InfoNote topic="memory page">Agent memory and its map come first. Operator facts and event-log memory are below the map.</InfoNote></div>
  <section class="panel" aria-labelledby="mem-h">
    <header><h2 id="mem-h">Agent memory</h2>
      <div class="cluster"><button class="btn small" onclick={reload} disabled={loading}>{loading ? 'Loading...' : 'Refresh'}</button>
        <button class="btn small primary" onclick={newEntry}>New entry</button></div></header>
    <div class="body">
      <p class="hint">What agents remember, as linked entries.<InfoNote topic="memory">What agents remember, as entries linked by typed relations. A chain follows <b>relates to</b>, <b>supports</b>, <b>derives from</b> and <b>precedes</b> links, in either direction. Retracted and superseded entries stay on record but recall skips them.</InfoNote></p>

      {#if statsErr}<p class="note {/\(404\)/.test(statsErr) ? 'warn' : 'bad'}" role={/\(404\)/.test(statsErr) ? 'status' : 'alert'}>Memory totals could not be read: {statsErr}</p>
      {:else if stats}
        <dl class="mem-stats" aria-label="Memory totals" data-stats>
          <div><dt>Entries</dt><dd data-stat="total">{stats.total}</dd></div><div><dt>Active</dt><dd data-stat="active">{stats.active}</dd></div>
          <div><dt>Superseded</dt><dd data-stat="superseded">{stats.superseded}</dd></div><div><dt>Retracted</dt><dd data-stat="retracted">{stats.retracted}</dd></div><div><dt>Links</dt><dd data-stat="links">{stats.links}</dd></div>
        </dl>
        <details class="disclosure" data-breakdown><summary>By kind and by scope</summary>
          <div class="dbody"><dl class="mem-stats" aria-label="Memory by kind and scope">
            {#each Object.entries(stats.by_kind) as [k, n] (k)}<div class="sub"><dt>{k}</dt><dd>{n}</dd></div>{/each}
            {#each Object.entries(stats.by_scope) as [k, n] (k)}<div class="sub"><dt>in {k} scope</dt><dd>{n}</dd></div>{/each}
          </dl></div></details>
      {/if}

      {#if narrow}
        <div class="mem-fsum">
          <button class="btn small" type="button" bind:this={moreBtn} aria-expanded={moreOpen} aria-controls="mem-filters-{uid}" onclick={() => (moreOpen = !moreOpen)} data-memory-more>{moreOpen ? 'Hide filters' : 'Filters'}{#if activeCount}<span class="count" aria-hidden="true" data-filter-count>{activeCount}</span><span class="sr">, {activeCount} changed</span>{/if}</button>
          {#if filtered}<button type="button" class="btn small" onclick={clearFilters} data-memory-clear>Clear filters</button>{/if}
          <span class="hint xs grow" data-memory-scope>{filterText}</span>
        </div>
      {/if}
      <form class="mem-filters" id="mem-filters-{uid}" aria-label="Memory filters" onsubmit={e => e.preventDefault()} hidden={narrow && !moreOpen}>
        <Combo label="Scope" bind:value={f.scope} options={scopeOpts} clearable fallback={f.scope ? `${f.scope} (not in the loaded lists)` : ''} empty="No scope is loaded." placeholder="Any scope" />
        <Combo label="Kind" bind:value={f.kind} options={kindOptions()} clearable empty="No kinds." placeholder="Any kind" />
        <Combo label="Tag" bind:value={f.tag} options={tags.map(t => ({value: t, label: t}))} clearable empty="" placeholder={tags.length ? 'Any tag' : 'No tags in the loaded map'} />
        <div class="field status-f"><span id="fs-{uid}">Status</span>
          <div class="seg scroll" role="group" aria-labelledby="fs-{uid}">{#each STATUS_FILTERS as [id, label] (id)}<button type="button" aria-pressed={f.status === id} onclick={() => (f.status = id)}>{label}</button>{/each}</div></div>
        <label class="field narrow-field"><span>Load at most</span><input type="number" min="1" max={LIMIT_MAX} step="1" bind:value={limitIn} aria-invalid={limitBad ? 'true' : undefined} aria-describedby={limitBad ? `lim-h-${uid}` : undefined}></label>
        {#if filtered && !narrow}<div class="field"><span class="sr">Clear filters</span><button type="button" class="btn small" onclick={clearFilters}>Clear filters</button></div>{/if}
        {#if limitBad}<p class="bad-t xs lim-problem" id="lim-h-{uid}" data-limit-problem>Load at most: enter a whole number from 1 to {LIMIT_MAX}. The map keeps {f.limit}.</p>{/if}
      </form>

      {#if graphErr}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-graph-error>{missing ? 'This controller has no memory endpoint (HTTP 404). It may be older than linked memory. ' : 'The memory map could not be read. '}{graphErr}</p>{/if}
    </div>
  </section>

  <div class="mem-grid">
    <section class="panel mem-main" aria-labelledby="mm-h">
      <header><h2 id="mm-h">{mode === 'map' ? 'Memory map' : 'Entries'} {#if graph}<span class="count" data-count>{view.nodes.length}</span>{/if}</h2>
        <div class="cluster">
          <div class="seg" role="group" aria-label="Display"><button type="button" aria-pressed={mode === 'map'} onclick={() => (mode = 'map')}>Map</button><button type="button" aria-pressed={mode === 'list'} onclick={() => (mode = 'list')}>List</button></div>
          {#if mode === 'map'}<span class="cluster" role="group" aria-label="Zoom">
            <button class="btn small icon" onclick={() => zoomBy(-0.1)} aria-label="Zoom out" disabled={zoom <= 0.4}>-</button><span class="faint xs" data-zoom-label>{Math.round(zoom * 100)}%</span>
            <button class="btn small icon" onclick={() => zoomBy(0.1)} aria-label="Zoom in" disabled={zoom >= 1.6}>+</button><button class="btn small" onclick={fitNow}>Fit</button></span>{/if}
        </div></header>
      <div class="mem-canvas" bind:this={wrap}>
        {#if graphErr && !graph}<p class="hint pad">Nothing to draw: the map could not be read.</p>
        {:else if !graph}<p class="hint pad">Loading the memory map...</p>
        {:else if !view.nodes.length}
          <div class="empty left" data-empty><h3>{graph.nodes.length ? 'No entry matches the filters' : filtered ? 'No entry matches the filters' : 'No memory yet'}</h3>
            <p>{graph.nodes.length ? 'Choose another status or tag, or clear the filters.' : filtered ? 'Clear a filter to see more.' : 'Agents add memory as they work, and you can add an entry yourself with New entry.'}</p></div>
        {:else if mode === 'map'}
          <MemoryMap nodes={view.nodes} edges={view.edges} selected={sel} hl={hlIds} {hlEdges} {zoom} onselect={open} onclose={close} onlayout={() => { if (!userZoom) fit(); }} />
        {:else}
          <ul class="plain mem-list" aria-label="Memory entries">
            {#each view.nodes as n (n.id)}
              <li><button class="mem-row" class:sel={sel === n.id} data-entry={n.id} data-title={n.title} aria-pressed={sel === n.id} onclick={() => open(n.id)}>
                <span class="mem-glyph" aria-hidden="true">{n.kind[0].toUpperCase()}</span><span class="grow"><b class="truncate block">{n.title}</b>
                <span class="faint xs">{n.kind} | {scopeLabel(n.scope, ctx, shortId)} | salience {percent(n.salience)}{n.tags.length ? ' | ' + n.tags.join(', ') : ''}</span></span>
                <span class="badge" data-tone={tone(statusTone(n.status))}><span class="shape" aria-hidden="true"></span>{n.status}</span></button></li>
            {/each}
          </ul>
        {/if}
      </div>
      {#if graph && view.nodes.length}
        <div class="mem-legend" aria-label="Link kinds">
          {#each LINK_KINDS as k (k)}<span class="lg" data-legend={k} title={LINK_INFO[k].help}><svg width="34" height="10" aria-hidden="true"><line class="e-{k}" x1="1" y1="5" x2="27" y2="5" stroke-dasharray={LINK_INFO[k].dash || undefined} /><path class="mk-{k}" d="M26 1 L33 5 L26 9 z" /></svg>{LINK_INFO[k].label}</span>{/each}
          <span class="faint xs">Letter in a node: F fact, P preference, R reference, D decision, E experience, O opinion, C commitment. Dashed outline: superseded or retracted. Dot: pinned.</span>
        </div>
        {#if limitHit}<p class="hint warn-t xs pad" data-limit-hit>Showing the first {graph.nodes.length} entries, newest first. More may exist: raise the limit or filter.</p>{/if}
        <p class="hint xs pad">{view.nodes.length} {view.nodes.length === 1 ? 'entry' : 'entries'} and {view.edges.length} {view.edges.length === 1 ? 'link' : 'links'} shown. Links to an entry that is hidden by a filter are not drawn.</p>
      {/if}
    </section>

    <section class="panel mem-side" aria-labelledby="ms-h" bind:this={side}>
      <header><h2 id="ms-h" tabindex="-1">Inspect and manage</h2></header>
      <div class="body">
        <Tabs {tabs} bind:value={() => panel, setPanel} label="Memory panels" idPrefix="mp" />
        <div id="mp-panel" role="tabpanel" aria-labelledby="mp-{panel}" class="mem-panel">
          {#if panel === 'detail'}
            {#if !sel}<p class="hint" data-no-selection>Choose an entry on the map or in the list to see its provenance, links and supersession. With the keyboard: arrow keys move between nodes, Enter opens one, Escape closes it.</p>
            {:else}<MemoryDetail id={sel} nodes={graph?.nodes ?? []} edges={graph?.edges ?? []} {ctx} onselect={open} onedit={startEdit} onchanged={changed} onchain={setChain} onclose={close} />{/if}
          {:else if panel === 'chain'}
            <p class="hint xs"><InfoNote topic="chains">Pick where to start and, if you want, where to end. With an end, the controller looks for a path along chain links within the depth; without one it lists what is in reach.</InfoNote></p>
            <Combo label="Start entry" bind:value={chStart} options={startOpts} empty="No entry is loaded." placeholder="Search entries" onchange={() => (chain = null)} />
            <Combo label="Target entry (optional)" bind:value={chTo} options={toOpts} clearable empty="No other entry is loaded." placeholder="Any, list what is in reach" onchange={() => (chain = null)} />
            <div class="split"><label class="field"><span>Depth</span><input type="number" min="1" max="8" bind:value={chDepth}></label><label class="field"><span>Most entries</span><input type="number" min="2" max="64" bind:value={chNodes}></label></div>
            <div><button class="btn primary" disabled={!chStart || chainBusy} onclick={runChain}>{chainBusy ? 'Looking...' : chTo ? 'Find the chain' : 'List what is in reach'}</button></div>
            {#if chainErr}<p class="note bad" role="alert" data-chain-error>The chain could not be read: {chainErr}</p>{/if}
            {#if chain}
              {@const v = chain.view}
              {#if v.mode === 'no_path'}<p class="note warn" role="status" data-chain-nopath>No chain-forming path from {titleOf(chain.start) ?? 'the start'} reaches {titleOf(chain.to) ?? 'the target'} within depth {chain.depth}. These are the entries in reach of the start instead.</p>
              {:else if v.mode === 'path'}<p class="note ok" role="status" data-chain-path>Path of {v.steps.length} entries, {v.links.length} {v.links.length === 1 ? 'link' : 'links'}. The path is highlighted on the map.</p>
              {:else}<p class="note info" role="status" data-chain-reach>{v.steps.length - 1} {v.steps.length - 1 === 1 ? 'entry is' : 'entries are'} in reach of the start, in the order the controller found them. This is not one path.</p>{/if}
              <ol class="plain mem-chain" aria-label="Chain, in order" data-chain>
                {#each v.steps as s, i (s.entry.id)}
                  {#if s.via}<li class="via" data-via={s.via.link.kind}><span class="badge plain mem-k k-{s.via.link.kind}"><span class="dash" aria-hidden="true"></span>{linkLabel(s.via.link.kind)}</span>
                    <span class="faint xs">weight {s.via.link.weight}{s.via.backwards ? ', followed against its arrow (the link points from this entry back)' : ''}</span></li>{/if}
                  <li class="step" data-step={i}><span class="n mono">{i + 1}</span><button class="link" onclick={() => open(s.entry.id)}>{s.entry.title}</button> <span class="faint xs">{s.entry.kind} | {s.entry.status}</span></li>
                {/each}
              </ol>
              {#if v.mode !== 'path' && v.links.length}
                <h4>Links of the start among them {v.links.length}</h4>
                <ul class="plain stack tight" aria-label="Links in reach">{#each v.links as l (linkKey(l))}<li class="xs" data-reach-link={l.kind}>{titleOf(l.from) ?? shortId(l.from.replace(/^mem-/, ''))} <b>{linkLabel(l.kind)}</b> {titleOf(l.to) ?? shortId(l.to.replace(/^mem-/, ''))} <span class="faint">weight {l.weight}</span></li>{/each}</ul>
              {/if}
            {/if}
          {:else if panel === 'dreams'}
            <DreamHistory nodes={graph?.nodes ?? []} {ctx} onrestored={reload} />
          {:else if panel === 'recall'}
            <p class="hint xs"><b>Each recall counts as an access.</b><InfoNote topic="recall">Recall ranks active entries by words, salience, confidence, pinning and recency, the way an agent would. <b>The controller counts each recall as an access</b> of the entries it returns, so it runs only when you press the button. It matches letters and digits of two or more characters.</InfoNote></p>
            <form class="form" onsubmit={e => { e.preventDefault(); runRecall(); }} aria-label="Recall">
              <label class="field"><span>Recall search</span><input bind:value={rq} autocomplete="off" spellcheck="false" placeholder="deploy window"></label>
              <Combo label="Scope (optional)" bind:value={rScope} options={scopeOpts} clearable empty="No scope is loaded." placeholder="Any scope" />
              <label class="field narrow-field"><span>Most results</span><input type="number" min="1" max="50" bind:value={rLimit}></label>
              <div><button class="btn primary" disabled={recallBusy || !recallTokens(rq).length}>{recallBusy ? 'Recalling...' : 'Recall'}</button></div>
              {#if rq && !recallTokens(rq).length}<p class="hint xs">Type a word of at least two letters or digits.</p>{/if}
            </form>
            {#if recallErr}<p class="note bad" role="alert" data-recall-error>Recall failed: {recallErr}</p>{/if}
            {#if recall}
              <p class="hint xs" data-recall-summary>{recall.length} {recall.length === 1 ? 'result' : 'results'} for {recalled}. They are highlighted on the map.</p>
              {#if !recall.length}<p class="hint">Nothing matched. Only active entries are recalled.</p>{/if}
              <ol class="plain stack tight" aria-label="Recall results">{#each recall as r (r.entry.id)}
                <li><button class="mem-row" data-recall={r.entry.id} onclick={() => open(r.entry.id)}><span class="mem-glyph" aria-hidden="true">{r.entry.kind[0].toUpperCase()}</span><span class="grow"><b class="truncate block">{r.entry.title}</b><span class="faint xs">{r.entry.kind} | {scopeLabel(r.entry.scope, ctx, shortId)}</span></span><span class="badge plain" title="Ranking score">score {Number(r.score).toFixed(2)}</span></button></li>{/each}</ol>
            {/if}
          {:else}
            {#key editing?.id ?? 'new'}<MemoryEntryForm bind:this={form} entry={editing} {ownerOptions} sourceOpts={srcOpts} {ctx} onstale={reload} onsaved={saved} oncancel={() => { editing = null; panel = 'detail'; }} />{/key}
          {/if}
        </div>
      </div>
    </section>
  </div>
  <h2 class="eyebrow more-h" id="mem-more">Operator facts and event-log memory</h2>
  <UserModel />
  <EventMemoryView project={ui.project} />
</div>

<style>
  .more-h { margin: var(--s-4) 0 0; }
  /* 2.04: the phone summary line and the closed filters. */
  .mem-fsum { display: flex; flex-wrap: wrap; align-items: center; gap: var(--s-2); }
  .mem-fsum .hint { min-width: 0; overflow-wrap: anywhere; }
  .mem-filters[hidden] { display: none; }
</style>
