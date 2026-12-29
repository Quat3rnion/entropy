<script>
  // Git for the open project's enrolled checkout: status (GET /api/git/overview), timeline, branches and stashes.
  // The controller runs git with argument vectors in the project directory. This page never runs anything itself.
  import InfoNote from './InfoNote.svelte';
  import {untrack} from 'svelte';
  import NoProject from './NoProject.svelte';
  import Tabs from './Tabs.svelte';
  import GitTimeline from './GitTimeline.svelte';
  import GitBranches from './GitBranches.svelte';
  import GitStashes from './GitStashes.svelte';
  import {ui, projectLabel, projectRows, goTo} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {gitQuery, statusView, isNoDirectory, isNotRepo, enrolledDirectory, NO_DIRECTORY} from '../lib/git.js';
  let status = $state(null), err = $state(''), tab = $state('timeline'), token = 0, reload = $state(0);
  const st = $derived(statusView(status));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('git', () => st.known ? {tab, branch: st.branch, head: st.head, sync: st.sync, uncommitted: st.dirty} : {});
  const dir = $derived(enrolledDirectory(projectRows().rows, ui.project));
  const ssh = $derived(ui.projects?.find(p => p.id === ui.project)?.ssh_location);
  const checkout = $derived(JSON.stringify([ui.project, ssh?.profile_id, dir]));
  const noDir = $derived(isNoDirectory(err)), notRepo = $derived(isNotRepo(err));
  const tabs = [{id: 'timeline', label: 'Timeline'}, {id: 'branches', label: 'Branches'}, {id: 'stashes', label: 'Stashes'}];
  export async function refresh(force = false) {
    const p = ui.project, my = ++token; if (!p) return;
    // The project list already says no directory is enrolled: say so without a request that can only fail.
    if (!force && enrolledDirectory(projectRows().rows, p) === '') { status = null; err = `the project list says: ${NO_DIRECTORY}`; return; }
    try { const r = await api('/git/overview' + gitQuery({project: p, limit: 1})); if (my === token) { status = r.status ?? null; err = ''; } }
    catch (e) { if (my === token) { err = e.message; status = null; } }
  }
  // A write changes the status (a switch moves HEAD, a stash changes the dirty count), so every write reads it again. The other tabs read fresh data when opened.
  const changed = () => refresh();
  const reloadAll = async () => { reload++; await refresh(true); };
  // Read again when the project changes, or when its loaded record gains or loses a directory.
  $effect(() => {
    void checkout;
    status = null; err = '';
    untrack(() => refresh());
  });
</script>

{#if !ui.project}
  <NoProject text="Git uses the checkout of one project." />
{:else}
<div class="stack" data-git>
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Git</h2><InfoNote topic="the Git view" data-view-note>The checkout of {projectLabel(ui.project)}. Git runs on the {ssh ? 'remote SSH host' : 'controller host'}. Deleting a branch refuses unmerged work, and removing a card worktree refuses uncommitted files. Dropping a stash discards it, so Drop asks you to confirm first.</InfoNote></div>

  <section class="panel" aria-labelledby="gs-h" data-git-status>
    <header><h2 id="gs-h">Working copy</h2><button class="btn small" onclick={reloadAll} data-git-refresh>Refresh</button></header>
    <div class="body">
      {#if ssh}<p class="hint wrap-any">Remote SSH checkout <code>{dir}</code></p>{/if}
      {#if err && noDir && !ssh}
        <div class="empty left" data-git-nodir><h3>No project directory</h3>
          <p>Git needs a checkout. Open <b>Control Center, Project location</b> to import a local directory or choose an SSH checkout.</p>
          <div class="cluster"><button class="btn small primary" onclick={() => goTo('settings:location')} data-git-goto-location>Open Project location</button></div>
          <p class="hint xs" data-git-error>{err.startsWith('the project list') ? 'The project list from the controller has no directory for this project, so git was not asked.' : 'The controller said this project has no directory.'}</p>
          <div class="cluster"><button class="btn small" onclick={reloadAll} data-git-recheck>Ask the controller again</button></div></div>
      {:else if err}<p class="note bad" role="alert" data-git-error>{notRepo ? 'The project directory is not a git repository. ' : 'The git status could not be read. '}{err}</p>
      {:else if !st.known}<p class="hint">Reading the git status...</p>
      {:else}
        <dl class="kv small-kv git-status">
          <dt>Branch</dt><dd><code data-git-branch>{st.branch || 'unknown'}</code>{#if st.detached} <span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>detached HEAD</span>{/if}</dd>
          <dt>Upstream</dt><dd>{#if st.upstream}<code>{st.upstream}</code> {/if}<span class="badge" data-tone={st.syncTone} data-git-sync><span class="shape" aria-hidden="true"></span>{st.sync}</span></dd>
          <dt>Uncommitted</dt><dd><span class="badge" data-tone={st.dirtyTone} data-git-dirty><span class="shape" aria-hidden="true"></span>{st.dirty} {st.dirty === 1 ? 'file' : 'files'}</span></dd>
          <dt>HEAD</dt><dd><code data-git-head>{st.head || 'none'}</code></dd>
        </dl>
      {/if}
    </div>
  </section>

  {#if !err && st.known}
    <div class="toolbar"><Tabs {tabs} bind:value={tab} label="Git views" idPrefix="git" /></div>
    <div id="git-panel" role="tabpanel" aria-labelledby="git-{tab}">
      {#key `${checkout}|${reload}`}
        {#if tab === 'timeline'}<GitTimeline project={ui.project} />
        {:else if tab === 'branches'}<GitBranches project={ui.project} status={st} onchanged={changed} />
        {:else}<GitStashes project={ui.project} status={st} onchanged={changed} />{/if}
      {/key}
    </div>
  {/if}
</div>
{/if}
