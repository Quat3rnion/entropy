<script>
  // Branches (GET /api/git/branches) and the four branch writes the controller allows (POST /api/git/branches): create, create and switch,
  // switch, and delete. Delete is `git branch -d`: git itself refuses an unmerged branch, and the controller refuses main and master.
  import {untrack} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Dialog from './Dialog.svelte';
  import {ui, submit, cardChoices, selectCard, projectRows} from '../lib/store.svelte.js';
  import {api, post, outcomeUnknown} from '../lib/api.js';
  import {relTime, clock, shortId} from '../lib/format.js';
  import {gitQuery, enrolledDirectory, groupBranches, branchNameProblem, cardOfBranch, DEFAULT_BRANCHES, UNAVAILABLE_NOTE} from '../lib/git.js';
  let {project, status, onchanged} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let list = $state(null), err = $state(''), name = $state(''), touched = $state(false), formErr = $state(''), rowErr = $state({}), done = $state(''), confirm = $state(null), confirmErr = $state('');
  const g = $derived(groupBranches(list ?? []));
  const problem = $derived(branchNameProblem(name));
  const exists = $derived((list ?? []).some(b => b.name === name.trim()));
  const card = id => cardChoices().find(c => c.id === id);
  // The main checkout is the enrolled directory itself. Only a linked worktree in another directory is called a worktree.
  const mainDir = $derived(enrolledDirectory(projectRows().rows, project) || '');
  const samePath = (a, b) => !!a && !!b && String(a).replace(/\/+$/, '') === String(b).replace(/\/+$/, '');
  const linked = b => !!b.worktree && !samePath(b.worktree, mainDir);
  async function load() { try { list = await api('/git/branches' + gitQuery({project})); err = ''; } catch (e) { err = e.message; list = []; } }
  $effect(() => { untrack(load); });
  async function act(action, branch, msg) {
    const ok = await submit(async () => { const r = await post('/git/branches', {project_id: project, action, name: branch}); done = msg; await load(); return r; }, msg, branch);
    return ok;
  }
  async function create(switchTo) {
    touched = true; if (problem || exists) return; formErr = '';
    const n = name.trim(); const ok = await act(switchTo ? 'checkout_new' : 'create', n, switchTo ? `Created ${n} and switched to it.` : `Created ${n} at the current commit.`);
    if (ok) { name = ''; touched = false; if (switchTo) await onchanged?.(); } else formErr = ui.failure;
  }
  async function checkout() {
    const b = confirm; if (!b) return; confirmErr = '';
    const ok = await act('checkout', b.name, `Switched to ${b.name}.`);
    if (ok) { confirm = null; await onchanged?.(); } else confirmErr = ui.failure;
  }
  async function remove(b) { rowErr[b.name] = ''; const ok = await act('delete', b.name, `Deleted ${b.name}.`); if (!ok) rowErr[b.name] = ui.failure; }
  const openCard = id => { ui.view = 'board'; selectCard(id, 'workspace'); };
</script>

{#snippet branchRow(b, remote)}
  {@const cid = cardOfBranch(b.name)}{@const c = cid ? card(cid) : null}
  <li class="item-card" data-branch={b.name} data-current={String(!!b.current)}>
    <div class="between"><span class="cluster"><code class="git-bname wrap-any">{b.name}</code>
        {#if b.current}<span class="badge" data-tone="accent" data-current-mark><span class="shape" aria-hidden="true"></span>current</span>{/if}
        {#if remote}<span class="badge plain">remote-tracking</span>{/if}
        {#if cid}<span class="badge plain" data-card-branch>card worktree</span>{/if}</span>
      <code class="faint xs">{b.head}</code></div>
    <p class="git-last"><span class="fr-title">{b.last_commit_subject || 'no subject'}</span> <span class="faint xs">by {b.last_commit_author || 'unknown'} · Last commit: {#if b.last_commit_at}<time datetime={b.last_commit_at}>{relTime(b.last_commit_at, ui.now)} ({clock(b.last_commit_at)})</time>{:else}time unavailable{/if}</span></p>
    <dl class="kv small-kv">
      {#if !remote}<dt>Upstream</dt><dd>{#if b.upstream}<code>{b.upstream}</code> <span class="badge" data-tone={b.ahead || b.behind ? 'info' : 'ok'} data-ab><span class="shape" aria-hidden="true"></span>{b.ahead || b.behind ? `${b.ahead} ahead, ${b.behind} behind` : 'up to date'}</span>{:else}<span class="muted">none</span>{/if}</dd>{/if}
      {#if linked(b)}<dt>Worktree</dt><dd><code class="wrap-any" data-worktree-path>{b.worktree}</code></dd>{:else if b.worktree}<dt>Checkout</dt><dd data-main-checkout>Main checkout of this project</dd>{/if}
      {#if cid}<dt>Card</dt><dd>{#if c}<button class="link" onclick={() => openCard(cid)}>{c.title}</button>{:else}<code>{shortId(cid)}</code> <span class="faint xs">not in the loaded card list</span>{/if}</dd>{/if}
    </dl>
    {#if !remote && !b.current}
      <div class="cluster row-acts">
        <button class="btn small" disabled={ui.busy || !!b.worktree} onclick={() => { confirm = b; confirmErr = ''; }} aria-label="Switch to {b.name}" data-checkout>Switch to</button>
        {#if DEFAULT_BRANCHES.includes(b.name)}<span class="faint xs">The default branch cannot be deleted here.</span>
        {:else if b.worktree}<span class="faint xs">Checked out in a worktree: remove the worktree first.</span>
        {:else}<ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy} onconfirm={() => remove(b)} />{/if}
      </div>
    {/if}
    {#if rowErr[b.name]}<p class="note {outcomeUnknown(rowErr[b.name]) ? 'warn' : 'bad'}" role="alert" data-branch-error><b>{outcomeUnknown(rowErr[b.name]) ? 'Result not known.' : 'Git refused.'}</b> {rowErr[b.name]}</p>{/if}
  </li>
{/snippet}

<div class="stack" data-git-branches>
  <section class="panel" aria-labelledby="gbn-h-{uid}">
    <header><h2 id="gbn-h-{uid}">New branch</h2></header>
    <form class="body form" aria-label="New branch" onsubmit={e => { e.preventDefault(); create(false); }}>
      <div class="git-new">
        <label class="field"><span>Name</span><input bind:value={name} oninput={() => (touched = true)} placeholder="feature/short-name" autocomplete="off" spellcheck="false" data-branch-name></label>
        <button class="btn" disabled={ui.busy || !!problem || exists} data-create>Create</button>
        <button type="button" class="btn primary" disabled={ui.busy || !!problem || exists} onclick={() => create(true)} data-create-switch>Create and switch</button>
      </div>
      {#if touched && (problem || exists)}<p class="hint bad-t" data-problem>{problem || 'A branch with this name exists.'}</p>{/if}
      <p class="hint xs">Both start at the current commit{status?.branch ? ` of ${status.branch}` : ''}. Create and switch takes uncommitted changes along{status?.dirty ? ` (${status.dirty} ${status.dirty === 1 ? 'file' : 'files'} now)` : ''}.</p>
      {#if formErr}<p class="note bad" role="alert" data-create-error>{formErr}</p>{/if}
    </form>
  </section>

  <section class="panel" aria-labelledby="gbl-h-{uid}">
    <header><h2 id="gbl-h-{uid}">Branches {#if list}<span class="count" data-branch-count>{list.length}</span>{/if}</h2><button class="btn small" onclick={load}>Refresh</button></header>
    <div class="body">
      <p class="hint xs" data-unavailable>{UNAVAILABLE_NOTE}</p>
      {#if done}<p class="note ok" role="status" data-branch-done>{done}</p>{/if}
      {#if err}<p class="note bad" role="alert" data-branches-error>The branches could not be read: {err}</p>
      {:else if !list}<p class="hint">Reading branches...</p>
      {:else if !list.length}<p class="hint" data-no-branches>No branches. An empty repository has no commit yet.</p>
      {:else}
        <h3 class="eyebrow">Local <span class="count">{g.local.length}</span></h3>
        <ul class="plain stack tight" aria-label="Local branches">{#each g.local as b (b.name)}{@render branchRow(b, false)}{/each}</ul>
        {#if g.remote.length}<h3 class="eyebrow">Remote-tracking <span class="count">{g.remote.length}</span></h3>
          <p class="hint xs">Read-only copies of the remotes ({g.remotes.join(', ')}). Which rows are remote is inferred from upstream names: the controller does not say.</p>
          <ul class="plain stack tight" aria-label="Remote-tracking branches">{#each g.remote as b (b.name)}{@render branchRow(b, true)}{/each}</ul>{/if}
      {/if}
    </div>
  </section>
</div>

{#if confirm}
  <Dialog title="Switch to {confirm.name}?" onclose={() => (confirm = null)} label="Cancel the switch">
    <p data-checkout-intro>The checkout of this project moves to <code>{confirm.name}</code>. Agents that work in this checkout see that branch from now on. Card worktrees are not affected.</p>
    {#if status?.dirty}<p class="note warn" role="status" data-dirty-warn><b>{status.dirty} uncommitted {status.dirty === 1 ? 'file' : 'files'}.</b> They come along to {confirm.name}. If they conflict with it, git refuses the switch and nothing changes. Stash them first to keep them apart.</p>
    {:else}<p class="hint">There are no uncommitted changes.</p>{/if}
    {#if confirmErr}<p class="note {outcomeUnknown(confirmErr) ? 'warn' : 'bad'}" role="alert" data-checkout-error><b>{outcomeUnknown(confirmErr) ? 'Result not known.' : 'Git refused.'}</b> {confirmErr}</p>{/if}
    {#snippet foot()}<button class="btn primary" disabled={ui.busy} onclick={checkout} data-checkout-confirm>Switch to {confirm.name}</button><button class="btn" onclick={() => (confirm = null)} data-autofocus>Cancel</button>{/snippet}
  </Dialog>
{/if}
