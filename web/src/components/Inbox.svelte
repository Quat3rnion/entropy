<script>
  // Inbox (M7.31): what agents in this project wait on you for. The header button shows the count of pending interactions (read with every
  // board load, never faster) and opens a dialog with one row per interaction: where it comes from, a link there, and the same card to answer
  // it in place.
  import Dialog from './Dialog.svelte';
  import InteractionCard from './InteractionCard.svelte';
  import {ui, cards, openInteraction, refreshInteractions} from '../lib/store.svelte.js';
  import {inboxRows, KIND_LABEL} from '../lib/interactions.js';
  import {relTime, clock, shortId} from '../lib/format.js';
  let open = $state(false), answering = $state({});
  const rows = $derived(inboxRows(ui.interactions, {cards: cards(), sessions: ui.sessions ?? []}));
  const n = $derived(rows.length);
  const known = $derived(Array.isArray(ui.interactions));
  function go(r) { open = false; openInteraction(r); }
</script>

{#if ui.project}
  <button type="button" class="btn inbox-btn" data-inbox-btn data-count={known ? n : undefined} aria-haspopup="dialog"
    aria-label={known ? `Inbox: ${n} ${n === 1 ? 'request waits' : 'requests wait'} for you` : ui.interactionsAbsent ? 'Inbox: not available on this controller' : 'Inbox'}
    onclick={() => { open = true; refreshInteractions(); }}>
    <span>Inbox</span>{#if known && n}<span class="count inbox-count" data-tone="warn" data-inbox-count>{n}</span>{/if}
  </button>
{/if}
{#if open}
  <Dialog title="Inbox" onclose={() => (open = false)} label="Close the inbox">
    <div class="inbox" data-inbox>
      {#if ui.interactionsAbsent}<p class="note warn" role="status" data-inbox-absent>This controller has no interactions endpoint (HTTP 404), so requests from agents cannot be listed here. Update the controller.</p>
      {:else if ui.interactionsError}<div class="note bad" role="alert" data-inbox-error><p>The inbox could not be read: {ui.interactionsError}</p><button type="button" class="btn small" onclick={refreshInteractions}>Retry</button></div>{/if}
      {#if !ui.interactionsAbsent && ui.interactions === null && !ui.interactionsError}<p class="hint">Loading...</p>
      {:else if known && !n}<div class="empty left" data-inbox-empty><h3>Nothing waits for you</h3><p>When an agent asks a question, shows a page that needs an answer, or asks for a secret in this project, it is listed here.</p></div>
      {:else if n}
        <ul class="plain inbox-list" aria-label="Waiting for you">
          {#each rows as r (r.id)}
            <li class="item-card inbox-row" data-inbox-row={r.id} data-kind={r.kind}>
              <div class="between"><span class="cluster"><span class="badge plain">{KIND_LABEL[r.kind] ?? 'interaction'}</span><b class="wrap-any">{r.title}</b></span>
                {#if r.at}<time class="faint xs" datetime={r.at} title={clock(r.at)}>{relTime(r.at, ui.now)}</time>{/if}</div>
              <p class="hint xs">{r.agent ? `From ${r.agent}` : 'From an agent'}{r.card ? ' on card ' : r.session ? ' in chat session ' : ' in the project chat'}{#if r.card}<b>{r.card.title || shortId(r.card.id)}</b>{:else if r.session}<b>{r.session.label || shortId(r.session.id)}</b>{/if}.</p>
              <div class="cluster row-acts">
                {#if r.card}<button type="button" class="btn small" onclick={() => go(r)} data-inbox-open="card">Open the card</button>
                {:else}<button type="button" class="btn small" onclick={() => go(r)} data-inbox-open="chat">{r.session ? 'Open the chat session' : 'Open Chat'}</button>{/if}
                <button type="button" class="btn small" aria-expanded={!!answering[r.id]} aria-controls="inbox-a-{r.id}" onclick={() => (answering[r.id] = !answering[r.id])} data-inbox-answer>{answering[r.id] ? 'Hide' : 'Answer here'}</button>
              </div>
              <div id="inbox-a-{r.id}" hidden={!answering[r.id]}>{#if answering[r.id]}<InteractionCard id={r.id} row={ui.interactions.find(x => x.id === r.id)} where={r.card ? 'card' : 'chat'} />{/if}</div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </Dialog>
{/if}
