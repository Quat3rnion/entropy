<script>
  // Issues or merge requests of the configured GitLab project (GET /api/forge/issues or /api/forge/merge_requests), paged by the controller's `next`.
  // Row actions: Create card (POST /api/cards/:id/forge/import makes a NEW card that quotes the remote description) and Link to an existing card
  // (POST /api/cards/:card_id/forge/link). The iid is taken from the row; nothing is typed.
  import {untrack, tick} from 'svelte';
  import {listDetail, stacked} from '../lib/listDetail.js';
  import Combo from './Combo.svelte';
  import ForgeDetail from './ForgeDetail.svelte';
  import {ui, submit, cardChoices, refreshBoard, refreshForgeLinks, selectCard} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {relTime, clock, cardOptions, shortId} from '../lib/format.js';
  import {ref, kindLabel, ISSUE_STATES, MR_STATES, stateLabel, stateTone, pipelineTone, pipelineLabel, forgeQuery, page, labelFilterOptions, unsafeLabels, linkIndex, linkKey, linkPayload, importPayload, IID_NOTE} from '../lib/forge.js';
  let {kind, project, gitlab} = $props();
  const mr = $derived(kind === 'merge_request');
  const uid = Math.random().toString(36).slice(2, 7);
  let state = $state('opened'), label = $state(''), items = $state(null), err = $state(''), next = $state(null), loading = $state(false), pages = $state(0), seen = $state([]);
  let sel = $state(null), linking = $state(null), linkCard = $state(''), rowMsg = $state({}), token = 0;
  const states = $derived(mr ? MR_STATES : ISSUE_STATES);
  const index = $derived(linkIndex(ui.forgeLinks));
  const cards = $derived(cardChoices());
  const linksKnown = $derived(Array.isArray(ui.forgeLinks) && !ui.forgeLinksError);
  let confirming = $state(null);
  const title = id => cards.find(c => c.id === id)?.title ?? shortId(id);
  // Label choices come from every page loaded so far, so a filter does not hide the labels it could switch to.
  const labelOpts = $derived(labelFilterOptions(seen));
  const unsafe = $derived(unsafeLabels(seen));
  async function load(append = false) {
    const my = ++token; loading = true; err = ''; if (!append) { sel = null; linking = null; confirming = null; }
    try {
      const r = page(await api(`/forge/${mr ? 'merge_requests' : 'issues'}` + forgeQuery({project, gitlab_project: gitlab, state, labels: mr ? '' : label, page: append ? next : undefined})));
      if (my !== token) return; items = append ? [...(items ?? []), ...r.items] : r.items; next = r.next; pages = append ? pages + 1 : 1; seen = [...seen, ...r.items].slice(-500);
    } catch (e) { if (my === token) { err = e.message; if (!append) items = []; } } finally { if (my === token) loading = false; }
  }
  $effect(() => { void [state, label, gitlab]; untrack(() => load()); });
  const linked = it => index.get(linkKey(kind, String(gitlab), it.iid)) ?? [];
  const setMsg = (iid, m) => { rowMsg[iid] = m; };
  async function importIt(it) {
    if (ui.busy || !linksKnown) return;
    if (linked(it).length && confirming !== it.iid) { confirming = it.iid; return; }
    confirming = null;
    setMsg(it.iid, null);
    const ok = await submit(async () => { const r = await post(`/cards/new/forge/import`, importPayload(project, kind, gitlab, it.iid, it.web_url)); setMsg(it.iid, {ok: true, card: r.card}); await Promise.all([refreshBoard(), refreshForgeLinks()]); return r; },
      r => `Created card "${r.card?.title ?? ''}" from ${kindLabel(kind)} ${ref(kind, it.iid)} and linked it.`, `${kindLabel(kind)} ${ref(kind, it.iid)}`);
    if (!ok) setMsg(it.iid, {error: ui.failure});
  }
  async function linkIt(it) {
    const card = linkCard; if (!card) return; setMsg(it.iid, null);
    const ok = await submit(async () => { const r = await post(`/cards/${enc(card)}/forge/link`, linkPayload(kind, gitlab, it.iid, it.web_url)); setMsg(it.iid, {ok: true, linked: card}); linking = null; linkCard = ''; await refreshForgeLinks(); return r; },
      () => `Linked ${kindLabel(kind)} ${ref(kind, it.iid)} to "${title(card)}".`, `${kindLabel(kind)} ${ref(kind, it.iid)}`);
    if (!ok) setMsg(it.iid, {error: ui.failure});
  }
  const openCard = id => { ui.view = 'board'; if (ui.view === 'board') selectCard(id, 'links'); };
  // 2.02: below the container breakpoint the detail stacks under the long list. Opening an item moves focus to its heading;
  // Back (or Close) returns focus and the scroll position to the item row.
  const nav = listDetail();
  let listPanel = $state(), detailBox = $state(), revealed = $state(null);
  async function openItem(it, opener) {
    // A second press toggles the item off in the split view; on a stacked layout it shows the detail again.
    if (sel?.iid === it.iid && !stacked(listPanel, detailBox)) { sel = null; revealed = null; nav.reset(); return; }
    sel = it;
    const ok = await nav.reveal({list: listPanel, detail: () => detailBox, opener,
      selector: `[data-forge-items="${kind}"] [data-item="${it.iid}"] .fr-open`, show: tick});
    revealed = ok && sel?.iid === it.iid ? it.iid : null;
  }
  function closeItem() { sel = null; revealed = null; nav.back(); }
  function backToItems() { revealed = null; nav.back(); }
</script>

<div class="stack" data-forge-items={kind}>
  <div class="forge-filters">
    <div class="field"><span id="fs-{uid}">State</span><div class="seg" role="group" aria-labelledby="fs-{uid}">{#each states as s (s)}<button type="button" aria-pressed={state === s} onclick={() => (state = s)}>{s}</button>{/each}</div></div>
    {#if !mr}<Combo label="Label" bind:value={label} options={labelOpts} clearable loading={items === null && !err} empty="No label on the loaded issues." placeholder="Any label" />{:else}<span></span>{/if}
    <button class="btn" disabled={loading} onclick={() => load()} data-refresh-items>Refresh</button>
  </div>
  {#if !mr && unsafe.length}<p class="hint xs" data-unsafe-labels>Not offered as a filter, because the controller cannot pass them on unchanged: {unsafe.join(', ')}.</p>{/if}
  <p class="hint xs">{IID_NOTE}</p>
  {#if !linksKnown}<p class="hint" role="status">{ui.forgeLinksError ? 'Cannot check for existing links.' : 'Reading existing links…'}
    {#if ui.forgeLinksError}<button class="link" onclick={refreshForgeLinks}>Retry links</button>{/if}</p>{/if}

  <div class="forge-grid">
    <section class="panel" aria-labelledby="fl-h-{uid}" bind:this={listPanel}>
      <header><h2 id="fl-h-{uid}">{mr ? 'Merge requests' : 'Issues'} {#if items}<span class="count" data-item-count>{items.length}</span>{/if}</h2><span class="faint xs">{state}{label ? `, label ${label}` : ''}{pages > 1 ? `, ${pages} pages` : ''}</span></header>
      <div class="body">
        {#if err}<p class="note bad" role="alert" data-items-error>{mr ? 'Merge requests' : 'Issues'} could not be read: {err}</p>{/if}
        {#if items === null && !err}<p class="hint">Loading {mr ? 'merge requests' : 'issues'}...</p>
        {:else if items && !items.length && !err}<p class="hint" data-no-items>No {state === 'all' ? '' : state + ' '}{mr ? 'merge requests' : 'issues'}{label ? ` with the label ${label}` : ''}.</p>
        {:else if items?.length}
          <ul class="forge-list" aria-label={mr ? 'Merge requests' : 'Issues'}>
            {#each items as it (it.iid)}
              {@const ls = linked(it)}{@const m = rowMsg[it.iid]}
              <li class="forge-row" class:sel={sel?.iid === it.iid} data-item={it.iid} data-state={stateLabel(it)}>
                <button class="fr-open" aria-pressed={sel?.iid === it.iid} onclick={e => openItem(it, e.currentTarget)}><span class="fr-ref">{ref(kind, it.iid)}</span><span class="fr-title">{it.title}</span></button>
                <span class="fr-meta"><span class="badge" data-tone={stateTone(it)} data-item-state><span class="shape" aria-hidden="true"></span>{stateLabel(it)}</span>
                  {#if it.draft}<span class="badge" data-tone="warn" data-draft><span class="shape" aria-hidden="true"></span>draft</span>{/if}
                  {#if it.has_conflicts}<span class="badge" data-tone="bad" data-conflicts><span class="shape" aria-hidden="true"></span>conflicts</span>{/if}
                  {#if mr}<span class="badge" data-tone={pipelineTone(it.pipeline_status)} data-pipeline><span class="shape" aria-hidden="true"></span>{pipelineLabel(it.pipeline_status)}</span>{/if}
                  <span>by {it.author || 'unknown'}</span>{#if it.updated_at}<span>updated <time datetime={it.updated_at} title={clock(it.updated_at)}>{relTime(it.updated_at, ui.now)}</time></span>{/if}</span>
                {#if mr}<span class="fr-meta fr-branch" data-branches>{it.source_branch} &rarr; {it.target_branch}</span>{/if}
                {#if it.labels?.length}<span class="fr-meta" data-labels>{#each it.labels as l (l)}<span class="badge plain">{l}</span>{/each}</span>{/if}
                {#if ls.length}<div class="cluster" data-linked>{#each ls as l (l.id)}<button class="btn small" onclick={() => openCard(l.card_id)}>Open linked card: {title(l.card_id)}</button>{/each}</div>{/if}
                <div class="cluster row-acts">
                  <button class="btn small" disabled={ui.busy || !linksKnown || confirming === it.iid} onclick={() => importIt(it)} aria-label="{ls.length ? 'Create another card' : 'Create a card'} from {ref(kind, it.iid)}" data-import-item>{ls.length ? 'Create another card' : 'Create card'}</button>
                  <button class="btn small" aria-expanded={linking === it.iid} onclick={() => { linking = linking === it.iid ? null : it.iid; linkCard = ''; }} aria-label="Link {ref(kind, it.iid)} to an existing card" data-link-toggle>{linking === it.iid ? 'Cancel link' : 'Link to card'}</button>
                </div>
                {#if confirming === it.iid && ls.length}<div class="note warn">Create a separate card for this linked {kindLabel(kind)}?
                  <div class="cluster"><button class="btn small" disabled={ui.busy || !linksKnown} onclick={() => importIt(it)}>Confirm second import</button>
                    <button class="btn small" onclick={() => confirming = null}>Cancel import</button></div></div>{/if}
                {#if linking === it.iid}
                  <div class="fl-acts" data-link-form>
                    <Combo label="Card to link {ref(kind, it.iid)} to" bind:value={linkCard} options={cardOptions(cards)} loading={ui.cardList === null && !ui.cardsError} error={ui.cardsError && !cards.length ? ui.cardsError : ''}
                      empty="This project has no cards." placeholder="Search cards by title or id" />
                    <button class="btn primary" disabled={ui.busy || !linkCard} onclick={() => linkIt(it)} data-link-confirm>Link</button>
                  </div>
                {/if}
                {#if m?.error}<p class="note bad" role="alert" data-row-error>{m.error}</p>
                {:else if m?.card}<p class="note ok" role="status" data-imported>Created card <button class="link" onclick={() => openCard(m.card.id)}>{m.card.title}</button> (priority {m.card.priority}). Its description quotes the {kindLabel(kind)} as untrusted source text.</p>
                {:else if m?.linked}<p class="note ok" role="status" data-linked-ok>Linked to <button class="link" onclick={() => openCard(m.linked)}>{title(m.linked)}</button>.</p>{/if}
              </li>
            {/each}
          </ul>
          <div class="cluster"><span class="faint xs" data-page-info>{items.length} shown{next ? ', more on GitLab' : ', all loaded'}</span>{#if next}<button class="btn small" disabled={loading} onclick={() => load(true)} data-next-page>{loading ? 'Loading...' : 'Load the next page'}</button>{/if}</div>
        {/if}
      </div>
    </section>
    <div class="stack" bind:this={detailBox}>
      {#if sel}
        {#if revealed === sel.iid}<div><button type="button" class="btn small" data-detail-back onclick={backToItems}>Back to {mr ? 'merge requests' : 'issues'}</button></div>{/if}
        <ForgeDetail item={sel} {kind} {project} {gitlab} onclose={closeItem} />
      {:else}<p class="hint" data-detail-hint>Choose a {kindLabel(kind)} to read its description and comments.</p>{/if}
    </div>
  </div>
</div>

<style>
  [data-linked] .btn { max-width: 100%; white-space: normal; overflow-wrap: anywhere; text-align: start; }
</style>
