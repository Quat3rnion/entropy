<script>
  // One node of an openui-lang tree (M7.31), rendered recursively. ctx is shared by the whole block: field values, the button handler, the
  // chosen decision per card and whether the block still accepts actions. Text is agent-written: Markdown goes through the sanitising Markdown
  // component, every other string is rendered as text.
  import Self from './OpenUINode.svelte';
  import Markdown from './Markdown.svelte';
  import OuiChart from './OuiChart.svelte';
  import {badgeTone} from '../lib/openui.js';
  import {overflowing} from '../lib/overflow.js';
  let {node, ctx} = $props();
  const fid = $derived(`${ctx.uid}-${node.id}`);
  let tab = $state(0);
  function tabKey(e, i, n) {
    const k = {ArrowRight: 1, ArrowLeft: -1, Home: 'first', End: 'last'}[e.key]; if (k === undefined) return;
    e.preventDefault(); tab = k === 'first' ? 0 : k === 'last' ? n - 1 : (i + k + n) % n;
    queueMicrotask(() => document.getElementById(`${fid}-t${tab}`)?.focus());
  }
  const variant = v => (v === 'primary' ? 'primary' : v === 'destructive' ? 'danger' : v === 'ghost' ? 'ghost' : '');
  const toggle = (name, v, on) => { const cur = Array.isArray(ctx.values[name]) ? ctx.values[name] : []; ctx.values[name] = on ? [...new Set([...cur, v])] : cur.filter(x => x !== v); };
  const p = $derived(node.props);
</script>

{#if node.type === 'Stack'}
  <div class="oui-stack">{#each node.children as c (c.id)}<Self node={c} {ctx} />{/each}</div>
{:else if node.type === 'Row'}
  <div class="oui-row">{#each node.children as c (c.id)}<Self node={c} {ctx} />{/each}</div>
{:else if node.type === 'Card'}
  {@const gk = `g${node.id}`}{@const decision = ctx.collect && ctx.groupKeys.includes(gk)}{@const picked = decision ? ctx.picks[gk] : null}
  <section class="oui-card" aria-labelledby={p.title ? `${fid}-h` : undefined} data-oui="Card" data-decided={decision ? (picked ? 'true' : 'false') : undefined}>
    {#if p.title}<h4 id="{fid}-h" class="oui-card-h">{p.title}</h4>{/if}
    {#each node.children as c (c.id)}<Self node={c} {ctx} />{/each}
    {#if picked}<span class="sr">Chosen: {picked.label}</span>{/if}
  </section>
{:else if node.type === 'Details'}
  <details class="disclosure oui-details" data-oui="Details"><summary>{p.title || 'Details'}</summary><div class="dbody oui-stack">{#each node.children as c (c.id)}<Self node={c} {ctx} />{/each}</div></details>
{:else if node.type === 'Tabs'}
  {@const n = node.children.length}
  <div class="oui-tabs" data-oui="Tabs">
    <div class="seg scroll" role="tablist" aria-label="Tabs" use:overflowing>
      {#each node.children as t, i (t.id)}<button type="button" role="tab" id="{fid}-t{i}" aria-selected={tab === i} aria-controls="{fid}-p" tabindex={tab === i ? 0 : -1} onclick={() => (tab = i)} onkeydown={e => tabKey(e, i, n)}>{t.props.label}</button>{/each}
    </div>
    <div class="oui-stack" id="{fid}-p" role="tabpanel" aria-labelledby="{fid}-t{tab}">{#if node.children[tab]}{#each node.children[tab].children as c (c.id)}<Self node={c} {ctx} />{/each}{/if}</div>
  </div>
{:else if node.type === 'Tab'}
  <div class="oui-stack">{#each node.children as c (c.id)}<Self node={c} {ctx} />{/each}</div>
{:else if node.type === 'Text'}
  <div class="oui-text" data-oui="Text"><Markdown text={p.markdown} label="Text" compact /></div>
{:else if node.type === 'Badge'}
  <span class="badge oui-badge" data-oui="Badge" data-tone={badgeTone(p.tone)}><span class="shape" aria-hidden="true"></span>{p.label}</span>
{:else if node.type === 'Callout'}
  <div class="note oui-callout {({info: 'info', success: 'ok', warning: 'warn', error: 'bad'})[p.tone] ?? ''}" data-oui="Callout" data-tone={p.tone} role={p.tone === 'error' ? 'alert' : undefined}>
    {#if p.title}<p class="oui-callout-h"><b>{p.title}</b></p>{/if}<Markdown text={p.markdown} label={p.title || 'Callout'} compact />
  </div>
{:else if node.type === 'KeyValue'}
  <dl class="kv small-kv oui-kv" data-oui="KeyValue">{#each p.items as it, i (i)}<dt>{it.label}</dt><dd class="wrap-any">{it.value}</dd>{/each}</dl>
{:else if node.type === 'Table'}
  <div class="table-wrap free" data-oui="Table"><table class="data"><thead><tr>{#each p.columns as c, i (i)}<th>{c}</th>{/each}</tr></thead>
    <tbody>{#each p.rows as r, ri (ri)}<tr>{#each r as cell, ci (ci)}<td data-label={p.columns[ci] ?? ''} class="wrap">{cell}</td>{/each}</tr>{/each}</tbody></table></div>
{:else if node.type === 'Stat'}
  <div class="oui-stat" data-oui="Stat" data-tone={p.tone}><span class="oui-stat-l">{p.label}</span><span class="oui-stat-v num">{p.value}</span>{#if p.delta}<span class="badge plain oui-stat-d" data-tone={badgeTone(p.tone)}>{p.delta}</span>{/if}</div>
{:else if node.type === 'Progress'}
  <div class="oui-progress" data-oui="Progress">
    <div class="between"><span id="{fid}-l">{p.label}</span><span class="faint num">{p.value} / {p.max}</span></div>
    <div class="oui-bar" role="progressbar" aria-labelledby="{fid}-l" aria-valuemin="0" aria-valuemax={p.max} aria-valuenow={p.value}><span style="width:{(p.value / p.max) * 100}%"></span></div>
  </div>
{:else if node.type === 'Steps'}
  <ol class="oui-steps" data-oui="Steps" data-dir={p.direction}>
    {#each p.items as s, i (i)}<li data-status={s.status} aria-current={s.status === 'current' ? 'step' : undefined}><span class="oui-step-n" aria-hidden="true">{s.status === 'done' ? '\u2713' : s.status === 'error' ? '!' : i + 1}</span>
      <div class="oui-step-b"><b>{s.title}</b> <span class="sr">({s.status})</span>{#if s.markdown}<Markdown text={s.markdown} label={s.title} compact />{/if}</div></li>{/each}
  </ol>
{:else if node.type === 'BarChart' || node.type === 'LineChart'}
  <OuiChart kind={node.type === 'BarChart' ? 'bar' : 'line'} labels={p.labels} series={p.series} unit={p.unit} whole={p.whole} />
{:else if node.type === 'Series'}
  <p class="hint xs" data-oui="Series">Series {p.name}: {p.values.join(', ')}</p>
{:else if node.type === 'Choice'}
  <fieldset class="field oui-choice" data-oui="Choice" disabled={ctx.done}>
    <legend>{p.label || p.name}</legend>
    {#each p.options as o, i (i)}
      <label class="check oui-opt"><input type={p.multiple ? 'checkbox' : 'radio'} name="{fid}-{p.name}" value={o.value}
        checked={p.multiple ? (ctx.values[p.name] ?? []).includes(o.value) : ctx.values[p.name] === o.value}
        onchange={e => (p.multiple ? toggle(p.name, o.value, e.currentTarget.checked) : (ctx.values[p.name] = o.value))}>
        <span><span>{o.label}</span>{#if o.description}<span class="hint xs block">{o.description}</span>{/if}</span></label>
    {/each}
  </fieldset>
{:else if node.type === 'Input'}
  <label class="field oui-input" data-oui="Input"><span>{p.label || p.name}</span>
    {#if p.multiline}<textarea rows="3" placeholder={p.placeholder} bind:value={ctx.values[p.name]} disabled={ctx.done}></textarea>
    {:else}<input type="text" placeholder={p.placeholder} bind:value={ctx.values[p.name]} disabled={ctx.done} autocomplete="off">{/if}</label>
{:else if node.type === 'DateInput'}
  <label class="field oui-input" data-oui="DateInput"><span>{p.label || p.name}</span><input type={p.time ? 'datetime-local' : 'date'} bind:value={ctx.values[p.name]} disabled={ctx.done}></label>
{:else if node.type === 'Slider'}
  <label class="field oui-slider" data-oui="Slider"><span class="between"><span>{p.label || p.name}</span><output class="num">{ctx.values[p.name]}{p.unit ? ' ' + p.unit : ''}</output></span>
    <input type="range" min={p.min} max={p.max} step={p.step} bind:value={ctx.values[p.name]} disabled={ctx.done} aria-valuetext="{ctx.values[p.name]}{p.unit ? ' ' + p.unit : ''}"></label>
{:else if node.type === 'Button'}
  {@const chosen = ctx.collect && p.group !== 'root' && ctx.picks[p.group]?.id === node.id}
  <button type="button" class="btn small {variant(p.variant)} oui-btn" data-oui="Button" data-variant={p.variant} disabled={ctx.done || !ctx.canAct}
    aria-pressed={ctx.collect && p.group !== 'root' ? chosen : undefined} onclick={() => ctx.press(node)}>{p.label}</button>
{:else}
  <p class="hint xs oui-unknown" data-oui="Unknown">Unsupported component {p.name}.</p>
{/if}
