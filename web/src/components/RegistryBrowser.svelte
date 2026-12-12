<script>
  // Browse a registry index kept by the controller (GET /api/registry/stats, /search, POST /sync, GET /skills/preview, /mcp/detail, POST /skills/import and /mcp/import).
  // The index is local: Sync asks the controller to fetch more of it, in pages. Everything found here is third-party content. Import only creates an UNTRUSTED proposal in
  // the Installed list; nothing is trusted or enabled. Registry keys come from search results and are never typed. A skill preview is shown as inert text.
  import {onMount, tick} from 'svelte';
  import Combo from './Combo.svelte';
  import Markdown from './Markdown.svelte';
  import {ui, submit, projectRows} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {projectOptions, relTime, clock, shortId, redactText} from '../lib/format.js';
  import {indexStatus, searchPlan, searchQuery, narrow, keyQuery, splitFrontMatter, syncBody, syncOutcome, syncText, syncLabel, readCursor, writeCursor, mcpEntryView, previewState, MCP_SOURCES, SKILLS_SH_NOTE, SKILL_WHAT, MCP_WHAT} from '../lib/catalog.js';

  let {kind = 'skill', onimported} = $props();
  const mcp = $derived(kind === 'mcp');
  const LIMIT = 30;
  let source = $state(kind === 'mcp' ? 'mcp-registry' : 'skills.sh'), q = $state(''), stats = $state(null), statsErr = $state(''), entries = $state(null), searchErr = $state(''), offset = $state(0), raw = $state(0), more = $state(false);
  let nexts = $state({}), syncing = $state(false), receipts = $state({}), sel = $state(''), detail = $state(null), detailErr = $state(''), detailLoading = $state(false), scope = $state('user'), imported = $state(null), importErr = $state('');
  const syncRes = $derived(receipts[source]);
  const uid = Math.random().toString(36).slice(2, 7);
  // The controller does not keep the sync position, so it is kept in this browser per source (UI review AI-7).
  const storage = typeof localStorage !== 'undefined' ? localStorage : null;
  for (const id of ['skills.sh', ...MCP_SOURCES.map(x => x.id)]) nexts[id] = readCursor(storage, id);
  const nextOf = id => nexts[id] ?? null;
  let detailEl = $state();
  const rows = $derived(projectRows().rows);
  const scopeOpts = $derived([{value: 'user', label: 'User (every project)'}, ...rows.map(p => ({value: p.id, label: `Project ${p.name || shortId(p.id)}`, sub: shortId(p.id)}))]);
  const status = $derived(indexStatus(stats, source, kind));
  const src = $derived(MCP_SOURCES.find(s => s.id === source));
  const plan = $derived(searchPlan(q));
  const picked = $derived((entries ?? []).find(e => e.key === sel));
  const mv = $derived(picked ? mcpEntryView(detail?.entry ?? picked) : null);
  const pv = $derived(detail?.preview ? previewState(detail.preview) : {ok: false});
  let stoken = 0, dtoken = 0;

  async function loadStats() { try { stats = await api('/registry/stats'); statsErr = ''; } catch (e) { statsErr = e.message; } }
  async function search(reset = true) {
    const my = ++stoken; if (reset) { offset = 0; entries = null; } searchErr = '';
    try {
      const r = await api('/registry/search' + searchQuery({q: plan.server, source, kind, limit: LIMIT, offset}));
      if (my !== stoken) return; raw = r.length; more = r.length === LIMIT; const f = narrow(r, plan.rest);
      entries = reset ? f : [...(entries ?? []), ...f];
    } catch (e) { if (my === stoken) { searchErr = e.message; entries = []; } }
  }
  const nextPage = () => { offset += LIMIT; search(false); };
  onMount(() => { loadStats(); search(); });
  const changeSource = id => { source = id; sel = ''; detail = null; imported = null; search(); };

  async function sync() {
    const id = source;
    syncing = true; receipts[id] = null;
    const ok = await submit(async () => {
      const r = syncOutcome(await post('/registry/sync', syncBody(id, {next: nextOf(id), files: 1, limit: 50})));
      receipts[id] = r;
      if (r.known && !r.error) { nexts[id] = r.next ?? null; writeCursor(storage, id, nexts[id]); }
      await loadStats();
      if (source === id) await search();
      return r;
    }, r => (r.known ? (r.error ? `Sync stopped: ${r.error}` : `Synced: ${r.stored} stored.`) : 'The controller answered the sync with nothing readable.'), id);
    syncing = false; return ok;
  }
  // When the grid is one column, the entry panel is below the list: bring it into view (UI review AI-8).
  async function reveal() {
    await tick(); if (!detailEl || typeof matchMedia === 'undefined' || !matchMedia('(max-width: 900px)').matches) return;
    detailEl.scrollIntoView({block: 'start', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth'});
    detailEl.querySelector('h2')?.focus({preventScroll: true});
  }
  async function open(e) {
    sel = e.key; imported = null; importErr = ''; detail = null; detailErr = ''; const my = ++dtoken; reveal();
    if (!mcp) { const k = keyQuery(e.key); if (!k) { detailErr = 'This key cannot be sent safely, so it cannot be previewed.'; return; } detailLoading = true;
      try { const p = await api('/registry/skills/preview' + k); if (my === dtoken) detail = {preview: p}; } catch (x) { if (my === dtoken) detailErr = x.message; } finally { if (my === dtoken) detailLoading = false; } }
    else if (source === 'mcpmarket') { const k = keyQuery(e.key); if (!k) { detailErr = 'This key cannot be sent safely, so its detail cannot be fetched.'; return; } detailLoading = true;
      try { const d = await api('/registry/mcp/detail' + k); if (my === dtoken) detail = {entry: d}; } catch (x) { if (my === dtoken) detailErr = x.message; } finally { if (my === dtoken) detailLoading = false; } }
  }
  async function importIt() {
    if (!picked) return; importErr = ''; imported = null;
    const body = mcp ? {source, key: picked.key, scope} : {key: picked.key, scope};
    const ok = await submit(async () => { const r = await post(mcp ? '/registry/mcp/import' : '/registry/skills/import', body); imported = r; onimported?.(r); return r; }, r => `Imported ${r.name} as an untrusted proposal. It is not approved and not enabled.`, picked.name);
    if (!ok) importErr = ui.failure;
  }
</script>

<div class="stack" data-browse={kind}>
  {#if mcp}
    <div class="field"><span id="rs-{uid}">Source</span>
      <div class="seg scroll" role="group" aria-labelledby="rs-{uid}">{#each MCP_SOURCES as s (s.id)}<button type="button" aria-pressed={source === s.id} onclick={() => changeSource(s.id)}>{s.label}</button>{/each}</div></div>
    <p class="note {source === 'mcp-registry' ? 'info' : 'warn'}" role="note" data-source-note><b>{src.label}: {src.badge}.</b> {src.note}</p>
  {:else}
    <p class="note warn" role="note" data-source-note>{SKILLS_SH_NOTE}</p>
  {/if}

  <section class="panel" aria-labelledby="ix-h-{uid}">
    <header><h2 id="ix-h-{uid}">Index of {mcp ? src.label : 'skills.sh'}</h2>
      <button class="btn small primary" disabled={syncing || ui.busy} onclick={sync} data-sync>{syncLabel({syncing, next: nextOf(source), state: status.state})}</button></header>
    <div class="body">
      {#if statsErr}<p class="note bad" role="alert" data-stats-error>The index status could not be read: {statsErr}</p>
      {:else if !stats}<p class="hint">Reading the index status...</p>
      {:else if status.state === 'empty'}<div class="empty left" data-index-empty><h3>Not indexed yet</h3><p>The controller has no {mcp ? src.label : 'skills.sh'} entries yet. Press <b>Sync now</b> to fetch the first page. {mcp ? '' : 'The index comes from the public sitemap of skills.sh.'}</p></div>
      {:else}<p data-index-status><b>{status.entries.toLocaleString('en-US')}</b> {status.entries === 1 ? 'entry' : 'entries'} indexed, last synced {#if status.last}<time datetime={status.last} title={clock(status.last)}>{relTime(status.last, ui.now)}</time>{:else}at an unknown time{/if}. <span class="faint">This is the local index, not the live registry.</span></p>{/if}
      {#if syncRes?.known}<p class="note {syncRes.error ? 'bad' : 'ok'}" role={syncRes.error ? 'alert' : 'status'} data-sync-result>{syncText(syncRes, source)}</p>{/if}
      {#if status.state === 'ready' && !syncing && (nextOf(source) == null || nextOf(source) === '') && !syncRes}<p class="hint xs" data-sync-position>This browser has no saved sync position for this source, so the next sync starts at the first page again.</p>{/if}
    </div>
  </section>

  <div class="browse-grid">
    <section class="panel" aria-labelledby="rs-h-{uid}">
      <header><h2 id="rs-h-{uid}">Search the index</h2></header>
      <div class="body">
        <form class="cluster search-row" role="search" onsubmit={e => { e.preventDefault(); sel = ''; search(); }} aria-label="Search the {mcp ? src.label : 'skills.sh'} index">
          <label class="search"><span class="sr">Search</span><input type="search" bind:value={q} placeholder="Search names and descriptions" autocomplete="off" spellcheck="false"></label>
          <button class="btn small primary">Search</button>
        </form>
        {#if plan.dropped.length}<p class="hint xs" data-search-note>The controller matches one plain word. {plan.dropped.join(', ')} cannot be sent, so {plan.server ? `"${plan.server}" is sent and the other words narrow the answer here` : 'only the words that are safe are used'}.</p>{:else if plan.rest.length}<p class="hint xs" data-search-note>The controller matches one word ("{plan.server}"). The other words narrow the answer here.</p>{/if}
        {#if searchErr}<p class="note bad" role="alert" data-search-error>The search failed: {searchErr}</p>
        {:else if !entries}<p class="hint">Searching...</p>
        {:else if !entries.length}<p class="hint" data-no-results>{more ? 'No matches on the pages searched so far.' : status.state === 'empty' ? 'The index is empty, so nothing can match. Sync first.' : 'Nothing in the index matches.'}</p>
        {:else}
          <ul class="plain entry-list" aria-label="Search results">
            {#each entries as e (e.key)}
              <li><button class="mem-row" class:sel={sel === e.key} aria-pressed={sel === e.key} data-entry={e.key} onclick={() => open(e)}><span class="grow"><b class="truncate block">{e.name || e.key}</b><span class="faint xs truncate block">{e.key}{e.description ? ' | ' + e.description : ''}</span></span></button></li>
            {/each}
          </ul>
        {/if}
        {#if !searchErr && entries && (entries.length || more)}
          <div class="cluster"><span class="faint xs" data-result-count>{entries.length} shown{raw === LIMIT && more ? ', more available' : ''}</span>{#if more}<button class="btn small" onclick={nextPage} data-next-page>Show the next {LIMIT}</button>{/if}</div>
        {/if}
      </div>
    </section>

    <section class="panel" aria-labelledby="dt-h-{uid}" bind:this={detailEl}>
      <header><h2 id="dt-h-{uid}" tabindex="-1">{picked ? (picked.name || picked.key) : 'Entry'}</h2>{#if picked}<button class="btn small ghost" onclick={() => { sel = ''; detail = null; }} aria-label="Close the entry">Close</button>{/if}</header>
      <div class="body" data-entry-detail>
        {#if !picked}<p class="hint">Choose a result to read it before you import anything.</p>
        {:else}
          <dl class="kv small-kv"><dt>Source</dt><dd>{picked.source}</dd><dt>Key</dt><dd><code class="wrap-any">{picked.key}</code></dd>{#if picked.url}<dt>Page</dt><dd><code class="wrap-any" data-url>{picked.url}</code> <span class="faint xs">shown as text, not opened by this page</span></dd>{/if}</dl>
          <div class="item-card import-box" data-import>
            <p class="hint xs">Import creates a record in your Installed list, <b>untrusted and not enabled</b>. You review and approve it there.</p>
            <Combo label="Scope of the imported {mcp ? 'server' : 'skill'}" bind:value={scope} options={scopeOpts} empty="No scope." placeholder="User" />
            <div><button class="btn primary" disabled={ui.busy || (mcp ? !mv?.importable : !pv.ok)} onclick={importIt}>Import as an untrusted proposal</button></div>
            {#if imported}<p class="note ok" role="status" data-imported>Imported <b>{imported.name}</b> as an untrusted proposal (status {imported.status}). Open it under Installed to read it and decide.</p>{/if}
            {#if importErr}<p class="note bad" role="alert" data-import-error>{importErr}</p>{/if}
          </div>
          {#if !mcp}
            {#if detailLoading}<p class="hint">Fetching the SKILL.md...</p>
            {:else if detailErr}<p class="note bad" role="alert" data-preview-error>The preview could not be read: {detailErr}</p>
            {:else if detail?.preview}
              <p class="hint xs" data-preview-note>Untrusted content from a third party, shown as inert text. Nothing in it is run.</p>
              <dl class="kv small-kv"><dt>SHA-256</dt><dd><code class="wrap-any" data-sha>{pv.sha}</code></dd><dt>Install command</dt><dd><code class="wrap-any" data-install-command>{pv.command || 'not given'}</code> <span class="faint xs">for the skills tool, shown only. This page does not run it.</span></dd></dl>
              {#if pv.truncated}<p class="note warn" role="status" data-truncated>The preview was cut by the controller. What you see is not the whole file.</p>{/if}
              <div class="preview-box" data-preview>{#if splitFrontMatter(detail.preview.content).front}<pre class="front" aria-label="Front matter of {picked.name}" data-front>{redactText(splitFrontMatter(detail.preview.content).front)}</pre>{/if}<Markdown text={splitFrontMatter(detail.preview.content).body} label="SKILL.md of {picked.name}" toggle /></div>
            {/if}
          {:else}
            {#if detailLoading}<p class="hint">Fetching the detail page of this entry...</p>{:else if detailErr}<p class="note bad" role="alert" data-preview-error>The detail could not be read: {detailErr}</p>{/if}
            {#if mv}
              {#if mv.description}<p data-desc>{mv.description}</p>{/if}
              {#if mv.version}<p class="faint xs">Version {mv.version}</p>{/if}
              {#if mv.remotes.length}<h4>Remote endpoints</h4><ul class="plain stack tight" data-remotes>{#each mv.remotes as r (r.url)}<li class="xs"><span class="badge plain">{r.type}</span> <code class="wrap-any">{r.url}</code> <span class="faint">connecting contacts this network endpoint</span></li>{/each}</ul>{/if}
              {#if mv.packages.length}<h4>Packages</h4><ul class="plain stack tight" data-packages>{#each mv.packages as p (p.id + p.version)}<li class="xs"><span class="badge plain">{p.registry}</span> <code class="wrap-any">{p.id}{p.version ? '@' + p.version : ''}</code> <span class="faint">connecting runs this as a process on the controller host</span>{#if p.env.length}<span class="block">Declares environment variables: {#each p.env as n (n)}<code class="env-name">{n}</code> {/each}(names only)</span>{/if}</li>{/each}</ul>{/if}
              {#if !mv.importable}<p class="hint" data-nothing-to-import>{mv.needsDetail ? 'This listing has no detail yet.' : 'This record lists no remote endpoint and no npm or PyPI package.'} The controller cannot import it: add a server by hand under Installed instead.</p>{/if}
            {/if}
          {/if}
        {/if}
      </div>
    </section>
  </div>
</div>

<style>
  /* A long SKILL.md scrolls inside its own box, so the page stays short on a narrow screen (UI review AI-8). */
  .preview-box { max-height: min(60vh, 640px); overflow: auto; overscroll-behavior: contain; padding: var(--s-2) var(--s-3); border: 1px solid var(--line-soft); border-radius: var(--r-md); }
</style>
