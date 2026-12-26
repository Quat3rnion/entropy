<script>
  // Text of a root request exactly as it is: no Markdown, and invisible or direction characters show escaped and marked.
  import {visibleParts} from '../lib/root.js';
  /** marks: [{line, to}] line ranges to highlight, from textWarnings. */
  let {value, block = false, marks = [], ...rest} = $props();
  const parts = $derived(visibleParts(value));
  // Cut the text at the marked ranges, so that each range can be highlighted.
  const runs = $derived.by(() => {
    if (!marks.length) return [{marked: false, parts}];
    const lines = String(value ?? '').split(/(?<=\n)/);
    const out = [];
    lines.forEach((line, i) => {
      const marked = marks.some(m => i + 1 >= m.line && i + 1 <= m.to);
      if (out.at(-1)?.marked === marked) out.at(-1).text += line; else out.push({marked, text: line});
    });
    return out.map(r => ({marked: r.marked, parts: visibleParts(r.text)}));
  });
</script>

{#snippet chars(list)}{#each list as p, i (i)}{#if p.hidden}<mark class="root-hidden" data-hidden-char>{p.text}</mark>{:else}{p.text}{/if}{/each}{/snippet}
{#snippet body()}{#each runs as r, i (i)}{#if r.marked}<span class="root-marked" data-marked>{@render chars(r.parts)}</span>{:else}{@render chars(r.parts)}{/if}{/each}{/snippet}

{#if block}<pre class="root-text" dir="ltr" {...rest}>{@render body()}</pre>{:else}<span class="root-text wrap-any pre-wrap" dir="ltr" {...rest}>{@render body()}</span>{/if}

<style>
  .root-text { unicode-bidi: isolate; }
  pre.root-text { white-space: pre-wrap; overflow-wrap: anywhere; max-height: 24rem; overflow: auto; margin: 0; }
  .root-marked { background: var(--warn-bg); }
  .root-hidden { background: var(--warn-bg); color: var(--warn); font-weight: 600; }
</style>
