<script>
  // Dependency edges in both directions. Candidates come from the loaded card list only.
  import InfoNote from './InfoNote.svelte';
  import Combo from './Combo.svelte';
  import StatusMark from './StatusMark.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, cardChoices, selectCard, linkEdge, unlinkEdge} from '../lib/store.svelte.js';
  import {parentsOf, childrenOf, openParentsOf, parentChoices, childChoices, cardOptions, shortId} from '../lib/format.js';
  let {card} = $props();
  let newParent = $state(''), newChild = $state('');
  const cards = $derived(cardChoices());
  const loaded = $derived(ui.cardList !== null);
  const parents = $derived(parentsOf(card, cards)), children = $derived(childrenOf(card, cards)), open = $derived(openParentsOf(card, cards));
  const pOpts = $derived(cardOptions(parentChoices(card, cards))), cOpts = $derived(cardOptions(childChoices(card, cards)));
  const name = c => c.title || shortId(c.id);
  async function addParent() { const p = cards.find(c => c.id === newParent); if (p && await linkEdge(p.id, card.id, `${name(p)} -> ${name(card)}`)) newParent = ''; }
  async function addChild() { const c = cards.find(x => x.id === newChild); if (c && await linkEdge(card.id, c.id, `${name(card)} -> ${name(c)}`)) newChild = ''; }
</script>

<div class="stack">
  {#if ui.cardsError}<p class="note bad" role="alert">The card list could not be loaded: {ui.cardsError}. Edges and candidates below may be incomplete.</p>{/if}
  <section class="stack tight" aria-label="Parents">
    <h3>Parents (this card waits for them) <span class="count">{parents.length}</span></h3>
    {#if !loaded}<p class="hint">Loading cards...</p>
    {:else if !parents.length}<p class="hint">No parents. Nothing gates this card.</p>
    {:else}
      <ul class="plain stack tight">
        {#each parents as p (p.id)}
          <li class="item-card"><div class="between">
            <span class="cluster">{#if p.missing}<b>{shortId(p.id)}</b><span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>not in the loaded list</span>
              {:else}<button class="link" onclick={() => selectCard(p.id)}>{name(p)}</button><StatusMark status={p.status} />{/if}</span>
            <ConfirmButton small danger={false} label="Unlink" confirmLabel="Confirm unlink" disabled={ui.busy} onconfirm={() => unlinkEdge(p.id, card.id, `${name(p)} -> ${name(card)}`)} /></div>
            {#if p.missing || !['done', 'archived'].includes(p.status)}<p class="sub">Open: this parent holds the card until it is done or archived.</p>{:else}<p class="sub">Closed ({p.status}): satisfies the dependency.</p>{/if}</li>
        {/each}
      </ul>
      <p class="hint">{open.length ? `${open.length} open ${open.length === 1 ? 'parent holds' : 'parents hold'} this card back.` : 'All parents are closed.'} Unlinking the last open parent promotes a todo card to ready.</p>
    {/if}
    {#if card.status === 'running'}<p class="note warn">A running card cannot take a new parent: the controller refuses it because the edge cannot serialize a claim already taken.</p>
    {:else}
      <Combo label="Add a parent" bind:value={newParent} options={pOpts} loading={!loaded} error={ui.cardsError && !cards.length ? ui.cardsError : ''}
        empty="No other card can become a parent: every card is already linked, is a descendant (a cycle), or the project has no other cards." placeholder="Search cards by title or id"
        hint="Excludes this card, existing parents and descendants. The controller rejects cycles and cross-board links." />
      <div><button class="btn small" disabled={ui.busy || !newParent} onclick={addParent}>Link parent</button></div>
    {/if}
  </section>

  <section class="stack tight" aria-label="Children">
    <h3>Children (they wait for this card) <span class="count">{children.length}</span></h3>
    {#if !loaded}<p class="hint">Loading cards...</p>
    {:else if !children.length}<p class="hint">No children. No card waits for this one.</p>
    {:else}
      <ul class="plain stack tight">
        {#each children as c (c.id)}
          <li class="item-card"><div class="between"><span class="cluster"><button class="link" onclick={() => selectCard(c.id)}>{name(c)}</button><StatusMark status={c.status} /></span>
            <ConfirmButton small danger={false} label="Unlink" confirmLabel="Confirm unlink" disabled={ui.busy} onconfirm={() => unlinkEdge(card.id, c.id, `${name(card)} -> ${name(c)}`)} /></div></li>
        {/each}
      </ul>
    {/if}
    <Combo label="Add a child" bind:value={newChild} options={cOpts} loading={!loaded} error={ui.cardsError && !cards.length ? ui.cardsError : ''}
      empty="No other card can become a child: every card is already linked, is an ancestor (a cycle) or is running." placeholder="Search cards by title or id"
      hint="Excludes this card, existing children, ancestors and running cards (a running child cannot be linked)." />
    <div><button class="btn small" disabled={ui.busy || !newChild} onclick={addChild}>Link child</button></div>
  </section>
  <p class="hint">Children wait for their parents.<InfoNote topic="links" data-links-note>A child stays todo until every parent is done or archived. Done cards are not reopened: archive one and link a remediation card to it. The child's worker receives the parent's completion summary; the API does not serve that handoff, so it is not shown here.</InfoNote></p>
</div>
