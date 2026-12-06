<script>
  import {onMount} from 'svelte';
  import {enc, noteStatus, post} from '../lib/api.js';
  import {applyEvent, approvalPath, splitTurn, sseParser, streamTurn, thinkLabel} from '../lib/chatstream.js';
  import {zenParts} from '../lib/zen.js';
  import {callImages} from '../lib/images.js';
  import {redactText} from '../lib/format.js';
  import {cards, need, refreshDetail, submit, ui, cardSpendingOf} from '../lib/store.svelte.js';
  import AnswerText from './AnswerText.svelte';
  import ApprovalChoices from './ApprovalChoices.svelte';
  import AgentChangeReview from './AgentChangeReview.svelte';
  import {approvalBody, isAgentChange} from '../lib/agentChangeReview.js';
  import ContextMeter from './ContextMeter.svelte';
  import SpendMark from './SpendMark.svelte';
  import GuidanceLine from './GuidanceLine.svelte';
  import HarnessNotice from './HarnessNotice.svelte';
  import InteractionCard from './InteractionCard.svelte';
  import MessageCall from './MessageCall.svelte';
  import MessageRow from './MessageRow.svelte';
  import ChildCardBlock from './ChildCardBlock.svelte';
  import RunGuidance from './RunGuidance.svelte';
  import SubagentBlock from './SubagentBlock.svelte';
  import ToolCallRow from './ToolCallRow.svelte';
  import ZenToggle from './ZenToggle.svelte';
  import ZenWork from './ZenWork.svelte';
  import {isMessagingLine} from '../lib/messages.js';
  import {asksIn} from '../lib/subagents.js';
  import {phaseLabel} from '../lib/phaseModels.js';

  let {card} = $props();
  let live = $state(null), session = $state(''), status = $state('connecting'), error = $state(''), gap = $state(false);
  let approvals = $state({}), changed = $state(0), ctl, retry, frame;
  const cardTitle = id => cards().find(c => c.id === id)?.title ?? '';
  const canApprove = $derived(!need('POST', '/permissions/approvals/id/approve'));
  async function decide(part, verb, remember, reviewedHash) {
    const id = part.requestId;
    if (!canApprove || !id || approvals[id]) return;
    approvals[id] = 'sending';
    const ok = await submit(() => post(approvalPath(id, verb), approvalBody(part.name, verb, remember, reviewedHash)), `Approval ${verb === 'approve' ? 'granted' : 'denied'}.`, card.title, {concurrent: true});
    approvals[id] = ok ? verb : '';
    if (!ok) error = ui.failure;
  }
  async function watch(id, attempts = 0) {
    const signal = ctl.signal, path = `/cards/${enc(id)}/run-stream`;
    try {
      const response = await fetch(`/api${path}`, {headers: {Accept: 'text/event-stream'}, signal});
      if (response.status === 204) {
        if (attempts < 12) retry = setTimeout(() => watch(id, attempts + 1), 500);
        else status = 'absent';
        return;
      }
      if (!response.ok) {
        noteStatus(path, response.status);
        const body = await response.json().catch(() => ({}));
        throw new Error(body.error || `Could not open the live stream (${response.status}).`);
      }
      if (signal.aborted || !response.body) return;
      status = 'live';
      const turn = streamTurn('', null, id);
      const flush = () => { frame = 0; live = structuredClone(turn); };
      const parser = sseParser((name, data) => {
        if (name === 'session_started') session = data?.session_id ?? '';
        else if (name === 'session_ended') { session = ''; status = 'checking'; splitTurn(turn, false, performance.now()); }
        else if (name === 'history_gap') gap = true;
        else if (name === 'done') {
          splitTurn(turn, false, performance.now()); status = 'finished';
          if (data?.error) error = data.error;
          ui.transcriptRev = (ui.transcriptRev ?? 0) + 1;
          refreshDetail();
        } else {
          applyEvent(turn, name, data, performance.now());
          if (name === 'injection_delivered') changed++;
          if (name === 'error') { status = 'failed'; error = turn.streamError; }
        }
        if (!frame) frame = requestAnimationFrame(flush);
      });
      const reader = response.body.getReader(), decoder = new TextDecoder();
      for (;;) {
        const {value, done} = await reader.read();
        if (done) break;
        parser.push(decoder.decode(value, {stream: true}));
      }
      if (!signal.aborted) {
        parser.push(decoder.decode()); parser.end();
        if (frame) cancelAnimationFrame(frame);
        if (turn.streaming) {
          applyEvent(turn, 'error', 'The live stream ended without a result.', performance.now());
          status = 'failed'; error = turn.streamError;
        }
        flush();
      }
    } catch (e) {
      if (!signal.aborted) { status = 'failed'; error = e.message; }
    }
  }
  function connect() {
    ctl?.abort(); clearTimeout(retry); if (frame) cancelAnimationFrame(frame); frame = 0;
    ctl = new AbortController(); error = ''; gap = false; status = 'connecting'; session = ''; live = null;
    watch(card.id);
  }
  onMount(() => {
    connect();
    return () => { ctl?.abort(); clearTimeout(retry); if (frame) cancelAnimationFrame(frame); };
  });
</script>

{#snippet part(owner, p, i)}
  {#if p.kind === 'run_model'}
    <span class="badge plain wrap" data-run-model={p.phase}>{redactText(phaseLabel(p.phase, p.model))}</span>
  {:else if p.kind === 'thinking'}
    <details class="think" data-thinking open={p.endedAt === null}><summary class="think-t">{thinkLabel(p)}</summary><p class="think-b pre-wrap wrap-any">{redactText(p.text)}</p></details>
  {:else if p.kind === 'text'}
    <AnswerText text={p.text} label="Assistant message" compact copy />
  {:else if p.kind === 'guidance'}
    <GuidanceLine {p} />
  {:else if p.kind === 'harness_notice'}
    <HarnessNotice notice={p.notice} />
  {:else if p.kind === 'tool' && isMessagingLine(p)}
    <MessageCall call={{name: p.name, args: p.args, output: p.output, messages: p.messages}} phase={p.state} />
  {:else if p.kind === 'tool'}
    <ToolCallRow call={{name: p.name, args: p.args, output: p.output, truncated: p.truncated, progress: p.progress}} phase={p.state} {cardTitle} />
  {:else if p.kind === 'message'}
    <MessageRow msg={p} />
  {:else if p.kind === 'child_card'}
    <ChildCardBlock child={p} />
  {:else if p.kind === 'interaction'}
    <InteractionCard id={p.id} where="card" seed={{kind: p.ikind, payload: p.payload, state: p.state, rev: p.rev}} />
  {:else if p.kind === 'approval'}
    {@const change = isAgentChange(p.name)}
    <div class="appr" data-card-approval={p.requestId}>
      <b>Allow <code>{p.name}</code>?</b>
      {#if p.orphan || approvals[p.requestId] === 'approve' || approvals[p.requestId] === 'deny'}
        <span class="hint">{p.orphan ? 'The tool is no longer waiting here.' : approvals[p.requestId] === 'approve' ? 'Approved' : 'Denied'}</span>
      {:else}
        {#snippet actions(reviewedHash)}
          <div class="cluster">
            <ApprovalChoices resources={change ? [] : p.resources} options={change ? [] : p.options} disabled={!canApprove || !!approvals[p.requestId] || (change && !reviewedHash)} onapprove={remember => decide(p, 'approve', remember, reviewedHash)} />
            <button type="button" class="btn small danger" disabled={!canApprove || !!approvals[p.requestId]} onclick={() => decide(p, 'deny')}>Deny</button>
          </div>
        {/snippet}
        {#if change}<AgentChangeReview requestId={p.requestId} tool={p.name} {actions} />
        {:else}{@render actions()}{/if}
      {/if}
    </div>
  {:else if p.kind === 'subagent'}
    <SubagentBlock part={p} renderPart={part} {cardTitle} depth={p.depth} />
  {/if}
{/snippet}

<section class="stack tight card-live-run" data-card-live aria-label="Live card run">
  <div class="between"><h3>Live run</h3><span class="cluster"><ContextMeter snap={live?.context} name="Live card context" /><SpendMark row={cardSpendingOf(card.id)} /><ZenToggle note={false} /></span></div>
  {#if status === 'connecting'}<p class="hint" role="status">Connecting to the card run...</p>{/if}
  {#if status === 'absent'}<div class="note warn slim" role="status">There is no live stream for this run. <button type="button" class="btn small" onclick={connect}>Retry</button></div>{/if}
  {#if status === 'checking'}<p class="hint" role="status">The agent finished. The controller is recording the outcome.</p>{/if}
  {#if gap}<p class="note warn" role="status">Some earlier live events are no longer available. Check the recorded transcript.</p>{/if}
  {#if error}<div class="note bad slim" role="alert">{error} {#if status === 'failed'}<button type="button" class="btn small" onclick={connect}>Retry</button>{/if}</div>{/if}
  {#if status === 'live' && !live?.parts.length}<p class="hint" role="status">Waiting for the agent...</p>{/if}
  {#if live}
    <div class="stack tight" data-card-live-parts>
      {#if ui.zen}
        {#each zenParts(live.parts, live.streaming) as group (group.key)}
          {#if group.work}
            {@const parts = group.items.map(item => item.item)}
            {@const asks = asksIn(parts).filter(a => a.part.kind === 'interaction' ? a.part.state === 'pending' : !a.part.orphan)}
            <ZenWork stats={group.stats} images={callImages(parts)}>
              {#snippet pinned()}{#each asks as a (a.part.id + ':' + a.index)}{@render part(a.owner, a.part, a.index)}{/each}{/snippet}
              {#each group.items as item (item.index)}{@render part(live, item.item, item.index)}{/each}
            </ZenWork>
          {:else}{@render part(live, group.item, group.index)}{/if}
        {/each}
      {:else}
        {#each live.parts as p, i (i)}{@render part(live, p, i)}{/each}
      {/if}
    </div>
  {/if}
  {#if status === 'live' && session}<RunGuidance {session} name="the card's agent" revision={changed} />{/if}
</section>
