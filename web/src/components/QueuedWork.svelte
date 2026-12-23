<script>
  // Queued work per provider (M7.22, items M7.29). GET /api/queue gives each provider's depth and, from controller 82cfdfa, its items oldest
  // first (the drain order). POST /api/queue/drain runs queued items while a provider has a free slot and answers {ran, failed}.
  // DELETE /api/queue/:id cancels one item. Items are named from GET /api/schedules (prompt text or card) and the card lists of their projects,
  // never by a raw id. An older controller sends depths only: then the page says so and offers no per-item Cancel.
  import InfoNote from './InfoNote.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {onMount} from 'svelte';
  import {ui, need, submit, isBusy, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const roleNeed = $derived(need('POST', '/queue/drain'));
  import {api, post, del, enc, outcomeUnknown} from '../lib/api.js';
  import ErrorDetails from './ErrorDetails.svelte';
  import {plainError} from '../lib/management.js';
  import {relTime, clock} from '../lib/format.js';
  import {queueRows, drainText, cardProjects, queueItem, cardTitles, cancelText} from '../lib/queue.js';
  let {providers = null} = $props();
  let depths = $state(null), err = $state(''), loading = $state(false), result = $state(null), drainErr = $state('');
  let schedules = $state(null), schedErr = $state(''), cardLists = $state({}), cardErr = $state(''), rowErr = $state({id: '', msg: ''}), cancelNote = $state('');
  const rows = $derived(queueRows(depths, providers));
  const total = $derived(rows.reduce((n, r) => n + (r.items ? r.items.length : r.depth), 0));
  const absent = $derived(/\(404\)/.test(err));
  const hasItems = $derived(rows.some(r => r.items?.length));
  const legacy = $derived(rows.some(r => r.items === null));
  const ctx = $derived({schedules, cards: cardTitles(Object.values(cardLists)), projectName: id => projectLabel(id)});

  // Names for the items: every schedule (one read, all projects), then the cards of each project whose card names an item.
  async function loadNames() {
    if (!hasItems) return;
    const needSched = rows.some(r => r.items?.some(i => i.kind === 'schedule'));
    if (needSched) { try { schedules = await api('/schedules'); schedErr = ''; } catch (e) { schedErr = e.message; } }
    const errs = [];
    await Promise.all(cardProjects(rows, schedules).filter(p => !(p in cardLists)).map(async p => {
      try { const l = await api(`/projects/${enc(p)}/cards`); cardLists = {...cardLists, [p]: l}; } catch (e) { errs.push(`${projectLabel(p)}: ${e.message}`); }
    }));
    cardErr = errs.join(' ');
  }
  async function load() {
    loading = true;
    try { depths = await api('/queue'); err = ''; } catch (e) { err = e.message; } finally { loading = false; }
    if (!err) await loadNames();
  }
  onMount(load);
  // 1.06: scoped keys. A drain holds 'queue:drain'; a cancel holds its own item. Neither blocks the rest of the app.
  const DRAIN = 'queue:drain', itemKey = id => `queue:item:${id}`;
  const draining = $derived(isBusy(DRAIN));
  const cancelling = $derived(Object.keys(ui.pending).some(key => key.startsWith('queue:item:')));
  const BUSY_TEXT = 'This action is already in progress. Wait for it to finish.';
  async function drain() {
    if (draining || cancelling) return;
    drainErr = ''; result = null; cancelNote = '';
    let failure = BUSY_TEXT;
    const ok = await submit(async () => {
      failure = '';
      try { const r = await post('/queue/drain', {}, 120000); result = r; await load(); return r; }
      catch (e) { failure = e.message; throw e; }
    }, r => `Queue drained: ${drainText(r)}`, 'provider queues', {key: DRAIN, label: 'Draining provider queues'});
    if (!ok) drainErr = failure;
  }
  async function cancel(it) {
    const key = itemKey(it.id);
    if (draining || isBusy(key)) return;
    rowErr = {id: '', msg: ''}; cancelNote = '';
    let failure = BUSY_TEXT;
    const ok = await submit(async () => {
      failure = '';
      try { const r = await del(`/queue/${enc(it.id)}`); cancelNote = cancelText(r, it.name); await load(); return r; }
      catch (e) { failure = e.message; throw e; }
    }, r => cancelText(r, it.name), it.name, {key, label: `Cancelling queued ${it.name}`});
    if (!ok) rowErr = {id: it.id, msg: failure};
    if (outcomeUnknown(failure)) await load();
  }
</script>

<section class="panel" aria-labelledby="qw-h" data-queued-work>
  <header><span class="cluster"><h2 id="qw-h">Queued work {#if depths && !err}<span class="count" data-queue-total>{total}</span>{/if}</h2><InfoNote topic="queued work" data-queue-explain>A scheduled prompt waits here when its provider is at its concurrency cap. Chat does not queue: it answers "Model busy". Items are listed oldest first, which is the order Drain takes them. Drain takes items from each queue while the provider has a free slot; an item that fails goes back to the end of its queue. Cancel removes one item from its queue; the schedule itself stays.</InfoNote></span>
    <span class="cluster"><button class="btn small" disabled={loading} onclick={load} data-queue-refresh>{loading ? 'Refreshing...' : 'Refresh'}</button>
      <button class="btn small primary" disabled={draining || cancelling || !rows.length || !!err || !!roleNeed} onclick={drain} data-queue-drain>{draining ? 'Draining...' : 'Drain queues'}</button><RoleNeed need={roleNeed} what="Drain queues" /></span></header>
  <div class="body">
    {#if err && absent}<div class="note warn" role="status" data-queue-absent><p>This controller has no provider queue.</p><ErrorDetails detail={plainError(err).detail} /></div>
    {:else if err}{@const pe = plainError(err)}<div class="note bad" role="alert" data-queue-error><p>Could not read the queue. {pe.text}</p><div class="cluster"><button type="button" class="btn small" disabled={loading} onclick={load}>Retry</button><ErrorDetails detail={pe.detail} /></div></div>
    {:else if depths === null}<p class="hint" aria-live="polite">Reading the queue...</p>
    {:else if !rows.length}<div class="empty left" data-queue-empty><h3>No queued work</h3><p>No scheduled prompt is waiting for a provider slot.</p></div>
    {:else}
      {#if legacy}<p class="note warn slim" role="status" data-queue-legacy>This controller reports only how many items wait, not which ones, so single items cannot be cancelled here. Update the controller to list and cancel them.</p>{/if}
      {#if schedErr}<p class="note bad slim" role="alert" data-queue-names-error>The schedules could not be read, so scheduled items are not named: {schedErr}</p>{/if}
      {#if cardErr}<p class="note bad slim" role="alert" data-queue-cards-error>Some card titles could not be read: {cardErr}</p>{/if}
      <ul class="plain stack tight qw-list" aria-label="Queued work per provider">
        {#each rows as r (r.provider_id)}
          <li class="item-card" data-queue-row={r.provider_id}>
            <div class="between"><span class="qw-prov"><b class="wrap-any">{r.name}</b>{#if !r.known}<span class="cell-sub">not in the provider list</span>{/if}</span>
              <span class="badge plain"><span data-queue-depth>{r.items ? r.items.length : r.depth}</span>&nbsp;queued</span></div>
            {#if r.items?.length}
              <ol class="plain qw-items" aria-label="Queued items for {r.name}, oldest first">
                {#each r.items as raw, k (raw.id)}
                  {@const it = queueItem(raw, ctx)}
                  <li class="qw-item" data-queue-item={it.id} data-kind={it.kind}>
                    <span class="qw-pos num faint" aria-label="Position {k + 1}">{k + 1}</span>
                    <div class="qw-main">
                      <div class="qw-name"><span class="badge plain" data-queue-kind>{it.kindLabel}</span> <span class="wrap-any" class:faint={it.missing} data-queue-name>{it.name}</span>{#if it.missing && it.ref}{' '}<code class="faint xs" title={it.refFull}>{it.ref}</code>{/if}</div>
                      <div class="faint xs qw-meta"><span data-queue-project>{it.project}</span>{#if it.at}{' · queued '}<time datetime={it.at} title={clock(it.at)} data-queue-at>{relTime(it.at, ui.now)}</time>{/if}</div>
                    </div>
                    <span class="row-acts qw-acts"><ConfirmButton small label="Cancel" confirmLabel="Confirm cancel" disabled={draining || isBusy(itemKey(it.id)) || !!roleNeed} onconfirm={() => cancel(it)} /></span>
                    {#if rowErr.msg && rowErr.id === it.id}<p class="note {outcomeUnknown(rowErr.msg) ? 'warn' : 'bad'} slim qw-err" role="alert" data-row-error>{outcomeUnknown(rowErr.msg) ? 'Result not known.' : 'Cancel failed:'} {rowErr.msg}</p>{/if}
                  </li>
                {/each}
              </ol>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
    {#if cancelNote}<p class="note ok slim" role="status" data-queue-cancel-result>{cancelNote}</p>{/if}
    {#if drainErr}<p class="note bad" role="alert" data-queue-drain-error>{drainErr}</p>
    {:else if result}<p class="note {result.failed ? 'warn' : 'ok'}" role="status" data-queue-drain-result><b>Drain:</b> {drainText(result)}</p>{/if}
  </div>
</section>
