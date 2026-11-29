<script>
  import CardRow from './CardRow.svelte';
  import {ui, cards, createCard} from '../lib/store.svelte.js';
  import {STATUSES, STATUS_HELP, filterCards, queueRows} from '../lib/format.js';
  let title = $state(''), body = $state(''), priority = $state(0), deps = $state(''), open = $state(false);
  const all = $derived(cards());
  const byId = $derived(new Map(all.map(c => [c.id, c])));
  const shown = $derived(filterCards(all, ui.filters, ui.meta));
  const pos = $derived(new Map(queueRows(ui.board).map(r => [r.cardId, r.position])));
  const groups = $derived(STATUSES.map(s => ({status: s, rows: shown.filter(c => c.status === s)})).filter(g => g.rows.length));
  const flat = $derived([...shown].sort((a, b) => (pos.get(a.id) ?? 1e6) - (pos.get(b.id) ?? 1e6) || b.created_at.localeCompare(a.created_at)));
  async function submit(e) {
    e.preventDefault();
    const ok = await createCard({title, body, priority, dependencies: deps.split(',').map(x => x.trim()).filter(Boolean)});
    if (ok) { title = body = deps = ''; priority = 0; open = false; }
  }
  function nav(e) {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    const rows = [...e.currentTarget.querySelectorAll('[data-row]')];
    const i = rows.indexOf(document.activeElement); if (i < 0) return;
    e.preventDefault(); rows[Math.max(0, Math.min(rows.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))].focus();
  }
</script>

{#if !ui.project}
  <div class="empty"><h2>No project open</h2><p>Pick a project in the left rail, open one by ID, or create one. The controller does not list projects, so recent projects are remembered in this browser.</p></div>
{:else}
  {#if ui.boardErrors.length}<p class="alert" role="alert">{ui.boardErrors.join(' | ')}</p>{/if}
  <details class="newcard" bind:open>
    <summary class="btn">New card</summary>
    <form class="form" onsubmit={submit}>
      <label class="field"><span>Title</span><input required bind:value={title}></label>
      <label class="field"><span>Description</span><textarea rows="3" bind:value={body}></textarea></label>
      <div class="split">
        <label class="field"><span>Priority</span><input required type="number" step="1" min="-2147483648" max="2147483647" bind:value={priority}></label>
        <label class="field"><span>Dependency IDs (comma-separated)</span><input bind:value={deps} spellcheck="false"></label>
      </div>
      <div><button class="btn primary" disabled={ui.busy || !title.trim()}>Create card</button></div>
    </form>
  </details>

  {#if !ui.board}<p class="hint pad">Loading board...</p>
  {:else if !all.length}<div class="empty"><h2>No cards yet</h2><p>Create a card to start. New cards begin as draft; mark one ready so a dispatch tick can reserve it.</p></div>
  {:else if !shown.length}<div class="empty"><h2>No cards match the filters</h2><p>{all.length} cards hidden. Clear the filters in the toolbar.</p></div>
  {:else if ui.grouped}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div class="list" role="list" onkeydown={nav}>
      {#each groups as g (g.status)}
        <details class="group" open>
          <summary><span class="dot" data-status={g.status} aria-hidden="true"></span><b>{g.status}</b><span class="count">{g.rows.length}</span><span class="faint hide-s">{STATUS_HELP[g.status]}</span></summary>
          {#each g.rows as c (c.id)}<div role="listitem"><CardRow card={c} position={pos.get(c.id)} {byId} /></div>{/each}
        </details>
      {/each}
    </div>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div class="list" role="list" onkeydown={nav}>
      {#each flat as c (c.id)}<div role="listitem"><CardRow card={c} position={pos.get(c.id)} {byId} /></div>{/each}
    </div>
  {/if}
{/if}
