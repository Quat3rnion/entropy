<script>
  // Detail of one memory entry from GET /api/memory/explain/:id: provenance, salience and confidence, access count, incoming and outgoing links, supersession,
  // and the actions on it (edit, retract, delete, add or remove a typed link, supersede). Everything shown comes from the controller; ids are chosen, not typed.
  import InfoNote from './InfoNote.svelte';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Markdown from './Markdown.svelte';
  import MemoryDeleted from './MemoryDeleted.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, put, del, enc} from '../lib/api.js';
  import {conflictError} from '../lib/editConflict.js';
  import {relTime, clock, redactText, shortId} from '../lib/format.js';
  import {LINK_INFO, linkLabel, scopeLabel, entryOptions, linkKindOptions, blankLink, linkProblem, linkPayload, existingLink, percent, statusTone, entryText} from '../lib/memory.js';

  let {id, nodes = [], edges = [], ctx = {}, onselect, onedit, onchanged, onchain, onclose} = $props();
  let ex = $state(null), err = $state(''), lf = $state(blankLink()), supBy = $state(''), actionErr = $state(''), adding = $state(false), gone = $state.raw(null);
  const uid = Math.random().toString(36).slice(2, 7);
  let token = 0;

  async function load() {
    const my = ++token; ex = null; err = '';
    try { const r = await api(`/memory/explain/${enc(id)}`); if (my === token) ex = r; } catch (e) { if (my === token) err = e.message; }
  }
  $effect(() => { id; lf = blankLink(); supBy = ''; actionErr = ''; adding = false; gone = null; load(); });

  const known = $derived(new Map([...nodes.map(n => [n.id, n]), ...(ex?.supersession ?? []).map(n => [n.id, n])]));
  const title = oid => known.get(oid)?.title ?? null;
  const e = $derived(ex?.entry);
  const opts = $derived(entryOptions(nodes, {skip: id}));
  const problem = $derived(linkProblem(lf, id));
  const payload = $derived(problem ? null : linkPayload(lf, id));
  const dup = $derived(payload ? existingLink([...(ex?.incoming ?? []), ...(ex?.outgoing ?? [])], payload) : null);

  async function run(fn, msg, target) { actionErr = ''; const ok = await submit(fn, msg, target); if (!ok) actionErr = ui.failure; else { await load(); onchanged?.(); } return ok; }
  const remove = async () => { actionErr = ''; const ok = await submit(() => del(`/memory/entries/${enc(id)}`), `Memory ${e.title} deleted with its links.`, e.title); if (!ok) actionErr = ui.failure; else { onchanged?.(); onclose?.(); } };
  const addLink = async () => { if (!payload) return; const ok = await run(() => post('/memory/links', payload), dup ? 'Link updated.' : 'Link added.', e.title); if (ok) { lf = blankLink(); adding = false; } };
  const unlink = l => run(() => post('/memory/links/remove', {from: l.from, to: l.to, kind: l.kind}), 'Link removed.', e.title);
  // A status change writes the whole entry, so it names the version that is on the screen. A newer version is shown instead of overwritten.
  async function setStatus(status, by) {
    actionErr = ''; const was = e, target = id; let stale = false, held = '';
    const done = {active: `Memory ${was.title} is active again.`, superseded: `Memory ${was.title} marked superseded.`, retracted: `Memory ${was.title} retracted.`};
    const ok = await submit(async () => {
      try { return await put(`/memory/entries/${enc(target)}`, {...$state.snapshot(was), status, superseded_by: by, expected_updated_at: was.updated_at}); }
      catch (x) {
        if (x.status === 404) { if (id === target) gone = was; throw conflictError('This entry was deleted after you opened it. Nothing was changed.', x); }
        if (x.status === 409) { stale = true; held = 'This entry changed after you opened it, so nothing was changed. The newer version is shown. Check it, then try again.'; throw conflictError(held, x); }
        // Without an answer, show what the controller has now.
        stale = x.unknown === true;
        throw x;
      }
    }, done[status], was.title);
    if (id !== target) return;
    if (!ok) actionErr = held || ui.failure;
    if (ok || stale) await load();
    if (ok || stale || gone) onchanged?.();
  }
  const retract = () => setStatus('retracted', e.superseded_by ?? null);
</script>

<div class="mem-detail" data-detail={id}>
  {#if gone}
    <header class="between"><h3 data-detail-title>{gone.title}</h3><button class="btn small" onclick={onclose} aria-label="Close the entry details">Close</button></header>
    <MemoryDeleted text={entryText(gone)} />
    <div data-body><Markdown text={gone.body} label="Text of the deleted entry" /></div>
  {:else if err}<p class="note bad" role="alert">The entry could not be read: {err}</p>
  {:else if !ex}<p class="hint">Loading the entry...</p>
  {:else}
    <header class="between"><h3 data-detail-title>{e.title}</h3><button class="btn small" onclick={onclose} aria-label="Close the entry details">Close</button></header>
    <div class="badges">
      <span class="badge plain" data-kind>{e.kind}</span>
      <span class="badge" data-tone={statusTone(e.status)} data-status={e.status}><span class="shape" aria-hidden="true"></span>{e.status}</span>
      {#if e.pinned}<span class="badge" data-tone="info" data-pinned><span class="shape" aria-hidden="true"></span>pinned</span>{/if}
      <span class="badge plain" data-scope>{scopeLabel(e.scope, ctx, shortId)}</span>
    </div>

    <div class="mem-meters">
      <div class="meter-row" data-meter="salience"><span>Salience <b>{percent(e.salience)}</b></span><div class="bar" role="meter" aria-label="Salience" aria-valuemin="0" aria-valuemax="1" aria-valuenow={e.salience}><i style="width:{percent(e.salience)}"></i></div></div>
      <div class="meter-row" data-meter="confidence"><span>Confidence <b>{percent(e.confidence)}</b></span><div class="bar" role="meter" aria-label="Confidence" aria-valuemin="0" aria-valuemax="1" aria-valuenow={e.confidence}><i style="width:{percent(e.confidence)}"></i></div></div>
    </div>
    <dl class="kv small-kv" data-facts>
      <dt>Accessed</dt><dd data-access>{e.access_count} {e.access_count === 1 ? 'time' : 'times'}{#if e.last_accessed}, last <time datetime={e.last_accessed} title={clock(e.last_accessed)}>{relTime(e.last_accessed, ui.now)}</time>{:else}, never{/if}</dd>
      <dt>Created</dt><dd><time datetime={e.created_at} title={clock(e.created_at)}>{relTime(e.created_at, ui.now)}</time></dd>
      <dt>Updated</dt><dd><time datetime={e.updated_at} title={clock(e.updated_at)}>{relTime(e.updated_at, ui.now)}</time></dd>
      <dt>Source</dt><dd>{#if e.source}<code class="wrap-any" data-source>{redactText(e.source)}</code>{:else}<span class="muted">none recorded</span>{/if}</dd>
      <dt>Tags</dt><dd>{#if e.tags.length}<span class="cluster">{#each e.tags as t (t)}<span class="badge plain">{t}</span>{/each}</span>{:else}<span class="muted">none</span>{/if}</dd>
      <dt>Id</dt><dd><code class="faint">{shortId(e.id.replace(/^mem-/, ''))}</code></dd>
    </dl>

    <h4>Memory</h4>
    <div data-body><Markdown text={e.body} label="Memory body" /></div>

    <h4>Provenance {#if e.evidence.length}<span class="count">{e.evidence.length}</span>{/if}</h4>
    {#if !e.evidence.length}<p class="hint" data-no-evidence>No evidence is recorded for this entry. {e.source ? '' : 'It has no source either.'}</p>
    {:else}<ol class="plain stack tight" aria-label="Evidence">{#each e.evidence as x, i (i)}
      <li class="item-card" data-evidence={i}><blockquote class="quote">{redactText(x.quote)}</blockquote><p class="xs faint">source {#if x.source}<code class="wrap-any">{redactText(x.source)}</code>{:else}not recorded{/if}</p></li>{/each}</ol>{/if}

    <h4>Links {#if ex.incoming.length + ex.outgoing.length}<span class="count">{ex.incoming.length + ex.outgoing.length}</span>{/if}</h4>
    {#snippet linkRow(l, dir)}
      {@const other = dir === 'out' ? l.to : l.from}{@const t = title(other)}
      <li class="item-card mem-link" data-link={l.kind} data-direction={dir}>
        <div class="between"><span class="cluster mem-sentence">
          {#if dir === 'out'}<span class="faint">this entry</span>{/if}
          <span class="badge plain mem-k k-{l.kind}" title={LINK_INFO[l.kind]?.help}><span class="dash" aria-hidden="true"></span>{linkLabel(l.kind)}</span>
          <span class="faint" aria-hidden="true">{dir === 'out' ? '\u2192' : '\u2190'}</span>
          <button class="link" onclick={() => onselect?.(other)} data-open-other={other}>{t ?? `entry not in the loaded map (${shortId(other.replace(/^mem-/, ''))})`}</button>
          {#if dir === 'in'}<span class="faint">points here</span>{/if}</span>
          <ConfirmButton small label="Remove" confirmLabel="Confirm remove" disabled={ui.busy} onconfirm={() => unlink(l)} /></div>
        <p class="xs faint">weight {l.weight}{l.note ? ' | ' + redactText(l.note) : ''}</p>
      </li>
    {/snippet}
    <h5 class="eyebrow">Outgoing {ex.outgoing.length}</h5>
    {#if !ex.outgoing.length}<p class="hint xs">No outgoing link.</p>{:else}<ul class="plain stack tight" aria-label="Outgoing links">{#each ex.outgoing as l (l.from + l.to + l.kind)}{@render linkRow(l, 'out')}{/each}</ul>{/if}
    <h5 class="eyebrow">Incoming {ex.incoming.length}</h5>
    {#if !ex.incoming.length}<p class="hint xs">No incoming link.</p>{:else}<ul class="plain stack tight" aria-label="Incoming links">{#each ex.incoming as l (l.from + l.to + l.kind)}{@render linkRow(l, 'in')}{/each}</ul>{/if}

    <h4>Supersession</h4>
    {#if e.status === 'active' && !e.superseded_by && !ex.supersession.length}<p class="hint xs" data-no-supersession>Not superseded.</p>
    {:else}
      <p class="hint xs" data-supersession>{e.superseded_by ? 'Superseded by' : 'Status ' + e.status + '. Nothing replaces it.'}{#if e.superseded_by}: <button class="link" onclick={() => onselect?.(e.superseded_by)}>{title(e.superseded_by) ?? `entry not in the loaded map (${shortId(e.superseded_by.replace(/^mem-/, ''))})`}</button>{/if}</p>
      {#if ex.supersession.length}<ol class="plain stack tight" aria-label="Superseded by, in order">{#each ex.supersession as s, i (s.id)}<li class="xs"><span class="faint">{i + 1}.</span> <button class="link" onclick={() => onselect?.(s.id)}>{s.title}</button> <span class="badge" data-tone={statusTone(s.status)}>{s.status}</span></li>{/each}</ol>{/if}
    {/if}

    {#if actionErr}<p class="note bad" role="alert" data-action-error>{actionErr}</p>{/if}
    <div class="cluster mem-actions">
      <button class="btn small" onclick={() => onedit?.(e)} disabled={ui.busy}>Edit</button>
      <button class="btn small" onclick={() => (adding = !adding)} aria-expanded={adding} aria-controls="lf-{uid}">Add link</button>
      <button class="btn small" onclick={() => onchain?.(id, 'start')}>Chain from here</button>
      <button class="btn small" onclick={() => onchain?.(id, 'target')}>Chain to here</button>
      {#if e.status !== 'retracted'}<ConfirmButton small label="Retract" confirmLabel="Confirm retract" disabled={ui.busy} onconfirm={retract} />{/if}
      {#if e.status !== 'active'}<button class="btn small" disabled={ui.busy} onclick={() => setStatus('active', null)}>Make active again</button>{/if}
      <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy} onconfirm={remove} />
    </div>
    <p class="hint xs"><InfoNote topic="retract and delete">Retract keeps the entry and its links but recall stops returning it. Delete removes the entry and every link that touches it.</InfoNote></p>

    {#if adding}
      <form class="form item-card" id="lf-{uid}" onsubmit={ev => { ev.preventDefault(); addLink(); }} aria-label="Add a link" data-link-form>
        <div class="field"><span id="ld-{uid}">Direction</span>
          <div class="seg" role="group" aria-labelledby="ld-{uid}"><button type="button" aria-pressed={lf.direction === 'out'} onclick={() => (lf.direction = 'out')}>This entry to the other</button><button type="button" aria-pressed={lf.direction === 'in'} onclick={() => (lf.direction = 'in')}>The other to this entry</button></div></div>
        <Combo label="Other entry" bind:value={lf.other} options={opts} empty="No other entry is loaded in the map. Clear a filter to see more." placeholder="Search entries by title" />
        <Combo label="Link kind" bind:value={lf.kind} options={linkKindOptions()} empty="No kinds." placeholder="Search kinds" />
        <label class="field"><span>Weight {lf.weight}</span><input type="range" min="0" max="1" step="0.05" bind:value={lf.weight} aria-label="Link weight from 0 to 1"></label>
        <label class="field"><span>Note (optional)</span><input bind:value={lf.note} autocomplete="off" maxlength="520"></label>
        {#if dup}<p class="note warn" role="status" data-link-exists>This link exists (weight {dup.weight}). Saving changes its weight and note; there is one link per direction and kind.</p>{/if}
        <div class="cluster"><button class="btn primary small" disabled={ui.busy || !!problem}>{dup ? 'Update link' : 'Add link'}</button><button type="button" class="btn small" onclick={() => (adding = false)}>Cancel</button></div>
        {#if problem}<p class="hint xs" data-problem>Not ready: {problem}</p>{/if}
      </form>
    {/if}

    {#if e.status === 'active'}
      <details class="disclosure"><summary>Mark superseded by another entry</summary>
        <div class="dbody"><Combo label="Replaced by" bind:value={supBy} options={opts} empty="No other entry is loaded." placeholder="Search entries" />
          <div><button class="btn small" disabled={ui.busy || !supBy} onclick={() => setStatus('superseded', supBy)}>Mark superseded</button></div>
          <p class="hint xs"><InfoNote topic="supersession">This sets the status and the replaced-by field of this entry. It does not add a supersedes link; use Add link for that.</InfoNote></p></div></details>
    {/if}
  {/if}
</div>
