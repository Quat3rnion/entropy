<script>
  // The card uses the project's loaded links and forge item choices.
  import {untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import ConnectedForge from './ConnectedForge.svelte';
  import {forgeSource} from '../lib/forgeSource.js';
  import {ui, need, submit, refreshForgeLinks, refreshBoard, selectCard} from '../lib/store.svelte.js';
  import {api, post, del, enc} from '../lib/api.js';
  import {relTime, clock, redactText} from '../lib/format.js';
  import {ref, kindLabel, kindShort, KINDS, settingsView, forgeQuery, page, linkPayload, importPayload, safeUrl, linkKey, linkProvider, IID_NOTE} from '../lib/forge.js';
  let {card} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let settings = $state(null), github = $state(null), setErr = $state(''), kind = $state('issue'), items = $state(null), itemsErr = $state(''), next = $state(null), loading = $state(false), pick = $state(''), msg = $state(null), rowErr = $state({}), token = 0;
  let configToken = 0, sourceReads = $state(0);
  let connected = $state(null);
  const links = $derived((ui.forgeLinks ?? []).filter(l => l.card_id === card.id));
  const restricted = $derived(need('POST', '/cards/id/forge/link'));
  const gitlab = $derived(settingsView(settings).gitlab);
  const repo = $derived(github ? `github.com/${github.toLowerCase()}` : gitlab);
  const have = $derived(new Set(links.map(l => linkKey(l.kind, String(l.gitlab_project), l.iid))));
  const itemRef = (kind, iid, gh) => gh ? `#${iid}` : ref(kind, iid);
  const options = $derived((items ?? []).filter(it => !have.has(linkKey(kind, repo, it.iid))).map(it => ({value: String(it.iid), label: `${itemRef(kind, it.iid, github)} ${redactText(it.title)}`, sub: `${it.merged ? 'merged' : it.state} | ${redactText(it.author || 'unknown')}`, keywords: (it.labels ?? []).join(' ')})));
  const chosen = $derived((items ?? []).find(it => String(it.iid) === pick));
  // Every poll replaces `card`. The source depends on the project only, and the item list has its own read token.
  const project = $derived(card.project_id || ui.project);
  $effect(() => {
    const p = project;
    sourceReads;
    const serial = ++configToken;
    untrack(async () => {
      const base = `/projects/${enc(p)}/forge`;
      try {
        const source = await forgeSource(p);
        if (serial !== configToken) return;
        github = source?.github ?? null;
        connected = source?.connected ?? null;
        if (!github && !connected) {
          const current = await api(base);
          if (serial === configToken) settings = current;
        }
        if (serial === configToken) setErr = '';
      } catch (e) { if (serial === configToken) setErr = e.message; }
    });
    return () => { configToken++; };
  });
  async function load(append = false) {
    const my = ++token; loading = true; if (!append) { items = null; itemsErr = ''; pick = ''; }
    try {
      const url = github ?
        `/projects/${enc(project)}/forge/github/${kind === 'merge_request' ? 'pulls' : 'issues'}?page=${append ? next : 1}` :
        `/forge/${kind === 'merge_request' ? 'merge_requests' : 'issues'}` + forgeQuery({project: ui.project, gitlab_project: gitlab, state: 'opened', page: append ? next : undefined});
      const r = page(await api(url)); if (my !== token) return; items = append ? [...(items ?? []), ...r.items] : r.items; next = r.next;
    }
    catch (e) { if (my === token) { itemsErr = e.message; items = items ?? []; } } finally { if (my === token) loading = false; }
  }
  $effect(() => { void [kind, repo]; if (repo) untrack(() => load()); return () => { token++; }; });
  async function link() {
    if (!chosen) return; msg = null; const it = chosen;
    const desc = `${github && kind === 'merge_request' ? 'pull request' : kindLabel(kind)} ${itemRef(kind, it.iid, github)}`;
    const ok = await submit(async () => { const r = await post(`/cards/${enc(card.id)}/forge/link`, github ? {forge: 'github', kind, iid: it.iid} : linkPayload(kind, gitlab, it.iid, it.web_url)); pick = ''; await refreshForgeLinks(); return r; }, `Linked ${desc}.`, card.title);
    msg = ok ? {ok: `Linked ${desc} to this card.`} : {error: ui.failure};
  }
  async function importIt() {
    if (!chosen) return; msg = null; const it = chosen;
    const ok = await submit(async () => { const r = await post(`/cards/${enc(card.id)}/forge/import`, importPayload(ui.project, kind, gitlab, it.iid, it.web_url)); msg = {created: r.card}; pick = ''; await Promise.all([refreshBoard(), refreshForgeLinks()]); return r; },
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
  <h3 id="fcl-h-{uid}">Forge links <span class="count" data-card-link-count>{links.length}</span></h3>
  {#if ui.forgeLinksError}<p class="note bad" role="alert" data-card-links-error>Forge links could not be read: {ui.forgeLinksError}</p>
  {:else if ui.forgeLinks === null}<p class="hint">Loading forge links...</p>
  {:else if !links.length}<p class="hint" data-no-card-links>No forge items are linked to this card.</p>
  {:else}
    <ul class="plain stack tight">
      {#each links as l (l.id)}
        {@const url = safeUrl(l.web_url)}
        {@const provider = linkProvider(l)}
        {@const pullForge = provider !== 'GitLab'}
        <li class="item-card" data-card-link={l.id}>
          <div class="between"><span class="cluster"><span class="badge plain forge-b" data-forge={l.kind}>{pullForge && l.kind === 'merge_request' ? 'PR' : kindShort(l.kind)} {itemRef(l.kind, l.iid, pullForge)}</span>
              <span class="badge" data-tone={l.state === 'opened' ? 'info' : l.state === 'merged' ? 'ok' : 'unknown'} data-link-state><span class="shape" aria-hidden="true"></span>{l.state}</span></span>
            {#if !l.id.startsWith('flnk-published-')}<ConfirmButton small danger={false} label="Unlink" confirmLabel="Confirm unlink" disabled={ui.busy || !!restricted} onconfirm={() => unlink(l)} />{/if}</div>
          <p class="fr-title">{redactText(l.title)}</p>
          <p class="sub">{provider}{#if !l.forge} project {redactText(l.gitlab_project)}{:else if connected && l.gitlab_project === connected.repository_key} · {connected.repository}{/if} | updated <time datetime={l.updated_at} title={clock(l.updated_at)}>{relTime(l.updated_at, ui.now)}</time>{#if url} | <a href={url} target="_blank" rel="noopener noreferrer">open in {provider}</a>{/if}</p>
          {#if rowErr[l.id]}<p class="note bad" role="alert">{rowErr[l.id]}</p>{/if}
        </li>
      {/each}
    </ul>
  {/if}

  {#if connected}
    <ConnectedForge {project} source={connected} {card} />
  {:else}
  <h4>Link a {github ? 'GitHub' : settings ? 'GitLab' : 'forge'} item</h4>
  <RoleNeed need={restricted} what="Change forge links" />
  {#if setErr}<p class="note bad" role="alert" data-card-settings-error>The forge settings could not be read: {setErr} <button type="button" class="btn small" onclick={() => sourceReads++}>Retry</button></p>
  {:else if !settings && !github}<p class="hint">Reading the forge settings...</p>
  {:else if !repo}<p class="hint" data-card-no-gitlab>No GitLab project is saved for this project. Set it up on the <button class="link" onclick={() => (ui.view = 'gitlab')}>Forge page</button>.</p>
  {:else}
    <div class="field"><span id="fck-{uid}">Kind</span><div class="seg" role="group" aria-labelledby="fck-{uid}">{#each KINDS as k (k.value)}<button type="button" aria-pressed={kind === k.value} onclick={() => (kind = k.value)}>{github && k.value === 'merge_request' ? 'Pull request' : k.label}</button>{/each}</div></div>
    <Combo label="{github ? '' : 'Open '}{kind === 'merge_request' ? (github ? 'pull request' : 'merge request') : 'issue'}" bind:value={pick} {options} loading={items === null && !itemsErr} error={itemsErr}
      empty="No more items to link on this page." placeholder="Search by title, number or label" hint={IID_NOTE} />
    <div class="cluster">{#if next}<button class="btn small" disabled={loading} onclick={() => load(true)}>Load more</button>{/if}
      <button class="btn small ghost" disabled={loading} onclick={() => load()}>Refresh items</button></div>
    <div class="cluster"><button class="btn small primary" disabled={ui.busy || !!restricted || !chosen} onclick={link} data-card-link-confirm>Link to this card</button>
      {#if !github}<button class="btn small" disabled={ui.busy || !!restricted || !chosen} onclick={importIt} data-card-import>Create a new card from it</button>{/if}</div>
    {#if msg?.error}<p class="note bad" role="alert" data-card-link-error>{msg.error}</p>
    {:else if msg?.ok}<p class="note ok" role="status">{msg.ok}</p>
    {:else if msg?.created}<p class="note ok" role="status" data-card-created>Created <button class="link" onclick={() => selectCard(msg.created.id, 'links')}>{msg.created.title}</button>. It is a new card, linked to the item; this card is unchanged.</p>{/if}
  {/if}
  {/if}
</section>
