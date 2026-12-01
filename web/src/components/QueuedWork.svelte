<script>
  // Queued work per provider (M7.22). GET /api/queue gives depths only ({provider_id, depth}); POST /api/queue/drain runs queued items while a provider
  // has a free slot and answers {ran, failed}. The controller also has DELETE /api/queue/:id, but no endpoint lists the queued items, so this page has no
  // item id to offer and does not remove single items. Names come from the provider list; an id the list does not have is shown as the id.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post} from '../lib/api.js';
  import {queueRows, drainText} from '../lib/queue.js';
  let {providers = null} = $props();
  let depths = $state(null), err = $state(''), loading = $state(false), result = $state(null), drainErr = $state('');
  const rows = $derived(queueRows(depths, providers));
  const total = $derived(rows.reduce((n, r) => n + r.depth, 0));
  const absent = $derived(/\(404\)/.test(err));

  async function load() {
    loading = true;
    try { depths = await api('/queue'); err = ''; } catch (e) { err = e.message; } finally { loading = false; }
  }
  onMount(load);
  async function drain() {
    drainErr = ''; result = null;
    const ok = await submit(async () => { const r = await post('/queue/drain', {}, 120000); result = r; await load(); return r; }, r => `Queue drained: ${drainText(r)}`, 'provider queues');
    if (!ok) drainErr = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="qw-h" data-queued-work>
  <header><span class="cluster"><h2 id="qw-h">Queued work {#if depths && !err}<span class="count" data-queue-total>{total}</span>{/if}</h2><InfoNote topic="queued work" data-queue-explain>A scheduled prompt waits here when its provider is at its concurrency cap. Chat does not queue: it answers "Model busy". Drain takes items from each queue while the provider has a free slot. An item that fails goes back to the end of its queue. The controller reports only how many items wait, not which ones, so single items cannot be removed here.</InfoNote></span>
    <span class="cluster"><button class="btn small" disabled={loading} onclick={load} data-queue-refresh>{loading ? 'Refreshing...' : 'Refresh'}</button>
      <button class="btn small primary" disabled={ui.busy || !rows.length || !!err} onclick={drain} data-queue-drain>Drain queues</button></span></header>
  <div class="body">
    {#if err && absent}<p class="note warn" role="status" data-queue-absent>This controller has no provider queue (GET /api/queue returned 404).</p>
    {:else if err}<div class="note bad" role="alert" data-queue-error><p>The queue could not be read: {err}</p><button type="button" class="btn small" disabled={loading} onclick={load}>Retry</button></div>
    {:else if depths === null}<p class="hint" aria-live="polite">Reading the queue...</p>
    {:else if !rows.length}<div class="empty left" data-queue-empty><h3>No queued work</h3><p>No scheduled prompt is waiting for a provider slot.</p></div>
    {:else}
      <div class="table-wrap free"><table class="data" aria-label="Queued work per provider"><thead><tr><th>Provider</th><th class="num">Queued items</th></tr></thead>
        <tbody>{#each rows as r (r.provider_id)}<tr data-queue-row={r.provider_id}><td data-label="Provider" class="wrap"><b class="wrap-any">{r.name}</b>{#if !r.known}<span class="cell-sub">not in the provider list</span>{/if}</td>
          <td data-label="Queued items" class="num" data-queue-depth>{r.depth}</td></tr>{/each}</tbody></table></div>
    {/if}
    {#if drainErr}<p class="note bad" role="alert" data-queue-drain-error>{drainErr}</p>
    {:else if result}<p class="note {result.failed ? 'warn' : 'ok'}" role="status" data-queue-drain-result><b>Drain:</b> {drainText(result)}</p>{/if}
  </div>
</section>
