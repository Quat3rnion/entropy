<script>
  // GitLab links of one card, in the inspector's Links tab. Links come from the project's link list (one request per board refresh).
  // New links pick the item from a loaded list of the configured GitLab project, so the iid is never typed.
  import {untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, submit, refreshForgeLinks, refreshBoard, selectCard} from '../lib/store.svelte.js';
  import {api, post, del, enc} from '../lib/api.js';
  import {relTime, clock} from '../lib/format.js';
  import {ref, kindLabel, kindShort, KINDS, settingsView, forgeQuery, page, linkPayload, importPayload, safeUrl, linkKey, IID_NOTE} from '../lib/forge.js';
  let {card} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let settings = $state(null), setErr = $state(''), kind = $state('issue'), items = $state(null), itemsErr = $state(''), next = $state(null), loading = $state(false), pick = $state(''), msg = $state(null), rowErr = $state({}), token = 0;
  const links = $derived((ui.forgeLinks ?? []).filter(l => l.card_id === card.id));
  const gitlab = $derived(settingsView(settings).gitlab);
  const have = $derived(new Set(links.map(l => linkKey(l.kind, String(l.gitlab_project), l.iid))));
  const options = $derived((items ?? []).filter(it => !have.has(linkKey(kind, gitlab, it.iid))).map(it => ({value: String(it.iid), label: `${ref(kind, it.iid)} ${it.title}`, sub: `${it.merged ? 'merged' : it.state} | ${it.author || 'unknown'}`, keywords: (it.labels ?? []).join(' ')})));
  const chosen = $derived((items ?? []).find(it => String(it.iid) === pick));
  $effect(() => { const p = card.project_id || ui.project; untrack(async () => { try { settings = await api(`/projects/${enc(p)}/forge`); setErr = ''; } catch (e) { setErr = e.message; } }); });
  async function load(append = false) {
    const my = ++token; loading = true; if (!append) { items = null; itemsErr = ''; pick = ''; }
    try { const r = page(await api(`/forge/${kind === 'merge_request' ? 'merge_requests' : 'issues'}` + forgeQuery({project: ui.project, gitlab_project: gitlab, state: 'opened', page: append ? next : undefined}))); if (my !== token) return; items = append ? [...(items ?? []), ...r.items] : r.items; next = r.next; }
    catch (e) { if (my === token) { itemsErr = e.message; items = items ?? []; } } finally { if (my === token) loading = false; }
  }
  $effect(() => { void [kind, gitlab]; if (gitlab) untrack(() => load()); });
  async function link() {
    if (!chosen) return; msg = null; const it = chosen;
    const ok = await submit(async () => { const r = await post(`/cards/${enc(card.id)}/forge/link`, linkPayload(kind, gitlab, it.iid)); pick = ''; await refreshForgeLinks(); return r; }, `Linked ${kindLabel(kind)} ${ref(kind, it.iid)}.`, card.title);
    msg = ok ? {ok: `Linked ${kindLabel(kind)} ${ref(kind, it.iid)} to this card.`} : {error: ui.failure};
  }
  async function importIt() {
    if (!chosen) return; msg = null; const it = chosen;
    const ok = await submit(async () => { const r = await post(`/cards/${enc(card.id)}/forge/import`, importPayload(ui.project, kind, gitlab, it.iid)); msg = {created: r.card}; pick = ''; await Promise.all([refreshBoard(), refreshForgeLinks()]); return r; },
      r => `Created card "${r.card?.title ?? ''}" from ${kindLabel(kind)} ${ref(kind, it.iid)}.`, ref(kind, it.iid));
    if (!ok) msg = {error: ui.failure};
  }
  async function unlink(l) {
    rowErr[l.id] = '';
    const ok = await submit(async () => { await del(`/forge/links/${enc(l.id)}`); await refreshForgeLinks(); }, `Unlinked ${kindLabel(l.kind)} ${ref(l.kind, l.iid)}.`, card.title);
    if (!ok) rowErr[l.id] = ui.failure;
  }
</script>

<section class="stack tight" aria-labelledby="fcl-h-{uid}" data-card-forge>
  <h3 id="fcl-h-{uid}">GitLab <span class="count" data-card-link-count>{links.length}</span></h3>
  {#if ui.forgeLinksError}<p class="note bad" role="alert" data-card-links-error>GitLab links could not be read: {ui.forgeLinksError}</p>
  {:else if ui.forgeLinks === null}<p class="hint">Loading GitLab links...</p>
  {:else if !links.length}<p class="hint" data-no-card-links>No GitLab issue or merge request is linked to this card.</p>
  {:else}
    <ul class="plain stack tight">
      {#each links as l (l.id)}
        {@const url = safeUrl(l.web_url)}
        <li class="item-card" data-card-link={l.id}>
          <div class="between"><span class="cluster"><span class="badge plain forge-b" data-forge={l.kind}>{kindShort(l.kind)} {ref(l.kind, l.iid)}</span>
              <span class="badge" data-tone={l.state === 'opened' ? 'info' : l.state === 'merged' ? 'ok' : 'unknown'} data-link-state><span class="shape" aria-hidden="true"></span>{l.state}</span></span>
            <ConfirmButton small danger={false} label="Unlink" confirmLabel="Confirm unlink" disabled={ui.busy} onconfirm={() => unlink(l)} /></div>
          <p class="fr-title">{l.title}</p>
          <p class="sub">GitLab project {l.gitlab_project} | updated <time datetime={l.updated_at} title={clock(l.updated_at)}>{relTime(l.updated_at, ui.now)}</time>{#if url} | <a href={url} target="_blank" rel="noopener noreferrer">open in GitLab</a>{/if}</p>
          {#if rowErr[l.id]}<p class="note bad" role="alert">{rowErr[l.id]}</p>{/if}
        </li>
      {/each}
    </ul>
  {/if}

  <h4>Link a GitLab item</h4>
  {#if setErr}<p class="note bad" role="alert" data-card-settings-error>The GitLab settings could not be read: {setErr}</p>
  {:else if !settings}<p class="hint">Reading the GitLab settings...</p>
  {:else if !gitlab}<p class="hint" data-card-no-gitlab>No GitLab project is saved for this project. Set it up on the <button class="link" onclick={() => (ui.view = 'gitlab')}>GitLab page</button>.</p>
  {:else}
    <div class="field"><span id="fck-{uid}">Kind</span><div class="seg" role="group" aria-labelledby="fck-{uid}">{#each KINDS as k (k.value)}<button type="button" aria-pressed={kind === k.value} onclick={() => (kind = k.value)}>{k.label}</button>{/each}</div></div>
    <Combo label="Open {kind === 'merge_request' ? 'merge request' : 'issue'}" bind:value={pick} {options} loading={items === null && !itemsErr} error={itemsErr}
      empty="No open {kindLabel(kind)} is left to link: the project has none, or all are linked already." placeholder="Search by title, number or label" hint={IID_NOTE} />
    {#if next}<div><button class="btn small" disabled={loading} onclick={() => load(true)}>Load more</button></div>{/if}
    <div class="cluster"><button class="btn small primary" disabled={ui.busy || !chosen} onclick={link} data-card-link-confirm>Link to this card</button>
      <button class="btn small" disabled={ui.busy || !chosen} onclick={importIt} data-card-import>Create a new card from it</button></div>
    {#if msg?.error}<p class="note bad" role="alert" data-card-link-error>{msg.error}</p>
    {:else if msg?.ok}<p class="note ok" role="status">{msg.ok}</p>
    {:else if msg?.created}<p class="note ok" role="status" data-card-created>Created <button class="link" onclick={() => selectCard(msg.created.id, 'links')}>{msg.created.title}</button>. It is a new card, linked to the item; this card is unchanged.</p>{/if}
  {/if}
</section>
