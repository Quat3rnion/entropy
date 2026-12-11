<script>
  // The recorded transcript of a subagent's session (M773), read when its block is expanded: GET /api/sessions/:id/transcript. Messages,
  // tool rows, questions and nested subagent blocks, the same renderers as a card transcript.
  import AnswerText from './AnswerText.svelte';
  import HarnessNotice from './HarnessNotice.svelte';
  import ToolCallRow from './ToolCallRow.svelte';
  import ToolGroup from './ToolGroup.svelte';
  import {toolRuns} from '../lib/zen.js';
  import CardToolApproval from './CardToolApproval.svelte';
  import InteractionCard from './InteractionCard.svelte';
  import SubagentBlock from './SubagentBlock.svelte';
  import {api, enc} from '../lib/api.js';
  import {redactText} from '../lib/format.js';
  import {transcriptItems} from '../lib/toolfmt.js';
  let {sessionId, onopen = null, cardTitle = undefined, depth = 2} = $props();
  let data = $state(undefined), err = $state('');
  let token = 0;
  async function load() {
    const my = ++token; err = '';
    try { const r = await api(`/sessions/${enc(sessionId)}/transcript`); if (my === token) data = Array.isArray(r) ? r : []; }
    catch (e) { if (my === token) { err = e.message; if (data === undefined) data = null; } }
  }
  $effect(() => { sessionId; load(); });
  const items = $derived(transcriptItems(data ?? []));
</script>

<div class="sub-tr" data-sub-transcript={sessionId}>
  {#if err}<div class="note bad slim" role="alert" data-sub-tr-error><p>The subagent transcript could not be read: {err}</p><button type="button" class="btn small" onclick={load}>Retry</button></div>
  {:else if data === undefined}<p class="hint xs" role="status">Loading the subagent transcript...</p>
  {:else if data && !items.length}<p class="hint xs">The subagent session recorded no steps.</p>
  {/if}
  {#each toolRuns(items, it => it.call) as g (g.key)}
    {#if g.work}
      <ToolGroup count={g.items.length}>{#each g.items as x (x.item.i)}<ToolCallRow call={x.item.call} {cardTitle} />{/each}</ToolGroup>
    {:else}
      {@const it = g.item}
      {#if it.role === 'harness_notice'}<HarnessNotice record={it.text} at={it.at} />
      {:else if it.role === 'tool'}<ToolCallRow call={it.call} {cardTitle} />
      {:else if it.role === 'tool_approval'}<CardToolApproval part={it.approval} readOnly={it.reverted} {cardTitle} />
      {:else if it.role === 'subagent'}<SubagentBlock part={it.sub} {onopen} {cardTitle} depth={depth} />
      {:else if it.ref}<InteractionCard id={it.ref.id} />
      {:else if it.role === 'assistant' || it.role === 'assistant_interrupted'}<div class="m-text">{#if it.role === 'assistant_interrupted'}<span class="badge" data-tone="warn" data-interrupted>interrupted</span>{/if}<AnswerText text={it.text} label="subagent message" compact /></div>
      {:else if it.text}<p class="pre-wrap small sub-msg" data-role={it.role}><span class="eyebrow">{it.role === 'user' ? 'task' : it.role}</span> {#if ['steer', 'queued'].includes(it.role)}<span class="badge plain" data-delivered>delivered</span>{/if} {redactText(it.text)}</p>{/if}
    {/if}
  {/each}
</div>
