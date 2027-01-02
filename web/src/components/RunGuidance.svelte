<script>
  import {enc, post} from '../lib/api.js';
  import {composerAction} from '../lib/steering.js';
  import {stopReceiptMessage} from '../lib/stopReceipt.js';
  import {ui, need, submit} from '../lib/store.svelte.js';
  import PendingQueue from './PendingQueue.svelte';
  import RoleNeed from './RoleNeed.svelte';

  let {session, name = 'the agent', showStop = true, showPending = true, revision = 0, onstop = undefined} = $props();
  let text = $state(''), busy = $state(false), stopped = $state(false), error = $state(''), changes = $state(0);
  const restricted = $derived(need('POST', '/sessions/id/inject'));
  async function inject(kind) {
    if (!session || restricted || busy || stopped || (kind !== 'stop' && !text.trim())) return;
    const message = text, id = session;
    busy = true; error = '';
    const ok = await submit(() => post(`/sessions/${enc(id)}/inject`, {kind, text: kind === 'stop' ? '' : message.trim()}),
      kind === 'queue' ? 'Message queued.' : kind === 'steer' ? 'Steer requested.' : receipt => stopReceiptMessage(receipt, 'Stop requested.'), name, {concurrent: true});
    if (session === id) {
      if (!ok) error = ui.failure;
      else if (kind === 'stop') { stopped = true; onstop?.(); }
      else { if (text === message) text = ''; changes++; }
    }
    busy = false;
  }
  function keydown(event) {
    const action = composerAction(event, true);
    if (action) { event.preventDefault(); inject(action); }
  }
</script>

{#if session}
  <div class="stack tight run-guidance" data-guidance-session={session}>
    {#if showPending}<PendingQueue {session} revision={`${revision}:${changes}`} />{/if}
    <label class="field"><span>Message to {name}</span><textarea rows="2" bind:value={text} onkeydown={keydown} disabled={!!restricted || stopped}></textarea></label>
    <div class="cluster">
      <button type="button" class="btn small primary" disabled={busy || !!restricted || stopped || !text.trim()} title="Send after the current turn (Enter)" onclick={() => inject('queue')}>Queue</button>
      <button type="button" class="btn small" disabled={busy || !!restricted || stopped || !text.trim()} title="Interrupt the current turn (Ctrl+Enter)" onclick={() => inject('steer')}>Steer</button>
      {#if showStop}<button type="button" class="btn small danger" disabled={busy || !!restricted || stopped} onclick={() => inject('stop')}>{stopped ? 'Stopping...' : 'Stop'}</button>{/if}
    </div>
    <RoleNeed need={restricted} what="Guide the run" />
    {#if error}<p class="note bad slim" role="alert">{error}</p>{/if}
  </div>
{/if}
