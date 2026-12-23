<script>
  // The exact text of a skill that nobody approved yet: the whole SKILL.md with its front matter, unredacted, so the reader sees all of what a
  // model will get. The API already sent this text to this browser. Characters that a screen does not show become visible marks. The rendered
  // view leaves out some text (link definitions, for example), so it is the second choice.
  import Markdown from './Markdown.svelte';
  import {splitFrontMatter, sourceParts} from '../lib/catalog.js';
  let {text = '', name = 'this skill'} = $props();
  let view = $state('source');
  const parts = $derived(sourceParts(text));
  const hidden = $derived(parts.reduce((n, p) => n + (p.count ?? 0), 0));
  const lines = $derived(String(text ?? '').split(/\r\n|\r|\n/).length);
  const doc = $derived(splitFrontMatter(text));
</script>

{#snippet exact(list)}{#each list as p, i (i)}{#if p.marks}<span class="mark" data-hidden-mark>{p.marks}</span>{:else}{p.text}{/if}{/each}{/snippet}

<div class="source" data-skill-source={view}>
  <div class="between">
    <div class="seg small" role="group" aria-label="View of {name}">
      <button type="button" aria-pressed={view === 'source'} onclick={() => (view = 'source')}>Source</button>
      <button type="button" aria-pressed={view === 'rendered'} onclick={() => (view = 'rendered')}>Rendered</button>
    </div>
    <span class="faint xs">{lines} {lines === 1 ? 'line' : 'lines'}</span>
  </div>
  {#if hidden}<p class="note warn slim" role="status" data-hidden-count>This text has {hidden} hidden or direction-changing {hidden === 1 ? 'character' : 'characters'}. The source shows each one as a mark, for example <span class="mark">U+200B</span>.</p>{/if}
  {#if view === 'source'}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex (keyboard scrolling) -->
    <pre class="md-plain" tabindex="0" aria-label="Source of {name}" data-source-text>{@render exact(parts)}</pre>
  {:else}
    <p class="hint xs" data-rendered-note>The rendered view can leave out text, for example link definitions. Read the source before you approve.</p>
    {#if doc.front}<pre class="front" aria-label="Front matter of {name}" data-front>{@render exact(sourceParts(doc.front))}</pre>{/if}
    <Markdown text={doc.body} redact={false} label="Instructions of {name}" />
  {/if}
</div>

<style>
  .source { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--gap-in); }
  .source p, .source pre { margin: 0; }
  .mark { padding: 0 var(--s-1); border: 1px solid var(--warn-line); border-radius: var(--r-sm); background: var(--warn-bg); color: var(--text); font-family: var(--font-mono); }
</style>
