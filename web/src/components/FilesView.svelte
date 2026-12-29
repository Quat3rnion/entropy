<script module>
  // Navigation memory only: no listing, file contents or permission result survives leaving Files.
  const lastSelection = new Map();
</script>

<script>
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import FileEditor from './FileEditor.svelte';
  import {editableText} from '../lib/checkout.js';
  import {leaveDrafts} from '../lib/unsaved.js';
  // Tree browser for the open project's enrolled directory. Entries come from GET /api/fs/project, previews from GET /api/fs/read.
  // Every path is chosen from the tree; nothing is typed.
  import {tick, onDestroy, untrack} from 'svelte';
  import {pathTypeahead} from '../lib/pathTypeahead.js';
  import {ui, projectRows, projectLabel, refreshProjects} from '../lib/store.svelte.js';
  import {listDetail} from '../lib/listDetail.js';
  import {api, enc} from '../lib/api.js';
  import {encPath, unsafePath, treeRows, crumbsOf, parentPath, humanSize, looksBinary, maskedCount, redactText, relTime} from '../lib/format.js';
  let dirs = $state({}), expanded = $state({}), selected = $state(''), focus = $state(''), preview = $state(null), rtoken = 0, project = '', checkout = null;
  const row = $derived(projectRows().rows.find(r => r.id === ui.project));
  const directory = $derived(row?.ssh_location?.directory ?? row?.directory ?? null);
  const locationKey = $derived(directory && JSON.stringify([row?.ssh_location?.profile_id, directory]));
  const open = $derived(new Set(Object.keys(expanded).filter(k => expanded[k])));
  const rows = $derived(treeRows(dirs, open));
  const tabStop = $derived(rows.some(r => r.entry?.path === focus) ? focus : rows.find(r => r.entry)?.entry.path);
  const entryOf = path => { for (const d of Object.values(dirs)) { const e = (d.entries ?? []).find(x => x.path === path); if (e) return e; } return null; };
  const selEntry = $derived(selected ? entryOf(selected) : null);
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('files', () => ({path: selEntry?.path, kind: selEntry?.kind}));
  const q = rel => `/fs/project?project=${enc(ui.project)}&path=${encPath(rel)}`;
  const matchName = pathTypeahead();
  let notice = $state(''), editing = $state.raw(null);
  const inEditor = $derived(editing && editing.project === ui.project && editing.checkout === locationKey && editing.path === selected);
  function select(path) {
    rtoken++; notice = ''; selected = path; focus = path;
    if (path) lastSelection.set(project, {checkout, path}); else lastSelection.delete(project);
  }
  async function restore(path) {
    const generation = rtoken, cache = dirs;
    // The shell may still show its previous poll after a relocation while Files was closed.
    await Promise.all([refreshProjects(), load('')]);
    if (generation !== rtoken || cache !== dirs || ui.projectsError || locationKey !== checkout) return;
    let parent = '';
    for (const crumb of crumbsOf(path)) {
      if (parent) await load(parent);
      if (generation !== rtoken || cache !== dirs) return;
      const entry = dirs[parent]?.entries?.find(e => e.path === crumb.path);
      if (!entry) return;
      if (entry.path === path) {
        select(path);
        if (entry.kind === 'directory') await toggle(entry, true); else await read(path);
        return;
      }
      if (entry.kind !== 'directory') return;
      expanded[entry.path] = true; parent = entry.path;
    }
  }
  onDestroy(() => { rtoken++; nav.reset(); });

  async function load(rel) {
    // A refresh or checkout change replaces the cache. Late responses belong to the old one.
    const cache = dirs; cache[rel] = {...(cache[rel] ?? {}), loading: true, error: ''};
    try { const entries = await api(q(rel)); cache[rel] = {entries, loading: false, error: ''}; }
    catch (e) { cache[rel] = {entries: cache[rel]?.entries ?? [], loading: false, error: e.message}; }
  }
  $effect(() => {
    const id = ui.project, dir = locationKey;
    if (id !== project || dir !== checkout) {
      project = id; checkout = dir; rtoken++; editing = null;
      dirs = {}; expanded = {}; selected = ''; focus = ''; preview = null; revealed = ''; notice = ''; nav.reset();
      const saved = lastSelection.get(id);
      if (dir && saved?.checkout === dir) { untrack(() => restore(saved.path)); return; }
      if (row && saved) lastSelection.delete(id);
    }
    if (id && dir && !dirs['']) load('');
  });
  async function toggle(entry, force) {
    const on = force ?? !expanded[entry.path]; expanded[entry.path] = on;
    if (on && !dirs[entry.path]) await load(entry.path);
  }
  async function read(path) {
    const t = ++rtoken, id = ui.project; preview = {path, loading: true};
    try { const r = await api(`/fs/read?project=${enc(id)}&path=${encPath(path)}`); if (t === rtoken) preview = {path, data: r}; }
    catch (e) { if (t === rtoken) preview = {path, error: e.message}; }
  }
  // 2.02: on a narrow screen the preview stacks under the tree. Choosing a file moves focus to the preview heading; Back returns to the
  // tree item. A directory only expands in place, so the tree keeps focus.
  const nav = listDetail();
  let treePanel = $state(), previewPanel = $state(), revealed = $state('');
  async function choose(entry, opener = null) {
    if (!leaveDrafts('file')) return;
    editing = null;
    select(entry.path);
    if (entry.kind === 'directory') { preview = null; revealed = ''; nav.reset(); await toggle(entry); return; }
    const path = entry.path, loading = read(path);
    const ok = await nav.reveal({list: treePanel, detail: previewPanel, opener: opener ?? document.querySelector(`[data-path="${CSS.escape(path)}"]`),
      selector: `[data-path="${CSS.escape(path)}"]`, show: tick});
    revealed = ok && selected === path ? path : '';
    await loading;
  }
  function backToTree() { revealed = ''; nav.back(); }
  async function pickDir(path) {
    if (!leaveDrafts('file')) return;
    editing = null;
    // Breadcrumb: make sure the directory and its parents are open, then select it.
    let acc = ''; for (const c of crumbsOf(path)) { acc = c.path; if (!dirs[acc]) { const e = entryOf(acc); if (e) await toggle(e, true); } else expanded[acc] = true; }
    select(path); preview = null; await tick2();
    document.querySelector(`[data-path="${CSS.escape(path)}"]`)?.focus();
  }
  const tick2 = () => new Promise(r => queueMicrotask(r));
  function key(e) {
    const items = rows.filter(r => r.entry); const i = items.findIndex(r => r.entry.path === focus); const cur = items[i];
    const go = n => { const t = items[Math.max(0, Math.min(items.length - 1, n))]; if (t) { focus = t.entry.path; document.querySelector(`[data-path="${CSS.escape(t.entry.path)}"]`)?.focus(); } };
    if (e.key === 'ArrowDown') { e.preventDefault(); go(i + 1); } else if (e.key === 'ArrowUp') { e.preventDefault(); go(i - 1); }
    else if (e.key === 'Home') { e.preventDefault(); go(0); } else if (e.key === 'End') { e.preventDefault(); go(items.length - 1); }
    else if (!cur) return;
    else if (e.key === 'ArrowRight') { e.preventDefault(); if (cur.entry.kind === 'directory') { if (!cur.open) toggle(cur.entry, true); else go(i + 1); } }
    else if (e.key === 'ArrowLeft') { e.preventDefault(); if (cur.entry.kind === 'directory' && cur.open) toggle(cur.entry, false); else { const p = parentPath(cur.entry.path); const k = items.findIndex(r => r.entry.path === p); if (k >= 0) go(k); } }
    else if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); choose(cur.entry); }
    else { const n = matchName(e, items.map(r => r.entry.name), i); if (n >= 0) { e.preventDefault(); go(n); } }
  }
  async function copyPath() {
    const path = selected;
    try { await navigator.clipboard.writeText(path); if (path === selected) notice = 'Path copied.'; }
    catch { if (path === selected) notice = 'Copy failed. Select and copy the path instead.'; }
  }
  const lines = text => String(text ?? '').split('\n');
  const SPECIAL = 'This name has a space or a special character. A controller that does not decode the path cannot open it. Update the controller, or open the file on the checkout host.';
</script>

{#if !ui.project}
  <NoProject text="Files are read from the project directory." />
{:else if !row}
  <section class="panel"><div class="empty"><h2>The project is not in the controller list</h2><p>Its project directory is unknown, so there is nothing to browse.</p></div></section>
{:else if !directory}
  <section class="panel"><div class="empty"><h2>No project directory</h2><p>This project has no checkout, so there are no files to show. Import one in Control Center, Project location.</p>
    <p style="margin-top: var(--s-3)"><button class="btn" onclick={() => { ui.view = 'settings'; ui.cc = 'location'; }}>Open Project location</button></p></div></section>
{:else}
  <div class="grid-2 wide-l">
    <section class="panel" aria-labelledby="ft-h" bind:this={treePanel}>
      <header><h2 id="ft-h">Files</h2><button class="btn small" onclick={() => { dirs = {}; load(''); for (const p of open) load(p); }} disabled={dirs['']?.loading}>Refresh</button></header>
      <div class="body">
        <p class="small muted path-text" title={directory}>{row.ssh_location ? 'SSH directory' : 'Project directory'} <code class="mono">{directory}</code></p>
        {#if row.ssh_location}<p class="hint">Edits change files on the remote host as the remote SSH account.</p>{/if}
        <nav aria-label="Path" class="pk-crumbs files-crumbs"><ol class="plain cluster">
          <li><button class="link" onclick={() => pickDir('')}>{projectLabel(ui.project)}</button></li>
          {#each crumbsOf(selected) as c (c.path)}<li class="cluster"><span class="faint" aria-hidden="true">/</span><button class="link" onclick={() => pickDir(c.path === selected && selEntry?.kind !== 'directory' ? parentPath(c.path) : c.path)} aria-current={c.path === selected ? 'location' : undefined}>{c.name}</button></li>{/each}
        </ol></nav>
        {#if dirs[''] === undefined || (dirs[''].loading && !(dirs[''].entries ?? []).length)}<p class="hint">Loading files...</p>
        {:else if dirs[''].error && !(dirs[''].entries ?? []).length}<p class="note bad" role="alert">Could not list the project directory: {dirs[''].error}</p>
        {:else if !(dirs[''].entries ?? []).length}<div class="empty"><p>The directory is empty. Hidden files, <code>target</code> and <code>node_modules</code> are not listed by the controller.</p></div>
        {:else}
          {#if dirs[''].error}<p class="note bad" role="alert">Refresh failed: {dirs[''].error}. Showing the last listing.</p>{/if}
          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <ul class="tree plain" role="tree" aria-label="Project files" onkeydown={key}>
            {#each rows as r, i (r.entry ? r.entry.path : 'ph:' + r.parent)}
              {#if r.entry}
                {@const e = r.entry}
                <li role="none"><div class="t-row" class:sel={selected === e.path} style="padding-left: calc(var(--s-2) + {r.depth} * 16px)" role="treeitem" tabindex={tabStop === e.path ? 0 : -1}
                  aria-level={r.depth + 1} aria-expanded={e.kind === 'directory' ? r.open : undefined} aria-selected={selected === e.path} data-path={e.path} data-kind={e.kind}
                  onclick={ev => choose(e, ev.currentTarget)} onfocus={() => (focus = e.path)}>
                  <span class="t-ico" class:dir={e.kind === 'directory'} class:openicon={r.open} aria-hidden="true"></span>
                  <span class="truncate grow" title={e.path}>{e.name}</span>
                  {#if e.kind === 'symlink'}<span class="badge plain xs">link</span>{/if}
                  {#if e.kind !== 'directory'}<span class="faint xs nowrap">{humanSize(e.size)}</span>{/if}
                </div></li>
              {:else}
                <li role="none" class="t-ph" style="padding-left: calc(var(--s-2) + {r.depth} * 16px + 22px)"><span class={r.placeholder === 'error' ? 'bad-t' : 'faint'}>{r.placeholder === 'loading' ? 'Loading...' : r.placeholder === 'error' ? `Could not list: ${r.message}` : 'Empty directory'}</span></li>
              {/if}
            {/each}
          </ul>
        {/if}
      </div>
    </section>

    <section class="panel" aria-labelledby="pv-h" bind:this={previewPanel}>
      <header class="preview-head"><h2 id="pv-h">{inEditor ? 'Editor' : selEntry?.kind === 'directory' ? 'Directory' : 'Preview'}</h2>{#if selected}<code class="mono path-text">{selected}</code><button class="btn small" onclick={copyPath} aria-label={selEntry?.kind === 'directory' ? 'Copy directory path' : 'Copy file path'}>Copy path</button>{/if}
        {#if revealed && revealed === selected}<button type="button" class="btn small" data-detail-back onclick={backToTree}>Back to files</button>{/if}</header>
      <div class="body">
        <span role="status" class:sr={!notice}>{notice || (selEntry?.kind === 'directory' ? `Directory: ${selected}` : '')}</span>
        {#if !selected}<div class="empty left"><p>Choose a file in the tree to preview it, or a directory to list it. The controller returns a bounded, redacted text preview.</p></div>
        {:else if inEditor}
          <FileEditor project={editing.project} path={editing.path} close={() => { editing = null; read(selected); load(parentPath(selected)); }} />
        {:else if selEntry?.kind === 'directory'}
          {@const d = dirs[selected]}
          <p class="muted">{d?.loading ? 'Loading...' : d?.error ? '' : `${(d?.entries ?? []).length} ${(d?.entries ?? []).length === 1 ? 'entry' : 'entries'}`}</p>
          {#if d?.error}<p class="note bad" role="alert">Could not list {selected}: {d.error}</p>
            {#if unsafePath(selected)}<p class="hint" data-special-name>{SPECIAL}</p>{/if}{/if}
          <ul class="plain">{#each d?.entries ?? [] as e (e.path)}<li class="ev"><button class="link" onclick={() => choose(e)}>{e.name}{e.kind === 'directory' ? '/' : ''}</button><span class="faint xs">{e.kind === 'directory' ? '' : humanSize(e.size)}</span>{#if e.modified}<span class="faint xs">{relTime(e.modified, ui.now)}</span>{/if}</li>{/each}</ul>
        {:else if !preview || preview.loading}<p class="hint">Loading preview...</p>
        {:else if preview.error}
          <p class="note bad" role="alert">Could not read {preview.path}: {preview.error}</p>
          {#if unsafePath(preview.path)}<p class="hint" data-special-name>{SPECIAL}</p>{/if}
          {#if selEntry?.kind === 'symlink'}<p class="hint">This entry is a symbolic link. The controller only reads regular files inside the project directory.</p>{/if}
        {:else}
          {@const text = redactText(preview.data.text)}
          <div class="cluster" aria-label="Preview status">
            <span class="badge plain">{humanSize(selEntry?.size)}</span>
            {#if preview.data.truncated}<span class="badge warn wrap" data-tone="warn" role="status"><span class="shape" aria-hidden="true"></span>Truncated: the controller sent only the start of this file</span>{:else}<span class="badge plain">complete</span>{/if}
            {#if maskedCount(text)}<span class="badge" data-tone="info"><span class="shape" aria-hidden="true"></span>{maskedCount(text)} value{maskedCount(text) === 1 ? '' : 's'} redacted</span>{/if}
            {#if looksBinary(text)}<span class="badge warn wrap" data-tone="warn"><span class="shape" aria-hidden="true"></span>Looks binary: shown as lossy text</span>{/if}
          </div>
          <p class="hint">Secrets are redacted in this preview.<InfoNote topic="redaction in files">The controller masks secrets in the preview, and this page masks them again. Redaction cannot be switched off here. The editor requests the original file separately.</InfoNote></p>
          {#if editableText(selEntry, preview.data)}
            <div class="cluster">
              <button class="btn small primary" aria-describedby="edit-warning" onclick={() => editing = {project: ui.project, checkout: locationKey, path: selected}}>Edit file</button>
              <span class="small warn-t" id="edit-warning">The editor shows the full file, including unmasked secrets.</span>
            </div>
          {/if}
          {#if !text}<div class="empty left"><p>The file is empty.</p></div>
          {:else}<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <pre class="file" tabindex="0" aria-label="Contents of {preview.path}">{#each lines(text) as l, n (n)}<span class="ln">{n + 1}</span>{l}
{/each}</pre>{/if}
        {/if}
      </div>
    </section>
  </div>
{/if}

<style>
  .path-text { min-width: 0; overflow-wrap: anywhere; white-space: normal; }
  .preview-head { flex-wrap: wrap; }
  @media (pointer: coarse), (max-width: 760px) { .t-row { min-height: 44px; } }
</style>
