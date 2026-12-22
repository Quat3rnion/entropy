<script>
  // Card run transcript (M7.28): GET /api/cards/:id/transcript -> {session, entries, runs} or null when the card never ran with a recorded session.
  // ?session=ID picks an older run; runs come newest first. Model turns are Markdown, tool calls are ToolCallRows with raw data behind Raw.
  import Combo from './Combo.svelte';
  import {followOutput} from '../lib/followOutput.js';
  import AnswerText from './AnswerText.svelte';
  import HarnessNotice from './HarnessNotice.svelte';
  import InteractionCard from './InteractionCard.svelte';
  import ToolCallRow from './ToolCallRow.svelte';
  import CardToolApproval from './CardToolApproval.svelte';
  import InfoNote from './InfoNote.svelte';
  import ZenToggle from './ZenToggle.svelte';
  import ZenWork from './ZenWork.svelte';
  import ChatDensityToggle from './ChatDensityToggle.svelte';
  import LineHead from './LineHead.svelte';
  import AttachmentList from './AttachmentList.svelte';
  import CheckpointRestore from './CheckpointRestore.svelte';
  import {callImages} from '../lib/images.js';
  import SubagentBlock from './SubagentBlock.svelte';
  import MessageRow from './MessageRow.svelte';
  import MessageCall from './MessageCall.svelte';
  import ChildCardBlock from './ChildCardBlock.svelte';
  import {messagesPath, readsById, isMessagingLine} from '../lib/messages.js';
  import {runs as zenRuns, callStats, toolRuns} from '../lib/zen.js';
  import ToolGroup from './ToolGroup.svelte';
  import {ui, cards, need} from '../lib/store.svelte.js';
  import {api, enc, post} from '../lib/api.js';
  import {relTime, clock, redactText, shortId} from '../lib/format.js';
  import {rawSafe} from '../lib/git.js';
  import {transcriptItems, runChoices} from '../lib/toolfmt.js';
  import {phaseLabel} from '../lib/phaseModels.js';
  let {card} = $props();
  // Every poll replaces `card`. The effects depend on this value, so a poll does not repeat the reads or close the restore dialog.
  const cardId = $derived(card.id);
  const LONG = 8;
  let data = $state(undefined), err = $state(''), absent = $state(false), run = $state(''), sessions = $state(null), open = $state(false), forKey = '';
  let snapshots = $state([]), restore = $state(null), checkpointError = $state('');
  const canRestore = $derived(!need('POST', '/checkpoints/id/restore'));
  const checkpoints = $derived(new Map(snapshots.filter(row => row.session_id === run && row.changed?.length).map(row => [row.step, row])));
  const items = $derived(transcriptItems(data?.entries));
  // Zen (M7.29): consecutive tool entries fold into one line; messages stay.
  // M773: subagent blocks fold into the same line ("· 2 subagents").
  // M775: message lines fold too ("· 3 messages"); child-card blocks stay visible.
  const zenItems = $derived(zenRuns(items, x => x.role === 'tool' || x.role === 'subagent' || x.role === 'message'));
  // M775: read state of the card's messages, read once per transcript load when it has messages.
  let reads = $state(null);
  const hasMessages = $derived(items.some(x => x.role === 'message' || x.call?.messages?.length));
  $effect(() => {
    if (!hasMessages || !ui.project) return;
    const p = ui.project, id = cardId; let active = true;
    ui.transcriptRev;
    api(messagesPath({project: p, card: id})).then(r => { if (active) reads = readsById(r); }).catch(() => { if (active) reads = null; });
    return () => { active = false; };
  });
  const runs = $derived(Array.isArray(data?.runs) ? data.runs : []);
  const choices = $derived(runChoices(runs, sessions, data?.session));
  const toolCount = $derived(items.filter(x => x.role === 'tool').length);
  // M7.37: Compact chat density draws each entry head as one `HH:MM nick>` line.
  const dense = $derived(ui.chatDensity === 'compact');
  const cardTitle = id => cards().find(c => c.id === id)?.title ?? '';
  let token = 0;
  async function load(session = '') {
    const id = cardId, my = ++token; err = ''; absent = false;
    const q = session && rawSafe(session) ? `?session=${session}` : '';
    try {
      const r = await api(`/cards/${enc(id)}/transcript${q}`);
      if (my !== token) return;
      if (!session && (!data || run !== r?.session?.id)) open = !!r && transcriptItems(r.entries).length <= LONG;
      data = r; run = r?.session?.id ?? '';
      if (r && Array.isArray(r.runs) && r.runs.length > 1 && sessions === null && ui.project) loadSessions();
    } catch (e) {
      if (my !== token) return;
      if (/\(404\)/.test(e.message)) { absent = true; data = null; } else { err = e.message; if (data === undefined) data = null; }
      open = true;
    }
  }
  async function loadSessions() {
    const p = ui.project;
    try { const r = await api(`/sessions?project=${enc(p)}`); if (p === ui.project) sessions = r; } catch { sessions = []; }
  }
  // Reload for another card, and after an automatic run (ui.transcriptRev).
  $effect(() => {
    const k = `${cardId}|${ui.transcriptRev ?? 0}`;
    if (k !== forKey) { const other = !forKey.startsWith(cardId + '|'); forKey = k; if (other) { data = undefined; sessions = null; run = ''; } load(); }
  });
  function pick(v) { if (v && v !== data?.session?.id) load(v); }
  const redo = () => post(`/sessions/${enc(restore.session_id)}/redo`, {}, 120000);
  // Only another card or another role closes the dialog. A new read keeps the last list until it answers.
  $effect(() => { cardId; canRestore; snapshots = []; restore = null; checkpointError = ''; });
  $effect(() => {
    const id = cardId;
    ui.transcriptRev;
    let active = true;
    if (canRestore) api(`/checkpoints?card=${enc(id)}`).then(r => { if (active && Array.isArray(r)) { snapshots = r; checkpointError = ''; } })
      .catch(e => { if (active) checkpointError = e.status === 404 ? 'This controller has no checkpoint endpoint.' : e.message; });
    return () => { active = false; };
  });
</script>

{#snippet tool(it)}
  {#if it.role === 'subagent'}<SubagentBlock part={it.sub} {cardTitle} />{:else if it.role === 'message'}<MessageRow msg={it.msg} readBy={reads?.get(it.msg.id)} />{:else if isMessagingLine(it.call)}<MessageCall call={it.call} {reads} />{:else}
  <ToolCallRow call={it.call} {cardTitle} />
  {@const checkpoint = checkpoints.get(it.step)}
  {#if canRestore && checkpoint && data?.session?.status !== 'running'}
    <button class="btn ghost small" type="button" onclick={() => (restore = checkpoint)}>Restore to before this</button>
  {/if}{/if}
{/snippet}
{#if restore}<CheckpointRestore checkpoint={restore} onclose={() => (restore = null)} onredo={restore.session_id ? redo : undefined} />{/if}

{#snippet msg(it, zen)}
  {#if it.role === 'harness_notice'}
    <HarnessNotice record={it.text} at={it.at} />
  {:else if it.role === 'run_model'}
    <span class="badge plain wrap" data-run-model={it.runModel?.phase}>{redactText(phaseLabel(it.runModel?.phase, it.runModel?.model))}</span>
  {:else if it.role === 'tool_approval'}
    <CardToolApproval part={it.approval} readOnly={it.reverted} {cardTitle} />
  {:else}
  <div class="ctr-msg" data-role={it.role}>
    {#if dense}<LineHead role={it.role} at={it.at} {zen} />{:else}
    <div class="between"><b class="xs" title={zen && it.at ? clock(it.at) : undefined}>{it.role}</b>{#if it.at}{#if zen}<time class="sr" datetime={it.at}>{clock(it.at)}</time>{:else}<time class="faint xs" datetime={it.at} title={clock(it.at)}>{relTime(it.at, ui.now)}</time>{/if}{/if}</div>{/if}
    {#if ['steer', 'queued', 'forge_event'].includes(it.role)}<span class="badge plain" data-delivered>delivered</span>{/if}
    {#if it.role === 'assistant_interrupted'}<span class="badge" data-tone="warn" data-interrupted>interrupted</span>{/if}
    {#if ['user', 'system', 'steer', 'queued', 'forge_event'].includes(it.role)}{#if it.text}<p class="pre-wrap small">{redactText(it.text)}</p>{/if}{#if it.attachments?.length}<AttachmentList ids={it.attachments} />{/if}{:else if it.ref}<InteractionCard id={it.ref.id} where="card" />{:else}<AnswerText text={it.text} label="{it.role} message" compact />{/if}
  </div>
  {/if}
{/snippet}

<details class="disclosure ctr" id="card-transcript" data-card-transcript bind:open>
  <summary><span>Transcript</span>
    {#if data}<span class="faint xs" data-transcript-count>{items.length} {items.length === 1 ? 'entry' : 'entries'}, {toolCount} tool {toolCount === 1 ? 'call' : 'calls'}{runs.length > 1 ? `, ${runs.length} runs` : ''}</span>
    {:else if data === null && !err && !absent}<span class="faint xs">never ran</span>{/if}</summary>
  <div class="dbody ctr">
    {#if err}<div class="note bad" role="alert" data-transcript-error><p>The transcript could not be read: {err}</p><button type="button" class="btn small" onclick={() => load(run)}>Retry</button></div>{/if}
    {#if absent}<p class="note warn" role="status" data-transcript-absent>This controller has no card transcript endpoint (HTTP 404). Update the controller to read run transcripts here.</p>
    {:else if data === undefined}<p class="hint">Loading the transcript...</p>
    {:else if data === null && !err}<div class="empty left" data-transcript-empty><h3>Never ran</h3><p>This card has no recorded run yet. An automatic run, or a worker that records a session, adds its transcript here.</p></div>
    {:else if data}
      {#if checkpointError}<p class="hint" role="status">Could not load checkpoints: {checkpointError}</p>{/if}
      {#if runs.length > 1}
        <div class="ctr-pick" data-run-picker><Combo label="Run" bind:value={() => run, v => pick(v)} options={choices} loading={false} empty="No runs." placeholder="Search runs" /></div>
      {/if}
      <div class="ctr-head"><p class="hint xs" data-transcript-session>Session <code title={data.session?.id}>{shortId(data.session?.id)}</code>{#if data.session?.status}, {data.session.status}{/if}{#if data.session?.created_at}, started <time datetime={data.session.created_at} title={clock(data.session.created_at)}>{relTime(data.session.created_at, ui.now)}</time>{/if}.
        <InfoNote topic="card transcripts">Each run of this card records a session. Expand a tool call for formatted output. Choose Raw to see the recorded arguments and output with hidden controls shown as escapes.</InfoNote></p>
        <span class="cluster"><ChatDensityToggle /><ZenToggle note={false} /></span></div>
      {#if !items.length}<p class="hint">This run recorded no entries.</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex (keyboard scrolling) -->
        <ol class="ctr-list" aria-label="Run transcript" tabindex="0" use:followOutput={[run, items]} data-chat-density={dense ? 'compact' : undefined}>
          {#if ui.zen}
            {#each zenItems as g (g.key)}
              {#if g.work}<li data-role="tool" data-zen-group><ZenWork stats={callStats(g.items.map(x => x.item.call ?? x.item.sub ?? x.item.msg))} images={callImages(g.items.map(x => x.item.call).filter(Boolean))}>{#each g.items as x (x.item.i)}{@render tool(x.item)}{/each}</ZenWork></li>
              {:else if g.item.role === 'child_card'}<li data-role="child_card"><ChildCardBlock child={g.item.child} /></li>
              {:else}<li data-role={g.item.role}>{@render msg(g.item, true)}</li>{/if}
            {/each}
          {:else}
          {#each toolRuns(items, it => it.call) as g (g.key)}
            {#if g.work}
              <li data-role="tool"><ToolGroup count={g.items.length}>{#each g.items as x (x.item.i)}{@render tool(x.item)}{/each}</ToolGroup></li>
            {:else}
              {@const it = g.item}
              <li data-role={it.role}>
                {#if it.role === 'tool' || it.role === 'subagent' || it.role === 'message'}{@render tool(it)}
                {:else if it.role === 'child_card'}<ChildCardBlock child={it.child} />
                {:else}{@render msg(it, false)}{/if}
              </li>
            {/if}
          {/each}
          {/if}
        </ol>
      {/if}
    {/if}
  </div>
</details>
