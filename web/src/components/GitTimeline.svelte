<script>
  // Commit timeline (GET /api/git/timeline) with graph lanes drawn from its graph rows, and file history (GET /api/git/file_history).
  // Rows open the commit detail. Paging: the controller's `since` cursor is used only where it is exact (first parent on, current branch);
  // otherwise the page asks again with a bigger limit, up to 200.
  import InfoNote from './InfoNote.svelte';
  import {untrack, tick} from 'svelte';
  import {listDetail, stacked} from '../lib/listDetail.js';
  import Combo from './Combo.svelte';
  import GitGraphCell from './GitGraphCell.svelte';
  import GitCommit from './GitCommit.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {relTime, clock} from '../lib/format.js';
  import {gitQuery, rawSafe, pathSafe, layoutGraph, cursorExact, mergeCommits, refTone, refLabel, refKind, branchOptions, groupBranches, commitStat, LIMITS, MAX_LIMIT, FIRST_PARENT_NOTE} from '../lib/git.js';
  let {project} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let firstParent = $state(true), branch = $state(''), limit = $state(40), commits = $state(null), graph = $state([]), hasMore = $state(false), head = $state(''), err = $state(''), loading = $state(false);
  let branches = $state(null), branchErr = $state(''), sel = $state(null), history = $state(''), hist = $state(null), histErr = $state(''), token = 0, htoken = 0;
  const lay = $derived(layoutGraph(graph, {firstParent}));
  const byRow = $derived(new Map(lay.rows.map(r => [r.sha, r])));
  const exact = $derived(cursorExact({firstParent, branch}));
  const localB = $derived(groupBranches(branches ?? []).local);
  const bOpts = $derived(branchOptions(localB));
  const localNames = $derived(new Set(localB.map(b => b.name)));
  async function load(more = false) {
    const my = ++token; loading = true; if (!more) { err = ''; }
    const useCursor = more && exact && commits?.length;
    const n = more && !useCursor ? Math.min(MAX_LIMIT, (commits?.length ?? 0) + limit) : limit;
    try {
      const r = await api('/git/timeline' + gitQuery({project, limit: n, first_parent: firstParent ? 1 : 0, branch: branch && rawSafe(branch) ? branch : '', since: useCursor ? commits.at(-1).short_sha : ''}), {timeout: 30000});
      if (my !== token) return;
      const rows = Array.isArray(r.commits) ? r.commits : [], g = Array.isArray(r.graph) ? r.graph : [];
      if (useCursor) { commits = mergeCommits(commits, rows); const seen = new Set(graph.map(x => x.sha)); graph = [...graph, ...g.filter(x => !seen.has(x.sha))]; }
      else { commits = rows; graph = g; }
      hasMore = !!r.has_more && commits.length < (useCursor ? Infinity : MAX_LIMIT); head = String(r.branch ?? '');
    } catch (e) { if (my === token) { err = e.message; if (!more) { commits = []; graph = []; } } } finally { if (my === token) loading = false; }
  }
  async function loadBranches() { try { branches = await api('/git/branches' + gitQuery({project})); branchErr = ''; } catch (e) { branchErr = e.message; branches = []; } }
  $effect(() => { void [firstParent, branch, limit]; sel = null; untrack(() => load()); });
  $effect(() => { untrack(loadBranches); });
  async function openHistory(path) {
    if (!pathSafe(path)) return; history = path; hist = null; sel = null; histErr = ''; const my = ++htoken;
    try { const r = await api('/git/file_history' + gitQuery({project, path, limit: 50}), {timeout: 20000}); if (my === htoken) hist = Array.isArray(r) ? r : []; } catch (e) { if (my === htoken) histErr = e.message; }
  }
  const closeHistory = () => { history = ''; hist = null; };
  // 2.02: below the container breakpoint the commit detail stacks under the long timeline. Opening a commit moves focus to its heading;
  // Back (or Close) returns focus and the scroll position to the commit row.
  const nav = listDetail();
  let listPanel = $state(), detailBox = $state(), revealed = $state('');
  const rowSel = sha => `[data-git-timeline] [data-commit="${CSS.escape(sha)}"] .git-open`;
  async function openCommit(c, opener) {
    // A second press toggles the commit off in the split view; on a stacked layout it shows the detail again.
    if (sel?.sha === c.sha && !stacked(listPanel, detailBox)) { sel = null; revealed = ''; nav.reset(); return; }
    sel = c;
    const ok = await nav.reveal({list: listPanel, detail: () => detailBox, opener, selector: rowSel(c.short_sha), show: tick});
    revealed = ok && sel?.sha === c.sha ? c.sha : '';
  }
  function closeCommit() { sel = null; revealed = ''; nav.back(); }
  function backToCommits() { revealed = ''; nav.back(); }
  const capReached = $derived(!exact && commits && commits.length >= MAX_LIMIT && hasMore);
</script>

{#snippet row(c, g, inHistory = false)}
  {@const st = commitStat(c, {history: inHistory})}
  <li class="git-row" class:sel={sel?.sha === c.sha} data-commit={c.short_sha}>
    {#if g}<GitGraphCell row={g} lanes={lay.lanes} clipped={lay.clipped} />{/if}
    <button class="git-open" aria-pressed={sel?.sha === c.sha} onclick={e => openCommit(c, e.currentTarget)}>
      <span class="git-line"><code class="git-sha">{c.short_sha}</code><span class="fr-title">{c.subject}</span></span>
      <span class="fr-meta"><span>{c.author}</span><time datetime={c.at} title={clock(c.at)}>{relTime(c.at, ui.now)}</time>
        {#if c.files_changed}<span data-stat data-lines={st.known ? 'counted' : 'unknown'}>{c.files_changed} {c.files_changed === 1 ? 'file' : 'files'} {#if st.known}<span class="git-ins">+{st.ins}</span> <span class="git-del">-{st.del}</span>{:else}<span class="faint">lines not counted</span>{/if}</span>{/if}
        {#each c.refs ?? [] as r (r.kind + r.name)}<span class="badge wrap" data-tone={refTone(refKind(r, localNames))} data-ref={refKind(r, localNames)}><span class="shape" aria-hidden="true"></span>{refLabel(r)}</span>{/each}</span>
    </button>
  </li>
{/snippet}

<div class="stack" data-git-timeline>
  {#if !history}
    <div class="git-filters">
      <label class="check" data-first-parent><input type="checkbox" bind:checked={firstParent}> First parent only</label>
      <Combo label="Branch" bind:value={branch} options={bOpts} clearable loading={branches === null && !branchErr} error={branchErr} empty="No local branches." placeholder={head ? `Current (${head})` : 'Current branch'} />
      <div class="field"><span id="gl-l-{uid}">Per page</span><div class="seg" role="group" aria-labelledby="gl-l-{uid}">{#each LIMITS as n (n)}<button type="button" aria-pressed={limit === n} onclick={() => (limit = n)}>{n}</button>{/each}</div></div>
    </div>
    <p class="hint xs" data-fp-note>{firstParent ? FIRST_PARENT_NOTE : 'Every branch and tag is shown (git log --all). Lanes are drawn from the parent links of the loaded commits only, so a lane can end where the page ends.'}</p>
  {/if}

  <div class="git-grid">
    <section class="panel" aria-labelledby="gt-h-{uid}" bind:this={listPanel}>
      {#if history}
        <header><h2 id="gt-h-{uid}">History of <code class="wrap-any" data-history-path>{history}</code></h2><button class="btn small" onclick={closeHistory} data-history-back>Back to the timeline</button></header>
        <div class="body">
          <p class="hint xs">Newest first.<InfoNote topic="file history">Commits that changed this file, newest first, following renames. When the controller does not count the lines of a commit, the row says so.</InfoNote></p>
          {#if histErr}<p class="note bad" role="alert" data-history-error>The file history could not be read: {histErr}</p>
          {:else if !hist}<p class="hint">Reading the file history...</p>
          {:else if !hist.length}<p class="hint" data-history-empty>No commit changed this path.</p>
          {:else}<ul class="git-list" aria-label="Commits that changed {history}" data-history>{#each hist as c (c.sha)}{@render row(c, null, true)}{/each}</ul>{/if}
        </div>
      {:else}
        <header><h2 id="gt-h-{uid}">Commits {#if commits}<span class="count" data-commit-count>{commits.length}</span>{/if}</h2><span class="faint xs">{branch || head || 'current branch'}{firstParent ? ', first parent' : ', all branches'}</span></header>
        <div class="body">
          {#if err}<p class="note bad" role="alert" data-timeline-error>The timeline could not be read: {err}</p>{/if}
          {#if commits === null && !err}<p class="hint">Reading the timeline...</p>
          {:else if commits && !commits.length && !err}<p class="hint" data-timeline-empty>No commits yet on this branch.</p>
          {:else if commits?.length}
            {#if lay.clipped}<p class="hint xs" data-lanes-clipped>More than {lay.lanes} lanes are open; commits on the extra lanes are drawn on the last one.</p>{/if}
            <ul class="git-list" aria-label="Commits, newest first">{#each commits as c (c.sha)}{@render row(c, byRow.get(c.sha))}{/each}</ul>
            <div class="cluster"><span class="faint xs" data-page-info>{commits.length} shown{hasMore ? ', more in the repository' : ', all loaded'}</span>
              {#if hasMore}<button class="btn small" disabled={loading} onclick={() => load(true)} data-more>{loading ? 'Loading...' : 'Load more'}</button>{/if}</div>
            {#if capReached}<p class="hint xs" data-cap>The page shows at most {MAX_LIMIT} commits in this mode. Turn on First parent only (or clear the branch) to page further back.</p>{/if}
          {/if}
        </div>
      {/if}
    </section>
    <div class="stack" bind:this={detailBox}>
      {#if sel}
        {#if revealed === sel.sha}<div><button type="button" class="btn small" data-detail-back onclick={backToCommits}>Back to commits</button></div>{/if}
        <GitCommit {project} commit={sel} onclose={closeCommit} onhistory={p => { revealed = ''; nav.reset(); openHistory(p); }} />
      {:else}<p class="hint" data-commit-hint>Choose a commit to see its files and patch.</p>{/if}
    </div>
  </div>
</div>
