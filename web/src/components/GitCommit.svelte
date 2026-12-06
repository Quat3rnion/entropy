<script>
  // One commit: changed files (with +/- and binary marks) and its bounded patch (GET /api/git/commit). Each file links to its history.
  import GitDiff from './GitDiff.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {relTime, clock} from '../lib/format.js';
  import {gitQuery, shaSafe, commitView, patchPaths, refTone, refLabel, pathSafe} from '../lib/git.js';
  let {project, commit, onclose, onhistory} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let data = $state(null), err = $state(''), forSha = '';
  const v = $derived(data ? commitView(data) : null);
  const inPatch = $derived(v ? patchPaths(v.patch) : new Set());
  const merge = $derived((commit?.parents?.length ?? 0) > 1);
  async function load(sha) {
    data = null; err = '';
    if (!shaSafe(sha)) { err = 'This commit id cannot be sent safely.'; return; }
    try { const r = await api('/git/commit' + gitQuery({project, sha}), {timeout: 20000}); if (forSha === sha) data = r; } catch (e) { if (forSha === sha) err = e.message; }
  }
  $effect(() => { const s = commit?.sha; if (s && s !== forSha) { forSha = s; load(s); } });
  const jump = p => document.getElementById('gd-' + String(p).replace(/[^A-Za-z0-9_-]/g, '_'))?.scrollIntoView({block: 'start'});
</script>

<section class="panel" aria-labelledby="gc-h-{uid}" data-git-commit={commit.sha}>
  <header><h2 id="gc-h-{uid}"><code>{commit.short_sha}</code> <span class="fr-title">{commit.subject}</span></h2><button class="btn small ghost" onclick={onclose} aria-label="Close the commit">Close</button></header>
  <div class="body">
    <dl class="kv small-kv">
      <dt>Author</dt><dd>{commit.author}{#if commit.email} <span class="faint">&lt;{commit.email}&gt;</span>{/if}</dd>
      <dt>Date</dt><dd><time datetime={commit.at} title={clock(commit.at)}>{relTime(commit.at, ui.now)}</time></dd>
      <dt>Commit</dt><dd><code class="wrap-any" data-full-sha>{commit.sha}</code></dd>
      <dt>Parents</dt><dd>{#if commit.parents?.length}{#each commit.parents as p (p)}<code>{p.slice(0, 9)}</code> {/each}{#if commit.parents.length > 1}<span class="faint xs">merge commit; the patch is against the first parent</span>{/if}{:else}<span class="muted">none (root commit)</span>{/if}</dd>
      {#if commit.refs?.length}<dt>Refs</dt><dd class="badges">{#each commit.refs as r (r.kind + r.name)}<span class="badge wrap" data-tone={refTone(r.kind)}><span class="shape" aria-hidden="true"></span>{refLabel(r)}</span>{/each}</dd>{/if}
    </dl>
    {#if err}<p class="note bad" role="alert" data-commit-error>The commit could not be read: {err}</p>
    {:else if !v}<p class="hint">Reading the commit...</p>
    {:else}
      <h3>Changed files <span class="count" data-file-count>{v.files.length}</span> <span class="faint xs" data-commit-lines>{#if v.ins === null}lines not counted{:else}<span class="git-ins">+{v.ins}</span> <span class="git-del">-{v.del}</span>{/if}</span></h3>
      {#if v.capped}<p class="hint xs">The controller lists at most 200 files per commit.</p>{/if}
      {#if !v.files.length}<p class="hint">No file changed (an empty or merge commit).</p>
      {:else}
        <div class="table-wrap free"><table class="data git-files">
          <thead><tr><th>File</th><th class="num">Added</th><th class="num">Removed</th><th><span class="sr">Actions</span></th></tr></thead>
          <tbody>{#each v.files as f (f.path)}
            <tr data-file={f.path}><td data-label="File" class="wrap"><code class="wrap-any">{f.path}</code>{#if f.binary} <span class="badge plain">binary</span>{/if}</td>
              <td data-label="Added" class="num git-ins">{f.binary ? '-' : f.ins === null ? 'not counted' : '+' + f.ins}</td><td data-label="Removed" class="num git-del">{f.binary ? '-' : f.del === null ? 'not counted' : '-' + f.del}</td>
              <td data-label="Actions"><span class="cluster">{#if inPatch.has(f.path)}<button class="btn small" onclick={() => jump(f.path)} aria-label="Diff of {f.path}" data-file-diff>Diff</button>{:else}<span class="faint xs" data-no-patch>no patch lines</span>{/if}
                {#if pathSafe(f.path)}<button class="btn small" onclick={() => onhistory(f.path)} data-file-history>History</button>{:else}<span class="faint xs" title="The path has characters the controller cannot receive unchanged">no history</span>{/if}</span></td></tr>
          {/each}</tbody></table></div>
      {/if}
      <h3>Patch</h3>
      <GitDiff patch={v.patch} truncated={v.truncated} {merge} files={v.files.length} onhistory={p => (pathSafe(p) ? onhistory(p) : null)} />
    {/if}
  </div>
</section>

<style>
  /* On a phone, one file is one compact block: the path on its own line, then the counts and the actions on one line. */
  @media (max-width: 640px) {
    table.data.git-files tr { display: flex; flex-wrap: wrap; align-items: center; gap: var(--s-1) var(--s-3); }
    table.data.git-files td { display: block; width: auto; padding: 0; }
    table.data.git-files td:first-child { flex: 1 0 100%; }
    table.data.git-files td[data-label]::before { content: none; }
  }
</style>
