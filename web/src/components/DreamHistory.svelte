<script>
  // Dream history: bounded memory consolidation passes recorded by the controller (GET /api/memory/dreams, POST /api/memory/dreams/:id/restore).
  // A PREVIEW only proposed changes and wrote nothing. An APPLIED run kept the entries it changed (preimages) and the entries it created, so it can be restored:
  // the preimages are written back and the created entries are retracted. Restore asks first and lists exactly what will happen.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import Dialog from './Dialog.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {relTime, clock, shortId, redactText} from '../lib/format.js';
  import {scopeLabel} from '../lib/memory.js';
  import {dreamBadge, proposalView, restorePlan, restoreResult} from '../lib/catalog.js';
  let {nodes = [], ctx = {}, onrestored, onopen} = $props();
  let runs = $state(null), err = $state(''), confirm = $state(null), done = $state({}), actErr = $state(''), openId = $state('');
  let token = 0;
  async function load() { const my = ++token; try { const r = await api('/memory/dreams?limit=20'); if (my === token) { runs = r; err = ''; } } catch (e) { if (my === token) { err = e.message; runs = null; } } }
  onMount(load);
  const missing = $derived(err && /\(404\)/.test(err));
  const title = id => nodes.find(n => n.id === id)?.title || `entry ${shortId(String(id).replace(/^mem-/, ''))}`;
  async function restore() {
    const run = confirm; if (!run) return; actErr = '';
    const ok = await submit(async () => { const r = restoreResult(await post(`/memory/dreams/${enc(run.id)}/restore`, {})); done[run.id] = r; await load(); await onrestored?.(); return r; },
      r => (r.known ? `Restored ${r.restored} ${r.restored === 1 ? 'entry' : 'entries'} and retracted ${r.retracted}.` : 'The controller answered the restore with nothing readable.'), `dream ${shortId(run.id)}`);
    if (ok) confirm = null; else actErr = ui.failure;
  }
</script>

<div class="stack" data-dreams>
  <p class="hint xs"><InfoNote topic="dreams">A dream is one pass that proposes links, consolidations or supersessions between memories. <b>Preview</b>: proposals only, nothing written. <b>Applied</b>: memory changed, and the old entries are kept so the pass can be restored.</InfoNote></p>
  <div class="cluster"><button class="btn small" onclick={load}>Refresh</button></div>
  {#if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-dream-error>{missing ? 'This controller has no dream history endpoint (HTTP 404). ' : 'Dream history could not be read. '}{err}</p>
  {:else if !runs}<p class="hint">Loading dream history...</p>
  {:else if !runs.length}<div class="empty left" data-dream-empty><h3>No dream runs yet</h3><p>Nothing has consolidated memory so far. A run appears here when the controller proposes or applies one.</p></div>
  {:else}
    <ul class="plain stack tight" aria-label="Dream runs, newest first">
      {#each runs as r (r.id)}
        {@const b = dreamBadge(r)}{@const plan = restorePlan(r, title)}
        <li class="item-card" data-dream={r.id} data-applied={String(r.applied)}>
          <div class="between"><b>{r.phase} <span class="faint xs">{scopeLabel(r.scope, ctx, shortId)}</span></b>
            <span class="badges"><span class="badge" data-tone={b.tone} data-badge><span class="shape" aria-hidden="true"></span>{b.label}</span><time class="faint xs" datetime={r.created_at} title={clock(r.created_at)}>{relTime(r.created_at, ui.now)}</time></span></div>
          {#if r.summary}<p data-summary>{redactText(r.summary)}</p>{/if}
          <dl class="kv small-kv">
            <dt>Sources</dt><dd>{r.sources.length} {r.sources.length === 1 ? 'entry' : 'entries'} read</dd>
            <dt>Proposals</dt><dd data-proposal-count>{r.proposals.length}</dd>
            <dt>Preimages</dt><dd data-preimages>{r.preimages.length} {r.preimages.length === 1 ? 'entry' : 'entries'} kept{r.applied ? '' : ' (none: a preview writes nothing)'}</dd>
            <dt>Created</dt><dd>{r.created.length} {r.created.length === 1 ? 'entry' : 'entries'}</dd>
          </dl>
          <p class="hint xs" data-badge-help>{b.help}</p>
          {#if r.proposals.length}
            <details class="disclosure" ontoggle={e => (openId = e.currentTarget.open ? r.id : openId === r.id ? '' : openId)}><summary>Proposals {r.proposals.length}</summary>
              <div class="dbody"><ul class="plain stack tight" aria-label="Proposals of this run">{#each r.proposals as p (p.id)}{@const v = proposalView(p, title)}<li class="xs" data-proposal={v.kind}><span class="badge plain">{v.kind}</span> {v.text} <span class="faint">score {v.score.toFixed(2)}</span>{#if v.reason}<span class="block faint">{redactText(v.reason)}</span>{/if}</li>{/each}</ul></div></details>
          {/if}
          <div class="cluster row-acts">
            <button class="btn small" disabled={ui.busy || !plan.can} onclick={() => { confirm = r; actErr = ''; }} aria-label="Restore dream {shortId(r.id)}" data-restore>Restore...</button>
            {#if !r.applied}<span class="faint xs">A preview has nothing to restore.</span>{:else if !plan.can}<span class="faint xs">This run changed nothing that can be put back.</span>{/if}
          </div>
          {#if done[r.id]?.known}<p class="note ok" role="status" data-restored>Restored {done[r.id].restored} and retracted {done[r.id].retracted}.</p>{/if}
        </li>
      {/each}
    </ul>
  {/if}
</div>

{#if confirm}
  {@const plan = restorePlan(confirm, title)}
  <Dialog title="Restore this dream run?" onclose={() => (confirm = null)} label="Cancel the restore">
    <p data-restore-intro>This puts memory back to what it was before the pass. <b>It changes memory now.</b></p>
    <h3 class="eyebrow">Written back as they were {plan.restore.length}</h3>
    {#if !plan.restore.length}<p class="hint xs">Nothing.</p>{:else}<ul class="plain stack tight" aria-label="Entries to restore" data-will-restore>{#each plan.restore as e (e.id)}<li class="xs" data-restore-entry>{e.title} <span class="faint">was {e.status}</span></li>{/each}</ul>{/if}
    <h3 class="eyebrow">Retracted, because the pass created them {plan.retract.length}</h3>
    {#if !plan.retract.length}<p class="hint xs">Nothing.</p>{:else}<ul class="plain stack tight" aria-label="Entries to retract" data-will-retract>{#each plan.retract as e (e.id)}<li class="xs" data-retract-entry>{e.title}</li>{/each}</ul>{/if}
    <p class="hint xs"><InfoNote topic="retracted entries">A retracted entry stays on record but recall skips it. The pass stays in this list.</InfoNote></p>
    {#if actErr}<p class="note bad" role="alert" data-restore-error>{actErr}</p>{/if}
    {#snippet foot()}<button class="btn primary" disabled={ui.busy} onclick={restore} data-restore-confirm>Restore {plan.restore.length} and retract {plan.retract.length}</button><button class="btn" onclick={() => (confirm = null)}>Cancel</button>{/snippet}
  </Dialog>
{/if}
