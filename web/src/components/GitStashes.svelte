<script>
  // Stashes (GET /api/git/stashes) and their writes (POST /api/git/stashes): push, apply (keeps the stash), pop (applies, then drops) and drop.
  // Rows are keyed by the stash commit, because indexes shift after a pop or drop.
  import {untrack} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Dialog from './Dialog.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, outcomeUnknown} from '../lib/api.js';
  import {relTime, clock} from '../lib/format.js';
  import {gitQuery, stashRef, withPositions, indexMismatch} from '../lib/git.js';
  let {project, status, onchanged} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let list = $state(null), err = $state(''), msg = $state(''), pushErr = $state(''), rowErr = $state({}), done = $state(''), pop = $state(null), popErr = $state('');
  const tooLong = $derived([...msg].length > 300);
  async function load() { try { list = withPositions(await api('/git/stashes' + gitQuery({project}))); err = ''; } catch (e) { err = e.message; list = []; } }
  $effect(() => { untrack(load); });
  async function act(action, extra, okMsg, key) {
    const ok = await submit(async () => { const r = await post('/git/stashes', {project_id: project, action, ...extra}); done = okMsg; await load(); await onchanged?.(); return r; }, okMsg, key);
    return ok;
  }
  async function push() { pushErr = ''; const ok = await act('push', {message: msg.trim() || 'stashed from Entropy'}, 'Stashed the uncommitted changes, untracked files included.', 'stash'); if (ok) msg = ''; else pushErr = ui.failure; }
  async function apply(s) { rowErr[s.sha] = ''; const ok = await act('apply', {index: s.index}, `Applied ${stashRef(s)}. It stays in the list.`, stashRef(s)); if (!ok) rowErr[s.sha] = ui.failure; }
  async function drop(s) { rowErr[s.sha] = ''; const ok = await act('drop', {index: s.index}, `Dropped ${stashRef(s)}.`, stashRef(s)); if (!ok) rowErr[s.sha] = ui.failure; }
  async function doPop() { const s = pop; if (!s) return; popErr = ''; const ok = await act('pop', {index: s.index}, `Popped ${stashRef(s)}: applied and removed from the list.`, stashRef(s)); if (ok) pop = null; else popErr = ui.failure; }
</script>

<div class="stack" data-git-stashes>
  <section class="panel" aria-labelledby="gsp-h-{uid}">
    <header><h2 id="gsp-h-{uid}">Stash changes</h2></header>
    <form class="body form" aria-label="Stash changes" onsubmit={e => { e.preventDefault(); if (!tooLong && status?.dirty) push(); }}>
      <div class="git-new"><label class="field"><span>Message (optional)</span><input bind:value={msg} placeholder="What these changes are" autocomplete="off" data-stash-message></label>
        <button class="btn primary" disabled={ui.busy || tooLong || !status?.dirty} data-stash-push>Stash {status?.dirty ? `${status.dirty} ${status.dirty === 1 ? 'file' : 'files'}` : 'changes'}</button></div>
      <p class="hint xs">{status?.dirty ? 'Takes every uncommitted change, untracked files included, and leaves the checkout clean.' : 'The checkout has no uncommitted changes, so there is nothing to stash.'}</p>
      {#if tooLong}<p class="hint bad-t" data-problem>The message is longer than 300 characters.</p>{/if}
      {#if pushErr}<p class="note bad" role="alert" data-stash-error>{pushErr}</p>{/if}
    </form>
  </section>

  <section class="panel" aria-labelledby="gsl-h-{uid}">
    <header><h2 id="gsl-h-{uid}">Stashes {#if list}<span class="count" data-stash-count>{list.length}</span>{/if}</h2><button class="btn small" onclick={load}>Refresh</button></header>
    <div class="body">
      <p class="hint xs" data-stash-note><b>Apply</b> keeps the stash, so it is the safe choice. If the changes conflict, git leaves conflict markers in the checkout and the stash stays in the list; resolve them in the checkout. <b>Pop</b> applies and then removes the stash. <b>Drop</b> discards it.</p>
      {#if done}<p class="note ok" role="status" data-stash-done>{done}</p>{/if}
      {#if indexMismatch(list)}<p class="hint xs" data-stash-index-note>The controller reported stash numbers that do not match the list order. This page uses the list order, which is git's own stash order, to choose the stash an action applies to.</p>{/if}
      {#if err}<p class="note bad" role="alert" data-stashes-error>The stashes could not be read: {err}</p>
      {:else if !list}<p class="hint">Reading stashes...</p>
      {:else if !list.length}<div class="empty left" data-no-stashes><h3>No stashes</h3><p>Stashed changes appear here, newest first.</p></div>
      {:else}
        <ul class="plain stack tight" aria-label="Stashes, newest first">
          {#each list as s (s.sha)}
            <li class="item-card" data-stash={s.index}>
              <div class="between"><span class="cluster"><code>{stashRef(s)}</code><span class="fr-title">{s.message || 'no message'}</span></span><code class="faint xs">{s.sha.slice(0, 9)}</code></div>
              <p class="fr-meta">{#if s.branch}<span>on <code>{s.branch}</code></span>{/if}<time datetime={s.at} title={clock(s.at)}>{relTime(s.at, ui.now)}</time></p>
              <div class="cluster row-acts">
                <button class="btn small primary" disabled={ui.busy} onclick={() => apply(s)} aria-label="Apply {stashRef(s)}" data-apply>Apply</button>
                <button class="btn small" disabled={ui.busy} onclick={() => { pop = s; popErr = ''; }} aria-label="Pop {stashRef(s)}" data-pop>Pop...</button>
                <ConfirmButton small label="Drop" confirmLabel="Confirm drop" disabled={ui.busy} onconfirm={() => drop(s)} />
              </div>
              {#if rowErr[s.sha]}<p class="note {outcomeUnknown(rowErr[s.sha]) ? 'warn' : 'bad'}" role="alert" data-stash-row-error><b>{outcomeUnknown(rowErr[s.sha]) ? 'Result not known.' : 'Git refused.'}</b> {rowErr[s.sha]}</p>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>
</div>

{#if pop}
  <Dialog title="Pop {stashRef(pop)}?" onclose={() => (pop = null)} label="Cancel the pop">
    <p data-pop-intro>Pop applies <b>{pop.message || stashRef(pop)}</b> to the checkout and then removes it from the list. If the changes conflict, git keeps the stash and you resolve the conflict in the checkout.</p>
    {#if status?.dirty}<p class="note warn" role="status">The checkout has {status.dirty} uncommitted {status.dirty === 1 ? 'file' : 'files'}. Git refuses when the stash touches them.</p>{/if}
    {#if popErr}<p class="note {outcomeUnknown(popErr) ? 'warn' : 'bad'}" role="alert" data-pop-error><b>{outcomeUnknown(popErr) ? 'Result not known.' : 'Git refused.'}</b> {popErr}</p>{/if}
    {#snippet foot()}<button class="btn primary" disabled={ui.busy} onclick={doPop} data-pop-confirm>Pop the stash</button><button class="btn" onclick={() => (pop = null)} data-autofocus>Cancel</button>{/snippet}
  </Dialog>
{/if}
