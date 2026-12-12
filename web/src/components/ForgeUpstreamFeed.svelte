<script>
  import {onDestroy} from 'svelte';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc} from '../lib/api.js';
  import {cardOptions, redactText} from '../lib/format.js';
  import {ui, need, refreshForgeLinks} from '../lib/store.svelte.js';

  let {project, upstream, path} = $props();
  const pulls = $derived(upstream.platform === 'github' ? 'Pull requests' : 'Merge requests');
  const cards = $derived((ui.cardList ?? []).filter(c => c.project_id === project));
  const linkNeed = $derived(need('POST', '/cards/id/forge/link'));
  let feed = $state(''), items = $state([]), next = $state(null), busy = $state(false), error = $state('');
  let selected = $state(null), target = $state(''), receipt = $state('');
  const chosen = $derived(cards.find(c => c.id === target));
  const kind = $derived(feed === 'issues' ? 'issue' : 'merge_request');
  const ref = iid => `${feed === 'pulls' && upstream.platform === 'gitlab' ? '!' : '#'}${iid}`;
  const linked = iid => ui.forgeLinks?.some(l => l.gitlab_project === upstream.repository_key && l.kind === kind && l.iid === iid && l.card_id === target);
  let live = true;
  onDestroy(() => { live = false; });

  function select(iid) {
    selected = iid; target = ''; receipt = ''; error = '';
  }
  async function load(which, page = 1) {
    if (busy || need('GET', `${path}/${which}`)) return;
    select(null);
    if (page === 1) { items = []; next = null; }
    feed = which; busy = true;
    try {
      const data = await api(`${path}/${feed}?page=${page}`, {cache: 'no-store', redirect: 'error'});
      if (!Array.isArray(data?.items) || data.items.some(i => !Number.isSafeInteger(i?.iid) || i.iid <= 0)
          || (data.repository_key != null && data.repository_key !== upstream.repository_key)) throw new Error();
      items = [...new Map([...items, ...data.items].map(i => [i.iid, i])).values()];
      next = Number.isSafeInteger(data.next) && data.next > page ? data.next : null;
    } catch (e) {
      error = e.status === 404 ? 'This feed is unavailable. Refresh the upstreams.' : 'Could not load this feed. Check the upstream token and try again.';
    } finally { busy = false; }
  }
  async function link() {
    if (busy || !live || project !== ui.project || !chosen || !selected || linked(selected) || linkNeed) return;
    busy = true; error = '';
    const title = chosen.title;
    try {
      await api(`/cards/${enc(target)}/forge/link`, {method: 'POST', redirect: 'error',
        body: JSON.stringify({upstream_id: upstream.id, repository_key: upstream.repository_key, kind, iid: selected})});
      if (!live || project !== ui.project) return;
      receipt = `Linked ${ref(selected)} to ${redactText(title)}.`;
      selected = null;
      await refreshForgeLinks();
    } catch {
      error = 'Could not confirm the link. Check the card links before trying again.';
    } finally { busy = false; }
  }
</script>

<div class="cluster">
  {#each ['issues', 'pulls'] as which}
    {@const denied = need('GET', `${path}/${which}`)}
    <button class="btn small" aria-pressed={feed === which} disabled={busy || !!denied} onclick={() => load(which)}>{which === 'issues' ? 'Issues' : pulls}</button>
    <RoleNeed need={denied} what="reading this feed" />
  {/each}
  {#if feed}<button class="btn small ghost" disabled={busy} onclick={() => { feed = ''; select(null); items = []; }}>Close feed</button>{/if}
</div>
{#if feed}
  {#if busy}<p class="hint" role="status">{selected ? 'Linking card...' : 'Reading upstream...'}</p>
  {:else if error}<p class="note warn" role="alert">{error}</p>
  {:else if receipt}<p class="ok-t" role="status">{receipt}</p>
  {:else if !items.length}<p class="hint" role="status">No {feed === 'issues' ? 'issues' : pulls.toLowerCase()} found.</p>{/if}
  {#each items as item (item.iid)}
    <div class="between item">
      <div class="grow"><strong>{ref(item.iid)} {redactText(item.title) || 'Untitled'}</strong> <span class="hint">{redactText(item.state)}</span></div>
      <button class="btn small" disabled={busy || !!linkNeed} aria-expanded={selected === item.iid}
        onclick={() => select(selected === item.iid ? null : item.iid)}>{selected === item.iid ? 'Cancel link' : 'Link to card'}</button>
      <RoleNeed need={linkNeed} what="linking cards" />
    </div>
    {#if selected === item.iid}
      <Combo label="Card to link {ref(item.iid)} to" bind:value={target} options={cardOptions(cards)}
        loading={ui.cardList === null && !ui.cardsError} error={ui.cardsError ? 'Could not load cards.' : ''}
        empty="No cards in this project." disabled={busy} />
      <div><button class="btn primary" disabled={!chosen || busy || !!linkNeed || linked(item.iid)} onclick={link}>{linked(item.iid) ? 'Already linked' : 'Confirm link'}</button></div>
    {/if}
  {/each}
  {#if next}<div><button class="btn small" disabled={busy} onclick={() => load(feed, next)}>Load more</button></div>{/if}
{/if}

<style>
  .item { border-top: 1px solid var(--line-soft); padding-top: var(--gap-in); }
  .item .grow { flex-basis: 14rem; }
  .btn[aria-pressed=true] { border-color: var(--accent); background: var(--accent-soft); }
</style>
