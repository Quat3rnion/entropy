<script>
  // "Schedule this card": POST /api/cards/:id/schedule {kind}. The project comes from the card on the controller, so this form sends only the repeat. The card is readied and
  // dispatched whenever the schedule runs, and only when the dispatch plan allows it. Existing schedules of the card are listed from GET /api/schedules?project=.
  import {onMount, untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {clock, relTime} from '../lib/format.js';
  import {UNITS, blankSchedule, kindProblem, cardSchedulePayload, frequentWarning, kindText, normaliseKind, targetOf} from '../lib/settings.js';

  let {card} = $props();
  let open = $state(false), f = $state({...blankSchedule()}), list = $state(null), err = $state(''), actionErr = $state('');
  const uid = Math.random().toString(36).slice(2, 7);
  let token = 0;
  const mine = $derived((list ?? []).filter(s => targetOf(s)?.type === 'card' && targetOf(s).id === card.id));
  const problem = $derived(kindProblem(f));
  const warn = $derived(frequentWarning(f));
  async function load() {
    const my = ++token;
    try { const r = await api(`/schedules?project=${enc(card.project_id)}`); if (my === token) { list = r; err = ''; } } catch (e) { if (my === token) err = e.message; }
  }
  // Every poll replaces `card`. Only another card closes the form; a status change reads the list again, because a schedule can cause it.
  const cardId = $derived(card.id), status = $derived(card.status);
  $effect(() => { cardId; open = false; actionErr = err = ''; f = {...blankSchedule()}; list = null; });
  $effect(() => { cardId; status; untrack(load); });
  // Close keeps the choices, so they stay a draft. Cancel discards them.
  const draft = {scope: 'card', label: 'card schedule', dirty: () => JSON.stringify(f) !== JSON.stringify(blankSchedule()), discard: () => { f = {...blankSchedule()}; open = false; actionErr = ''; }};
  onMount(() => registerDraft(draft));
  async function create() {
    if (problem || ui.busy) return; actionErr = '';
    const ok = await submit(() => post(`/cards/${enc(card.id)}/schedule`, cardSchedulePayload(f)), 'Schedule created for this card.', card.title);
    if (ok) { draft.discard(); await load(); } else actionErr = ui.failure;
  }
</script>

<section class="card-sched" aria-labelledby="cs-h-{uid}" data-card-schedule>
  <div class="between"><h3 id="cs-h-{uid}">Schedule {#if list && mine.length}<span class="count" data-cs-count>{mine.length}</span>{/if}</h3>
    <button class="btn small" aria-expanded={open} aria-controls="cs-f-{uid}" onclick={() => (open = !open)} data-schedule-card>{open ? 'Close' : 'Schedule this card'}</button></div>
  {#if err}<p class="hint err" data-cs-error>Schedules could not be read: {err} <button type="button" class="btn small" onclick={load}>Retry</button></p>
  {:else if list && !mine.length && !open}<p class="hint xs">This card has no schedule.</p>
  {:else if mine.length}
    <ul class="plain stack tight" aria-label="Schedules of this card">{#each mine as s (s.id)}<li class="xs" data-cs-schedule={s.id}><b>{kindText(normaliseKind(s.kind))}</b>, <span class="faint">{s.enabled ? 'enabled' : 'disabled'}{#if s.enabled}, next <time datetime={s.next_at} title={clock(s.next_at)}>{relTime(s.next_at, ui.now)}</time>{/if}</span></li>{/each}</ul>
    <p class="hint xs">Manage them under Control Center, Schedules.</p>
  {/if}
  {#if open}
    <form class="form item-card" id="cs-f-{uid}" aria-label="Schedule this card" onsubmit={e => { e.preventDefault(); create(); }}>
      <p class="hint xs">Times are UTC.<InfoNote topic="card schedules">Each time the schedule runs, the controller readies this card and dispatches it, if the dispatch plan allows it. Times are UTC.</InfoNote></p>
      <div class="field"><span id="cr-{uid}">Repeat</span>
        <div class="seg" role="group" aria-labelledby="cr-{uid}"><button type="button" aria-pressed={f.type === 'daily'} onclick={() => (f.type = 'daily')}>Daily at a time</button><button type="button" aria-pressed={f.type === 'interval'} onclick={() => (f.type = 'interval')}>Every interval</button></div></div>
      {#if f.type === 'daily'}
        <label class="field narrow-field"><span>Time of day (UTC)</span><input type="time" bind:value={f.time} required></label>
      {:else}
        <div class="split">
          <label class="field"><span>Every</span><input type="number" min="1" step="1" bind:value={f.every} required></label>
          <label class="field"><span>Unit</span><select bind:value={f.unit}>{#each UNITS as [u] (u)}<option value={u}>{u}</option>{/each}</select></label>
        </div>
      {/if}
      {#if warn}<p class="hint warn-t" data-frequent>{warn}</p>{/if}
      <div class="cluster"><button class="btn primary small" disabled={ui.busy || !!problem}>Create schedule</button><button type="button" class="btn small" onclick={() => { if (allowDiscard(draft)) open = false; }}>Cancel</button></div>
      {#if problem}<p class="hint xs" data-problem>Not ready: {problem}</p>{/if}
      {#if actionErr}<p class="note bad" role="alert" data-cs-action-error>{actionErr}</p>{/if}
    </form>
  {/if}
</section>
