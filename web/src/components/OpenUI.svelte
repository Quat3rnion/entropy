<script>
  // An openui-lang block (M7.31): parsed by lib/openui.js and drawn by OpenUINode. A program that does not parse shows its source and the
  // error, never an empty space. Buttons call onaction({text, button, value, values, choices}) and the block stops taking actions when the
  // call resolves true. With two or more Cards that hold Buttons, each card is one decision: a press marks the choice, and the choices are sent
  // together when every card has one, or earlier with "Send choices". Without onaction the block is display only.
  // source is the program as the agent wrote it. Secrets are hidden after the parse, so redaction cannot break a program.
  import OpenUINode from './OpenUINode.svelte';
  import {outcomeUnknown} from '../lib/api.js';
  import {redactText} from '../lib/format.js';
  import {parseOpenUI, initialValues, filledValues, buttonMessage, choicesMessage, answeredBy} from '../lib/openui.js';
  let {source = '', onaction = null, disabled = false, label = 'Interface block', actionNote = '', answered = '', asked = false} = $props();
  const uid = 'oui-' + Math.random().toString(36).slice(2, 8);
  const parsed = $derived(parseOpenUI(source, {redact: true}));
  const short = $derived(asked && (!parsed.ok || parsed.unknown.length > 0));
  const cardGroups = $derived(parsed.ok ? parsed.groups.filter(g => g.key !== 'root') : []);
  let sending = $state(false), err = $state(''), unknown = $state(false), sent = $state('');
  const ctx = $state({uid, values: {}, picks: {}, done: false, canAct: false, collect: false, groupKeys: [], press: () => {}});
  let forSource = null;
  $effect(() => {
    const src = source;
    if (src !== forSource) { forSource = src; ctx.values = parsed.ok ? initialValues(parsed.fields) : {}; ctx.picks = {}; ctx.done = false; sent = ''; err = ''; }
  });
  // A recorded block whose answer is the next operator message in the transcript stays done after a reload.
  $effect(() => { if (onaction && !ctx.done && answeredBy(parsed, answered)) { ctx.done = true; sent = answered; } });
  $effect(() => { ctx.collect = cardGroups.length >= 2; ctx.groupKeys = cardGroups.map(g => g.key); });
  $effect(() => { ctx.canAct = !!onaction && !disabled && !sending; });
  const chosen = $derived(cardGroups.filter(g => ctx.picks[g.key]));

  async function send(result) {
    if (!onaction || sending || ctx.done) return;
    sending = true; err = '';
    try {
      const ok = await onaction(result);
      if (ok !== false) { ctx.done = true; sent = result.text; }
    } catch (e) { err = e?.message ?? String(e); unknown = outcomeUnknown(e); }
    finally { sending = false; }
  }
  const values = () => filledValues(ctx.values, parsed.fields);
  function choicesResult() {
    const choices = cardGroups.filter(g => ctx.picks[g.key]).map(g => ({title: g.title, label: ctx.picks[g.key].label, value: ctx.picks[g.key].value}));
    return {text: choicesMessage(choices, [{values: ctx.values, fields: parsed.fields}]), button: choices.map(c => c.label).join(', '), value: null, values: values(), choices};
  }
  ctx.press = node => {
    if (!ctx.canAct || ctx.done) return;
    const b = node.props;
    if (ctx.collect && b.group !== 'root') {
      if (ctx.picks[b.group]?.id === node.id) { delete ctx.picks[b.group]; return; }
      const g = cardGroups.find(x => x.key === b.group);
      ctx.picks[b.group] = {id: node.id, label: b.label, value: b.value, title: g?.title ?? ''};
      if (!parsed.fields.length && cardGroups.every(x => ctx.picks[x.key])) send(choicesResult());
      return;
    }
    if (ctx.collect && chosen.length) { const r = choicesResult(); send({...r, text: `${buttonMessage(b, {}, [])}\n${r.text}`, button: b.label, value: b.value}); return; }
    send({text: buttonMessage(b, ctx.values, parsed.fields), button: b.label, value: b.value, values: values(), choices: []});
  };
</script>

<div class="oui" data-openui={parsed.ok ? 'ok' : 'error'} data-done={ctx.done ? 'true' : undefined} role="group" aria-label={label}>
  {#if short}
    <p class="hint xs" data-openui-asked>The agent was asked to correct this block.</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <details class="disclosure flat"><summary>Source</summary><div class="dbody"><pre class="oui-src" tabindex="0" aria-label="openui-lang source">{redactText(source)}</pre></div></details>
  {:else if !parsed.ok}
    <p class="note warn slim" role="status" data-openui-error>This interface block could not be drawn: {parsed.error}. Its source is shown instead.</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="oui-src" tabindex="0" aria-label="openui-lang source">{redactText(source)}</pre>
  {:else}
    <OpenUINode node={parsed.root} {ctx} />
    {#if ctx.collect && !ctx.done}
      <div class="oui-foot cluster" data-openui-choices>
        <span class="hint xs" role="status">{chosen.length} of {cardGroups.length} decisions made.</span>
        {#if onaction}<button type="button" class="btn small primary" data-send-choices disabled={!chosen.length || !ctx.canAct} onclick={() => send(choicesResult())}>Send choices</button>{/if}
      </div>
    {/if}
    {#if parsed.buttons.length && !onaction}<p class="hint xs" data-openui-inert>{actionNote || 'The buttons of this block work in the chat where it was sent.'}</p>{/if}
    {#if sending}<p class="hint xs" role="status">Sending...</p>{/if}
    {#if err}<p class="note {unknown ? 'warn' : 'bad'} slim" role="alert" data-openui-send-error>{#if unknown}<b>Result not known.</b> {err} Your choices are still here.{:else}Not sent: {err}{/if}</p>{/if}
    {#if ctx.done && sent}<p class="hint xs" role="status" data-openui-sent>Sent: <span class="pre-wrap">{sent}</span></p>{/if}
  {/if}
</div>
