<script module>
  import {SvelteMap} from 'svelte/reactivity';
  // Both surfaces share the lock. Closing the inspector does not resolve an unknown write.
  const attempts = new SvelteMap();
  const WRITE_TIMEOUT = 30000; // Allow the controller's 15-second upstream request to finish.
</script>
<script>
  import {untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import ForgeCredential from './ForgeCredential.svelte';
  import ForgeAuthOff from './ForgeAuthOff.svelte';
  import {api, enc, post} from '../lib/api.js';
  import {connectedName, safeUrl, sameRepository} from '../lib/forge.js';
  import {cardOptions, redactText} from '../lib/format.js';
  import {ui, need, refreshBoard, refreshForgeLinks, selectCard} from '../lib/store.svelte.js';

  let {project, source, card = null} = $props();
  const uid = $props.id();
  const provider = $derived(connectedName(source.forge));
  const base = $derived(`/projects/${enc(project)}/forge/connected`);
  let accountCheck = $state.raw(null), unchecked = $state(false);
  const account = $derived(accountCheck?.key === source.repository_key ? accountCheck.result : null);
  function checkAccount() {
    unchecked = false;
    accountCheck = {key: source.repository_key, result: api(`${base}/whoami`)};
  }
  const principal = $derived(ui.auth?.principal);
  const admin = $derived(ui.auth?.required && ['admin', 'owner'].includes(principal?.role));
  const credential = $derived(`${base}/credential`);
  const credentialNeed = $derived(need('GET', credential, {signedIn: true}) || need('PUT', credential, {signedIn: true}) || need('POST', `${credential}/remove`, {signedIn: true}));
  let kind = $state('issue'), pick = $state(''), target = $state(''), rows = $state([]), next = $state(null);
  let listedKey = $state(null), changedKey = $state(null);
  const stale = $derived(changedKey !== null && changedKey === source.repository_key);
  const scopedRows = $derived(!stale && listedKey === source.repository_key ? rows : []);
  let loading = $state(false), error = $state(''), receipt = $state(''), refusal = $state(''), checking = $state(false), checkError = $state(''), checked = $state('');
  const attempt = $derived(attempts.get(project));
  const saving = $derived(attempt?.state === 'sending');
  let generation = 0;
  const label = $derived(kind === 'issue' ? 'Issue' : 'Pull request');
  const options = $derived(scopedRows.map(r => ({value: String(r.iid), label: `#${r.iid} ${redactText(r.title || 'Untitled')}`,
    sub: [r.state, r.author && `by ${redactText(r.author)}`].filter(Boolean).join(' | '), keywords: (r.labels ?? []).join(' ')})));
  const chosen = $derived(scopedRows.find(r => String(r.iid) === pick));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('gitlab', () => ({provider, kind, number: chosen?.iid, title: chosen?.title, state: chosen?.state}));
  const cards = $derived((ui.cardList ?? []).filter(c => c.project_id === project));
  const cardId = $derived(card?.project_id === project ? card.id : cards.find(c => c.id === target)?.id);
  const matches = $derived(chosen ? (ui.forgeLinks ?? []).filter(l => l.project_id === project && l.gitlab_project === source.repository_key && l.kind === kind && l.iid === chosen.iid) : []);
  const linked = $derived(matches.some(l => l.card_id === cardId));
  const linksKnown = $derived(Array.isArray(ui.forgeLinks) && !ui.forgeLinksError);
  let confirming = $state(false);
  const linkNeed = $derived(need('POST', '/cards/id/forge/link'));
  const importNeed = $derived(need('POST', '/cards/new/forge/import'));
  const blocked = $derived(ui.busy || !!attempt || loading || !chosen || ui.project !== project);

  function clearReceipt() { receipt = ''; refusal = ''; checked = ''; confirming = false; }
  async function load(page = 1) {
    const gen = ++generation, requestedKey = source.repository_key;
    loading = true; error = '';
    if (page === 1) { rows = []; listedKey = null; next = null; pick = ''; clearReceipt(); }
    try {
      const r = await api(`${base}/${kind === 'issue' ? 'issues' : 'pulls'}?page=${page}`);
      if (gen !== generation || requestedKey !== source.repository_key) return;
      if (!sameRepository(r, requestedKey)) {
        changedKey = requestedKey; listedKey = null; rows = []; next = null; pick = ''; clearReceipt();
        return;
      }
      if (!Array.isArray(r?.items)) throw new Error('The controller did not return an item list.');
      rows = [...new Map([...rows, ...r.items].map(item => [item.iid, item])).values()];
      changedKey = null; listedKey = r.repository_key; next = r.next;
    } catch (e) { if (gen === generation) error = e.message; }
    finally { if (gen === generation) loading = false; }
  }
  // The parent can hand over a new source object for the same repository. Only another repository or kind resets the choice.
  const repositoryKey = $derived(source.repository_key);
  $effect(() => { void [base, kind, repositoryKey]; untrack(() => load()); return () => { generation++; }; });

  async function write(importing) {
    if (blocked || (importing ? importNeed || !linksKnown || (matches.length && !confirming) : linkNeed || !cardId || linked)) return;
    const gen = generation, body = {forge: source.forge, repository_key: listedKey, kind, iid: chosen.iid};
    const p = project, operation = {state: 'sending', importing, body, target: cardId};
    const description = `${label.toLowerCase()} #${chosen.iid}`;
    attempts.set(p, operation); checkError = ''; clearReceipt();
    try {
      const r = importing
        ? await post('/cards/new/forge/import', {...body, project_id: p}, WRITE_TIMEOUT)
        : await post(`/cards/${enc(cardId)}/forge/link`, body, WRITE_TIMEOUT);
      if (ui.project !== p) return;
      if (gen === generation) receipt = importing ? `Created card: ${redactText(r.card.title)}.` : `Linked ${description} to this card.`;
      if (importing) await refreshBoard(); // Also refreshes the card and forge link lists.
      else await refreshForgeLinks();
    } catch (e) {
      if (!e.status || e.status === 408 || e.status >= 500) attempts.set(p, {...operation, state: 'unknown'});
      else if (gen === generation) refusal = e.message;
    } finally { if (attempts.get(p) === operation) attempts.delete(p); }
  }

  async function checkOutcome() {
    const pending = attempt, p = project;
    if (pending?.state !== 'unknown' || checking || ui.project !== p) return;
    checking = true; checkError = '';
    try {
      const [links, cards] = await Promise.all([
        api(`/projects/${enc(p)}/forge/links`),
        pending.importing ? api(`/projects/${enc(p)}/cards`) : Promise.resolve(null),
      ]);
      if (ui.project !== p || attempts.get(p) !== pending) return;
      if (!Array.isArray(links) || (pending.importing && !Array.isArray(cards))) throw new Error('The controller did not return the current records.');
      ui.forgeLinks = links; ui.forgeLinksError = '';
      if (cards) { ui.cardList = cards; ui.cardsError = ''; }
      const {kind, iid, repository_key} = pending.body;
      const matches = links.filter(l => l.gitlab_project === repository_key && l.kind === kind && l.iid === iid && (pending.importing || l.card_id === pending.target));
      checked = matches.length
        ? `A matching link exists${cards ? `: ${matches.map(l => redactText(cards.find(c => c.id === l.card_id)?.title || l.card_id)).join(', ')}` : ' on this card'}. Check it before retrying.`
        : 'No matching link was found on refresh. Check the board or Links before retrying.';
      attempts.delete(p);
    } catch (e) { checkError = e.message; }
    finally { checking = false; }
  }
</script>

<section class="panel" aria-labelledby="{uid}-name" data-connected-forge>
  <header><h2 id="{uid}-name">{provider}</h2></header>
  <div class="body">
    <dl class="kv">
      <dt>Instance</dt><dd>{source.instance}</dd>
      <dt>Repository</dt><dd>{source.repository}</dd>
      <dt>Account</dt><dd>
        {#if unchecked}<span role="status">Account not checked since the token changed.</span>
        {:else if !account}<span role="status">Account not checked.</span>
        {:else}
        {#await account}<span role="status">Checking account...</span>
        {:then who}
          {#if stale || !sameRepository(who, source.repository_key)}<span class="bad-t" role="alert">Account not verified: the repository changed or was not identified. Reload the project forge.</span>
          {:else if who?.username}<span role="status">Verified as {redactText(who.username)}.</span>
          {:else}<span role="status">The controller did not return an account name.</span>{/if}
        {:catch e}<span class="bad-t" role="alert">Account not verified: {e.message}</span>
        {/await}
        {/if}
        <button class="link" onclick={checkAccount}>Check account</button>
      </dd>
    </dl>
    {#if !stale && admin && !credentialNeed}
      {#key JSON.stringify([principal.id, project, source.repository_key])}
        <ForgeCredential {project} {source} onchange={() => unchecked = true} />
      {/key}
    {:else if !stale && ui.auth?.status === 'ready' && !ui.auth?.required}
      <ForgeAuthOff what="the instance token" />
    {:else if !stale}
      <p class="hint">{admin ? 'This controller does not grant token management for this project.' : 'Only a signed-in administrator can manage the instance token.'}</p>
    {/if}
    <div class="field"><span id="{uid}-kind">Kind</span>
      <div class="seg" role="group" aria-labelledby="{uid}-kind">
        {#each ['issue', 'merge_request'] as k (k)}<button type="button" aria-pressed={kind === k} disabled={saving || stale} onclick={() => kind = k}>{k === 'issue' ? 'Issue' : 'Pull request'}</button>{/each}
      </div>
    </div>
    <Combo {label} {options} bind:value={pick} onchange={clearReceipt} disabled={saving || stale} loading={loading && !rows.length}
      empty={stale ? 'No items available until you reload.' : `No ${label.toLowerCase()}s returned for this repository.`} placeholder="Search by title, number or label" error={error} />
    {#if stale}<div class="note bad" role="alert">The repository changed or the controller did not identify it. Retry the list. If the project now uses another repository, reopen Forge.
      <button class="btn small" disabled={loading} onclick={() => load()}>Retry repository list</button></div>
    {:else if error}<div><button class="btn small" onclick={() => load(next ?? 1)}>Retry loading {label.toLowerCase()}s</button></div>
    {:else if listedKey}<div class="cluster">{#if next}<button class="btn small" disabled={loading || saving} onclick={() => load(next)}>{loading ? 'Loading...' : 'Load more'}</button>{/if}
      <button class="btn small ghost" disabled={loading || saving} onclick={() => load()}>Refresh items</button></div>{/if}
    {#if chosen}
      {#each matches as l (l.id)}
        <button class="btn small linked-card" onclick={() => { ui.view = 'board'; if (ui.view === 'board') selectCard(l.card_id, 'links'); }}>Open linked card: {cards.find(c => c.id === l.card_id)?.title || l.card_id}</button>
      {/each}
      <p class="hint">{redactText(chosen.title || 'Untitled')} · {chosen.state || 'State unknown'}{chosen.author ? ` · ${redactText(chosen.author)}` : ''}
        {#if safeUrl(chosen.web_url)} · <a href={safeUrl(chosen.web_url)} target="_blank" rel="noopener noreferrer">Open on {provider}</a>{/if}</p>
    {/if}
    {#if !card}<Combo label="Existing card" bind:value={target} options={cardOptions(cards)} onchange={clearReceipt} disabled={saving}
      loading={ui.cardList === null && !ui.cardsError} error={ui.cardsError} empty="This project has no cards." placeholder="Search cards by title" />{/if}
    <div class="cluster">
      <button class="btn primary" disabled={blocked || !!linkNeed || !cardId || linked} onclick={() => write(false)}>{card ? 'Link to this card' : 'Link to card'}</button>
      <button class="btn" disabled={blocked || !!importNeed || !linksKnown || confirming} onclick={() => matches.length ? confirming = true : write(true)}>{matches.length ? 'Create another card' : 'Create a new card'}</button>
    </div>
    {#if confirming && matches.length}
      <div class="note warn">This {label.toLowerCase()} already has a linked card. Create a separate card for the same item?
        <div class="cluster"><button class="btn small" disabled={blocked || !!importNeed || !linksKnown} onclick={() => write(true)}>Confirm second import</button>
          <button class="btn small" onclick={() => confirming = false}>Cancel import</button></div></div>
    {/if}
    {#if chosen && !linksKnown}<p class="hint" role="status">{ui.forgeLinksError ? 'Cannot check for existing links.' : 'Reading existing links…'}
      {#if ui.forgeLinksError}<button class="link" onclick={refreshForgeLinks}>Retry links</button>{/if}</p>{/if}
    <RoleNeed need={linkNeed || importNeed} what="Change forge links" />
    {#if saving}<p class="hint" role="status">Saving...</p>
    {:else if attempt?.state === 'unknown'}
      <div class="note warn" role="alert">The panel could not confirm the {attempt.importing ? 'import' : 'link'}. The controller may already have saved the change.
        Check {attempt.importing ? 'the board and Links' : 'Links on the card'} before retrying. Refreshing does not repeat the request.
        <div><button class="btn small" disabled={checking} onclick={checkOutcome}>{checking ? 'Refreshing...' : attempt.importing ? 'Refresh board and links' : 'Refresh links'}</button></div>
        {#if checkError}<p>Refresh failed: {checkError}</p>{/if}
      </div>
    {:else if refusal}<p class="note bad" role="alert">{refusal}</p>
    {:else if checked}<p class="note" role="status">{checked}</p>
    {:else if receipt}<p class="note ok" role="status">{receipt}</p>
    {:else if linked}<p class="hint" role="status">Already linked to this card.</p>{/if}
  </div>
</section>

<style>
  .seg { align-self: flex-start; }
  dd, .hint { overflow-wrap: anywhere; }
  .btn.linked-card { max-width: 100%; white-space: normal; overflow-wrap: anywhere; text-align: start; }
</style>
