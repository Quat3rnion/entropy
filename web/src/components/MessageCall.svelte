<script>
  // An agent_message tool call that sent or read messages (M775): its messages as conversation lines instead of a generic tool row. The exact
  // arguments and output of the call stay one step away behind Raw, as on every tool row (M7.28).
  import MessageRow from './MessageRow.svelte';
  import {rawOf, rawCopyText, toolStatus} from '../lib/toolfmt.js';
  import {redactText} from '../lib/format.js';
  import {toolExact, toolRecord} from '../lib/tool-text.js';
  import {messageSystemText} from '../lib/messages.js';
  /** call: {name, args, output, messages}; phase: the stream state, or '' for a recorded call; reads: Map(id -> read_by) when loaded. */
  let {call, phase = '', reads = null} = $props();
  const uid = 'mc-' + Math.random().toString(36).slice(2, 7);
  let raw = $state(false), copyState = $state('');
  const r = $derived(rawOf(call));
  const status = $derived(toolStatus(phase || 'done', call?.output));
  // join, take_wake and ack emit no message: a small muted system line.
  const sys = $derived(call?.messages?.length ? '' : messageSystemText(call));
  async function copy() {
    try { await navigator.clipboard.writeText(redactText(rawCopyText(call))); copyState = 'Copied'; } catch { copyState = 'Copy failed'; }
    setTimeout(() => (copyState = ''), 1600);
  }
</script>

<div class="msgc" class:msgc-sys={!!sys} data-message-call data-status={status} data-system={sys ? 'true' : undefined}>
  {#each call?.messages ?? [] as m (m.id)}<MessageRow msg={m} readBy={reads?.get(m.id)} toolPreview />{/each}
  <div class="tc-raw-bar msgc-raw">
    {#if sys}<p class="msgc-line faint xs" data-system-line>{#if status === 'running'}<span class="spin" aria-hidden="true"></span>{/if}{toolExact(redactText(sys))}</p>{/if}
    {#if status === 'error'}<span class="badge" data-tone="bad"><span class="shape" aria-hidden="true"></span>error</span>{/if}
    <button type="button" class="btn small ghost" aria-pressed={raw} aria-controls={uid} aria-label="Raw agent_message call" data-raw-toggle onclick={() => (raw = !raw)}>Raw</button>
    {#if raw}<button type="button" class="btn small ghost" data-raw-copy onclick={copy}>{copyState || (r.entry ? 'Copy record' : 'Copy preview')}</button><span class="sr" role="status">{copyState}</span>{/if}
  </div>
  <div id={uid} class="tc-raw" hidden={!raw} data-raw>
    {#if raw}
      <p class="hint xs">{r.entry ? 'Hidden controls appear as escapes. Copy record keeps the recorded controls. Secrets are masked in both.' : 'Copy preview copies the call as received. The output may be incomplete or already escaped. Secrets are masked.'}</p>
      <p class="eyebrow">Arguments</p><pre tabindex="0" aria-label="Arguments of agent_message" data-raw-args>{r.args ? toolRecord(redactText(r.args)) : '(not recorded)'}</pre>
      <p class="eyebrow">Output</p><pre tabindex="0" aria-label="{r.entry ? 'Recorded output' : 'Output preview'} of agent_message" data-raw-output>{r.output ? toolRecord(redactText(r.output)) : '(no output)'}</pre>
    {/if}
  </div>
</div>
