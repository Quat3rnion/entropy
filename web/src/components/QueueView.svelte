<script>
  import StatusMark from './StatusMark.svelte';
  import {ui, selectCard, dispatchTick} from '../lib/store.svelte.js';
  import {queueRows, filterCards, shortId} from '../lib/format.js';
  const rows = $derived(queueRows(ui.board));
  const visible = $derived(rows.filter(r => r.card && filterCards([r.card], ui.filters, ui.meta).length));
  const missing = $derived(rows.filter(r => !r.card).length);
  const title = id => ui.board?.cards.find(c => c.id === id)?.title ?? shortId(id);
</script>

{#if !ui.project}<div class="empty"><h2>No project open</h2><p>Open a project to read the dispatch plan.</p></div>
{:else}
  {#if ui.boardErrors.length}<p class="alert" role="alert">{ui.boardErrors.join(' | ')}</p>{/if}
  <section class="pad">
    <div class="between">
      <p class="muted">Order is the controller's current plan. The top row is next. A waiting row shows why it cannot be reserved.</p>
      <button class="btn primary" disabled={ui.busy || !rows.length} onclick={dispatchTick}>Run dispatch tick</button>
    </div>
    {#if !ui.board}<p class="hint">Loading queue...</p>
    {:else if !rows.length}<div class="empty"><h2>Queue is empty</h2><p>The dispatcher has no decisions. Cards must be ready before they join the plan.</p></div>
    {:else if !visible.length}<div class="empty"><h2>No queue rows match the filters</h2></div>
    {:else}
      <ol class="queue">
        {#each visible as r (r.cardId)}
          <li>
            <button class="row" aria-pressed={ui.selected === r.cardId} onclick={() => selectCard(r.cardId)}>
              <span class="pos" aria-label="Queue position {r.position}">{r.position}</span>
              <span class="grow">
                <span class="title ellipsis block">{r.card.title}</span>
                <span class="sub">
                  {#if r.next}<b class="ok-t">Next: will be reserved on the next tick</b>
                  {:else}<span class="warn-t">Waiting: {r.wait.text}</span>
                    {#if r.wait.ids.length}<span class="faint"> ({r.wait.ids.map(title).join(', ')})</span>{/if}
                  {/if}
                </span>
              </span>
              <StatusMark status={r.card.status} />
            </button>
          </li>
        {/each}
      </ol>
      {#if missing}<p class="hint">{missing} queue {missing === 1 ? 'row refers' : 'rows refer'} to cards not in the board payload.</p>{/if}
    {/if}
  </section>
{/if}
