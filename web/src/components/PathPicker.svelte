<script>
  // Directory browser for choosing a path on the controller host. Roots come from GET /api/fs/roots, folders from
  // GET /api/fs/browse. The controller keeps every path inside its allowed roots; nothing is typed.
  import InfoNote from './InfoNote.svelte';
  import {tick} from 'svelte';
  import {api} from '../lib/api.js';
  import {pathTypeahead} from '../lib/pathTypeahead.js';
  import {pickerCrumbs, encPath, unsafePath} from '../lib/format.js';
  let {title = 'Choose a directory', initial = '', projectImport = false, onselect, onclose} = $props();
  let projectRoots = $state([]);
  const blocked = $derived(projectRoots.find(r => r.path === path && r.can_import !== true));
  let roots = $state(null), rootsError = $state(''), path = $state(''), entries = $state(null), error = $state(''), loading = $state(false), dialog = $state(), token = 0;
  const crumbs = $derived(pickerCrumbs(roots ?? [], path));
  const dirs = $derived((entries ?? []).filter(e => e.kind === 'directory'));
  const hidden = $derived((entries ?? []).length - dirs.length);
  const opener = typeof document !== 'undefined' ? document.activeElement : null;
  const portal = node => { document.body.appendChild(node); return {destroy() { node.remove(); }}; };
  let matchName = pathTypeahead(), copyNote = $state('');
  async function copyPath() {
    const current = path;
    try { await navigator.clipboard.writeText(current); if (current === path) copyNote = 'Path copied.'; }
    catch { if (current === path) copyNote = 'Copy failed. Select and copy the path instead.'; }
  }

  async function loadRoots() {
    try {
      if (projectImport) {
        const list = await api('/fs/project-roots');
        if (!Array.isArray(list) || list.some(r => !r?.path?.startsWith('/'))) throw new Error('The controller did not return a valid list of project roots.');
        projectRoots = list;
        roots = projectRoots.map(r => r.path);
      } else roots = await api('/fs/roots');
      rootsError = '';
    } catch (e) { rootsError = e.message; roots = []; }
    if (initial && roots?.some(r => initial === r || initial.startsWith(r + '/'))) await go(initial);
  }
  async function go(p) {
    const t = ++token; path = p; error = ''; entries = null; loading = !!p; copyNote = ''; matchName = pathTypeahead();
    if (!p) { await tick(); (dialog?.querySelector('[data-first]') ?? dialog)?.focus(); return; }
    try { const r = await api('/fs/browse?path=' + encPath(p)); if (t === token) entries = r; } catch (e) { if (t === token) error = e.message; }
    // Keep focus inside the dialog: the clicked row is gone after a reload, so fall back to the first row or the dialog itself.
    if (t === token) { loading = false; await tick(); (dialog?.querySelector('[data-first]') ?? dialog)?.focus(); }
  }
  $effect(() => { loadRoots(); tick().then(() => dialog?.querySelector('[data-first], button')?.focus()); return () => opener?.focus?.(); });
  const up = () => { const c = crumbs; go(c.length > 1 ? c[c.length - 2].path : ''); };
  function key(e) {
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); onclose(); return; }
    if (e.key === 'Tab') {
      const f = [...dialog.querySelectorAll('button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), summary, [tabindex]:not([tabindex="-1"])')].filter(x => (x.checkVisibility?.() ?? (x.offsetParent !== null || getComputedStyle(x).position === 'fixed')) && !x.closest('[inert], [hidden]'));
      if (!f.length) return; const first = f[0], last = f[f.length - 1];
      if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); } else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
    } else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && e.target.closest('.pk-list')) {
      e.preventDefault(); const rows = [...dialog.querySelectorAll('.pk-list button')]; const i = rows.indexOf(document.activeElement);
      rows[Math.max(0, Math.min(rows.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))]?.focus();
    } else if (e.target.closest('.pk-list')) {
      const rows = [...dialog.querySelectorAll('.pk-row')];
      const n = matchName(e, rows.map(row => row.querySelector('.grow').textContent.trim().split('/').filter(Boolean).at(-1) || '/'), rows.indexOf(document.activeElement));
      if (n >= 0) { e.preventDefault(); rows[n].focus(); }
    }
  }
</script>

<!-- Escape works even when focus was lost (for example after a reload of the list). -->
<svelte:window onkeydown={e => { if (e.key === 'Escape' && !e.defaultPrevented) { e.preventDefault(); onclose(); } }} />
<!-- svelte-ignore a11y_click_events_have_key_events -->
<div class="scrim palette-scrim" role="presentation" use:portal onclick={onclose}></div>
<div class="dialog" role="dialog" aria-modal="true" aria-labelledby="pk-title" tabindex="-1" use:portal bind:this={dialog} onkeydown={key}>
  <header class="dialog-head"><h2 id="pk-title">{title}</h2><button class="btn small ghost" onclick={onclose} aria-label="Close the directory browser">Close</button></header>
  <nav class="pk-crumbs" aria-label="Location">
    <ol class="plain cluster">
      <li><button class="link" onclick={() => go('')} aria-current={!path ? 'location' : undefined}>Roots</button></li>
      {#each crumbs as c (c.path)}<li class="cluster"><span class="faint" aria-hidden="true">/</span><button class="link" onclick={() => go(c.path)} title={c.path} aria-current={c.path === path ? 'location' : undefined}>{c.name}</button></li>{/each}
    </ol>
  </nav>
  <div class="dialog-body">
    <span class:sr={!copyNote} role="status">{copyNote || (path ? `${loading ? 'Opening' : error ? 'Unavailable' : 'Directory'}: ${path}` : 'Allowed roots')}</span>
    {#if rootsError}<p class="note bad" role="alert">The allowed roots could not be loaded: {rootsError}</p>
    {:else if roots === null}<p class="hint">Loading roots...</p>
    {:else if !path}
      {#if !roots.length}<div class="note warn"><b>The controller allows no browse roots.</b> Set <code>ENTROPY_FS_ROOTS</code> on the controller host (colon separated absolute paths). Nothing can be chosen until it is set.</div>
      {:else}<p class="hint">Allowed roots on the controller host.<InfoNote topic="allowed roots">Allowed roots on the controller host. The controller refuses any path outside them.</InfoNote></p>
        <ul class="plain pk-list" aria-label="Allowed roots">{#each roots as r, i (r)}<li><button class="pk-row" data-first={i === 0 || undefined} onclick={() => go(r)}><span class="pk-ico" aria-hidden="true"></span><span class="truncate grow" title={r}>{r}</span></button></li>{/each}</ul>{/if}
    {:else if error}<p class="note bad wrap-any" role="alert">Could not open {path}: {error} {projectImport ? 'Check that the controller account can read and enter this folder on the host.' : ''}</p>
    {:else if loading || entries === null}<p class="hint">Loading {path}...</p>
    {:else}
      <p class="small muted path-line">{path} <button class="btn small" onclick={copyPath}>Copy path</button></p>
      {#if blocked}<p class="note warn wrap-any" role="status">Choose a subfolder or a root that is itself a Git checkout. This root is for browsing only. {blocked.problem}</p>{/if}
      {#if !dirs.length}<div class="empty left"><p>No sub-directories here.{hidden ? ` ${hidden} ${hidden === 1 ? 'file is' : 'files are'} not shown.` : ''} {blocked ? 'Use New to create a project in a writable root.' : 'You can still choose this directory.'}</p></div>
      {:else}<ul class="plain pk-list" aria-label="Directories in {path}">{#each dirs as d, i (d.path)}<li><button class="pk-row" data-first={i === 0 || undefined} onclick={() => go(d.path)}><span class="pk-ico" aria-hidden="true"></span><span class="truncate grow" title={d.path}>{d.name}</span>{#if unsafePath(d.path)}<span class="badge warn xs" title="The controller does not decode spaces or special characters in paths, so this folder may not open">special name</span>{/if}</button></li>{/each}</ul>
        {#if hidden}<p class="faint xs">{hidden} {hidden === 1 ? 'file is' : 'files are'} not shown. Hidden folders, target and node_modules are not listed by the controller.</p>{/if}{/if}
    {/if}
  </div>
  <footer class="dialog-foot">
    <button class="btn small" onclick={up} disabled={!path}>Up</button>
    <span class="grow"></span>
    <button class="btn small ghost" onclick={onclose}>Cancel</button>
    <button class="btn small primary" disabled={!path || !!blocked || !!error || loading || entries === null} onclick={() => onselect(path)}>Choose this directory</button>
  </footer>
</div>

<style>
  .path-line, .pk-row .grow { overflow-wrap: anywhere; white-space: normal; }
  .dialog-body { grid-template-columns: minmax(0, 1fr); }
  @media (pointer: coarse), (max-width: 760px) { .pk-row { min-height: 44px; } }
</style>
