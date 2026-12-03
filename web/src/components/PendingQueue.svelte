<script>
  import {api, del, enc} from '../lib/api.js';
  import {ui, need, submit} from '../lib/store.svelte.js';
  import {moveQueue, pendingQueue} from '../lib/steering.js';
  import {redactText} from '../lib/format.js';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';

  let {session, revision = 0} = $props();
  let rows = $state([]), err = $state(''), editing = $state(''), draft = $state(''), busy = $state(false), serial = 0;
  const path = $derived(`/sessions/${enc(session)}/injections`);
  const restricted = $derived(need('PATCH', '/sessions/id/injections/id'));
  const queue = $derived(pendingQueue(rows));
  async function load(url = path) {
    const request = ++serial;
    try {
      const data = await api(url);
      if (request === serial && url === path) { rows = data; err = ''; }
    } catch (e) {
      if (request === serial && url === path) err = e.message;
    }
  }
  $effect(() => {
    const url = path;
    if (!session) return;
    rows = []; err = ''; editing = '';
    const timer = setInterval(() => { if (!busy && !document.hidden) load(url); }, 2000);
    return () => { serial++; clearInterval(timer); };
  });
  $effect(() => { revision; if (session) load(path); });
  async function update(id, payload) {
    if (busy || restricted) return;
    busy = true;
    const url = path;
    const ok = await submit(() => payload === null ? del(`${url}/${enc(id)}`) :
      api(`${url}/${enc(id)}`, {method: 'PATCH', body: JSON.stringify(payload)}),
    payload === null ? 'Queued message cancelled.' : 'Queue updated.', session, {concurrent: true});
    if (url === path) {
      if (!ok) err = ui.failure;
      else {
        editing = '';
        await load(url);
      }
    }
    busy = false;
  }
  function move(id, direction) {
    const change = moveQueue(queue, id, direction);
    if (change) update(id, change);
  }
</script>

{#if err}<p class="note bad slim" role="alert" data-queue-error>{err}</p>{/if}
{#if queue.length}
  <ol class="plain stack tight pending-queue" aria-label="Pending queued messages" data-pending-queue>
    {#each queue as row, index (row.id)}
      <li class="item-card" data-queued-id={row.id}>
        {#if editing === row.id}
          <label class="field"><span>Edit queued message {index + 1}</span><textarea rows="2" bind:value={draft}></textarea></label>
          <div class="cluster row-acts">
            <button type="button" class="btn small primary" disabled={busy || !draft.trim() || !!restricted} onclick={() => update(row.id, {text: draft.trim()})}>Save</button>
            <button type="button" class="btn small" onclick={() => (editing = '')}>Discard edit</button>
          </div>
        {:else}
          <div class="between"><span class="badge plain">{row.source === 'forge_event' ? 'Forge event' : `Pending ${index + 1}`}</span><p class="grow pre-wrap wrap-any small">{redactText(row.text)}</p></div>
          <div class="cluster row-acts">
            {#if row.source !== 'forge_event'}<button type="button" class="btn small" disabled={busy || !!restricted} onclick={() => { editing = row.id; draft = row.text; }}>Edit</button>{/if}
            <button type="button" class="btn small" disabled={busy || !!restricted || index === 0} aria-label="Move queued message {index + 1} up" onclick={() => move(row.id, -1)}>Up</button>
            <button type="button" class="btn small" disabled={busy || !!restricted || index === queue.length - 1} aria-label="Move queued message {index + 1} down" onclick={() => move(row.id, 1)}>Down</button>
            <ConfirmButton small label="Cancel message" confirmLabel="Confirm cancel" disabled={busy || !!restricted} onconfirm={() => update(row.id, null)} />
          </div>
        {/if}
      </li>
    {/each}
  </ol>
  <RoleNeed need={restricted} what="Change the queue" />
{/if}
