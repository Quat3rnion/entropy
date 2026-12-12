<script>
  // Every GitLab link of the project (GET /api/projects/:id/forge/links), with Sync (POST /api/projects/:id/forge/sync): the controller reads each item again,
  // stores its title and state, posts a completion comment when the card is done and the item is still open, and suggests closing the card when the item closed first.
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, submit, cardChoices, refreshForgeLinks, selectCard} from '../lib/store.svelte.js';
  import {post, del, enc} from '../lib/api.js';
  import {relTime, clock, shortId} from '../lib/format.js';
  import {ref, kindShort, kindLabel, syncView, syncKey, syncText, safeUrl, API_ONLY_NOTE} from '../lib/forge.js';
  let {project} = $props();
  let sync = $state(null), syncErr = $state(''), syncing = $state(false), rowErr = $state({});
  const links = $derived(ui.forgeLinks?.filter(l => !l.forge && !l.gitlab_project?.startsWith('upstream:') && !l.web_url?.startsWith('https://github.com/') && !l.id.startsWith('flnk-published-')));
  const cards = $derived(cardChoices());
  const card = id => cards.find(c => c.id === id);
  const result = $derived(new Map((sync?.rows ?? []).map(r => [r.key, r])));
  async function runSync() {
    syncing = true; syncErr = ''; sync = null;
    const ok = await submit(async () => { const v = syncView(await post(`/projects/${enc(project)}/forge/sync`, {})); sync = v; await refreshForgeLinks(); return v; }, v => syncText(v), 'GitLab links');
    if (!ok) syncErr = ui.failure; syncing = false;
  }
  async function unlink(l) {
    rowErr[l.id] = '';
    const ok = await submit(async () => { await del(`/forge/links/${enc(l.id)}`); await refreshForgeLinks(); }, `Unlinked ${kindLabel(l.kind)} ${ref(l.kind, l.iid)}.`, ref(l.kind, l.iid));
    if (!ok) rowErr[l.id] = ui.failure;
  }
  const openCard = id => { ui.view = 'board'; selectCard(id, 'links'); };
</script>

<section class="panel" aria-labelledby="flk-h" data-forge-links>
  <header><h2 id="flk-h">Links {#if links}<span class="count" data-link-count>{links.length}</span>{/if}</h2>
    <span class="cluster"><button class="btn small" onclick={refreshForgeLinks}>Refresh</button><button class="btn small primary" disabled={ui.busy || syncing || !links?.length} onclick={runSync} data-sync>{syncing ? 'Syncing...' : 'Sync with GitLab'}</button></span></header>
  <div class="body">
    <p class="hint">Sync reads each linked item again. Host sign-in with <code>glab</code> is read-only. With a token, the controller can also post a completion comment when a card is <b>done</b> and its item is still open. If the item closed first, sync suggests that you finish the card. It does not change the card.</p>
    <p class="hint xs" data-api-only>{API_ONLY_NOTE}</p>
    {#if syncErr}<p class="note bad" role="alert" data-sync-error><b>Sync stopped.</b> {syncErr} <span class="block xs">Links refreshed before the error keep their new state.</span></p>{/if}
    {#if sync}<p class="note {sync.suggested ? 'warn' : 'ok'}" role="status" data-sync-result>{syncText(sync)}</p>{/if}
    {#if ui.forgeLinksError}<p class="note bad" role="alert" data-links-error>The links could not be read: {ui.forgeLinksError}</p>
    {:else if !links}<p class="hint">Loading links...</p>
    {:else if !links.length}<div class="empty left" data-no-links><h3>No links yet</h3><p>Create a card from an issue or a merge request, or link one to an existing card, in the other tabs or in the card's Links tab.</p></div>
    {:else}
      <div class="table-wrap free">
        <table class="data links-table">
          <thead><tr><th>Card</th><th>GitLab item</th><th>State</th><th>Last sync</th><th><span class="sr">Actions</span></th></tr></thead>
          <tbody>
            {#each links as l (l.id)}
              {@const c = card(l.card_id)}{@const r = result.get(syncKey(l))}{@const url = safeUrl(l.web_url)}
              <tr data-link={l.id} data-kind={l.kind}>
                <td data-label="Card" class="wrap">{#if c}<button class="cell-title" onclick={() => openCard(l.card_id)}>{c.title}</button><span class="cell-sub">{shortId(l.card_id)} | {c.status}</span>{:else}<code>{shortId(l.card_id)}</code><span class="cell-sub">not in the loaded card list</span>{/if}</td>
                <td data-label="GitLab item" class="wrap"><span class="badge plain forge-b" data-forge={l.kind}>{kindShort(l.kind)} {ref(l.kind, l.iid)}</span> <span class="fr-title">{l.title}</span>{#if url}<a class="cell-sub" href={url} target="_blank" rel="noopener noreferrer">Open in GitLab</a>{/if}</td>
                <td data-label="State"><span class="badge" data-tone={l.state === 'opened' ? 'info' : l.state === 'merged' ? 'ok' : 'unknown'} data-link-state><span class="shape" aria-hidden="true"></span>{l.state}</span><span class="cell-sub">updated <time datetime={l.updated_at} title={clock(l.updated_at)}>{relTime(l.updated_at, ui.now)}</time></span></td>
                <td data-label="Last sync" class="wrap sync-row" data-sync-row={l.id}>{#if !sync}<span class="faint">not run in this tab</span>{:else if !r}<span class="faint">not in the answer</span>{:else}
                  {#if r.posted}<span class="badge" data-tone="ok" data-comment-posted><span class="shape" aria-hidden="true"></span>completion comment posted</span>{/if}
                  {#if r.suggest}<span class="badge wrap" data-tone="warn" data-suggest><span class="shape" aria-hidden="true"></span>{r.suggest}</span>{#if c && c.status !== 'done'} <button class="link" onclick={() => { ui.view = 'board'; selectCard(l.card_id, 'workflow'); }}>Open its Workflow tab</button>{/if}{/if}
                  {#if !r.posted && !r.suggest}<span class="faint">refreshed, nothing to do</span>{/if}{/if}</td>
                <td data-label="Actions"><ConfirmButton small danger={false} label="Unlink" confirmLabel="Confirm unlink" disabled={ui.busy} onconfirm={() => unlink(l)} />{#if rowErr[l.id]}<p class="note bad" role="alert">{rowErr[l.id]}</p>{/if}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </div>
</section>
