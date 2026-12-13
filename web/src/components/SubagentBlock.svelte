<script>
  // One subagent (M773) inside an assistant turn: the chat stream, recorded chats, card transcripts and the Sessions view. The header has the
  // agent, the description, a live status, tokens and cost, and the expand toggle. Inside is the child's mini-transcript, drawn with the same
  // renderers as the parent (renderPart, from the page), then the result excerpt and Open session. A live block is open while it runs and closes
  // when it ends; a recorded block reads the child transcript only when it is expanded. Approvals and questions inside a collapsed live block
  // are drawn under its header, so they stay visible and can be answered.
  import AnswerText from './AnswerText.svelte';
  import SubagentTranscript from './SubagentTranscript.svelte';
  import LiveToolParts from './LiveToolParts.svelte';
  import {workStats} from '../lib/zen.js';
  import RunGuidance from './RunGuidance.svelte';
  import {STATUS_LABEL, STATUS_TONE, usageText, asksIn} from '../lib/subagents.js';
  import {redactText, shortId} from '../lib/format.js';
  import {ui} from '../lib/store.svelte.js';
  /** part: a live subagent part (chatstream.js) or a recorded one (parseSubagentEntry); renderPart(owner, part, index) draws a live child part. */
  let {part, renderPart = null, onopen = null, cardTitle = undefined, depth = 1} = $props();
  const uid = 'sa-' + Math.random().toString(36).slice(2, 8);
  let userOpen = $state(null);
  const status = $derived(part?.status || 'lost');
  const running = $derived(status === 'running');
  let readingSteps = $state(false);
  const open = $derived(userOpen ?? (!part?.recorded && (running || readingSteps)));
  const live = $derived(!part?.recorded);
  const asks = $derived(live ? asksIn([part]) : []);
  const pendingAsks = $derived(asks.filter(a => a.part.kind === 'interaction' ? a.part.state === 'pending' : !a.part.orphan));
  const use = $derived(usageText(part?.usage));
  const errors = $derived(workStats(part?.child?.parts).errors);
  const agent = $derived(part?.agent || 'subagent');
  const desc = $derived(part?.description || '');
  const name = $derived(`Subagent ${agent}${desc ? `: ${desc}` : ''}, ${STATUS_LABEL[status] ?? status}${use ? `, ${use}` : ''}`);
  function openSession() {
    if (!part?.sessionId) return;
    if (onopen) onopen(part.sessionId);
    else { ui.session = part.sessionId; ui.view = 'sessions'; }
  }
</script>

<section class="sub" data-subagent={part?.id} data-status={status} data-depth={depth} data-open={open ? 'true' : 'false'} data-recorded={part?.recorded ? 'true' : undefined} aria-label={name}>
  <div class="sub-h">
    <button type="button" class="sub-t" aria-expanded={open} aria-controls={uid} aria-label="{name}. {open ? 'Hide' : 'Show'} its steps" onclick={() => (userOpen = !open)}>
      <span class="think-chev" aria-hidden="true"></span>
      {#if running}<span class="spin" aria-hidden="true"></span>{:else}<span class="badge" data-tone={STATUS_TONE[status] ?? 'unknown'} data-sub-status><span class="shape" aria-hidden="true"></span>{STATUS_LABEL[status] ?? status}</span>{/if}
      <span class="sub-k">subagent</span>
      <b class="sub-a" data-sub-agent>{agent}</b>
      {#if desc}<span class="sub-d" data-sub-desc>{redactText(desc)}</span>{/if}
    </button>
    {#if running}<span class="sr" role="status">{agent} is running</span>{/if}
    {#if use}<span class="sub-u faint xs num" data-sub-usage>{use}</span>{/if}
    {#if errors}<span class="badge" data-tone="bad">{errors} {errors === 1 ? 'error' : 'errors'}</span>{/if}
  </div>
  {#if !open && pendingAsks.length && renderPart}
    <div class="sub-asks" data-sub-hoisted={pendingAsks.length}>
      {#each pendingAsks as a (a.part.id + ':' + a.index)}<p class="hint xs">From subagent <b>{a.agent || agent}</b>:</p>{@render renderPart(a.owner, a.part, a.index)}{/each}
    </div>
  {/if}
  <div class="sub-b" id={uid} hidden={!open} onfocusin={() => readingSteps = true}
    onfocusout={e => { if (!e.currentTarget.contains(e.relatedTarget)) readingSteps = false; }}>
    {#if open}
      {#if live}
        {#if part.prompt}<details class="disclosure flat inline sub-prompt"><summary>Task given</summary><div class="dbody"><p class="pre-wrap small">{redactText(part.prompt)}</p></div></details>{/if}
        <LiveToolParts owner={part.child} {renderPart} />
        {#if running && part.sessionId}<RunGuidance session={part.sessionId} name={agent} revision={part.child?.parts?.filter(p => p.kind === 'guidance').length ?? 0} />{/if}
        {#if running && !(part.child?.parts?.length)}<p class="hint xs" role="status" data-sub-waiting><span class="dots" aria-hidden="true"><i></i><i></i><i></i></span> Starting {agent}...</p>{/if}
        {#if part.child?.streamError}<p class="note bad slim" role="alert" data-sub-error>{part.child.streamError}</p>{/if}
      {:else if part.sessionId}
        <SubagentTranscript sessionId={part.sessionId} {onopen} {cardTitle} depth={depth + 1} />
      {:else}<p class="hint xs">The controller recorded no session for this subagent, so its steps cannot be shown.</p>{/if}
      {#if part.resultExcerpt}<div class="sub-res" data-sub-result><span class="eyebrow">Result</span><AnswerText text={part.resultExcerpt} label="result of subagent {agent}" compact /></div>
      {:else if status === 'lost'}<p class="hint xs" data-sub-lost>The parent run ended without a result from this subagent.</p>
      {:else if status === 'stopped'}<p class="hint xs">Stopped before it reported a result.</p>
      {:else if status === 'unknown'}<p class="hint xs" data-sub-unknown>The record still says running, but this page has no live events for it (for example after a controller restart). Open the session to see its state.</p>{/if}
    {/if}
    {#if part?.sessionId}<div class="sub-f"><button type="button" class="btn small ghost" data-sub-open onclick={openSession}>Open session</button><code class="faint xs" title={part.sessionId}>{shortId(part.sessionId)}</code></div>{/if}
  </div>
</section>
