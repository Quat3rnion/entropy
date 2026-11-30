<script>
  // Renders agent-written Markdown safely (see lib/markdown.js). Secrets are redacted first. If rendering fails, or Source is chosen,
  // the original text is shown as plain text, so nothing is lost.
  import {renderMarkdown} from '../lib/markdown.js';
  import {redactText} from '../lib/format.js';
  let {text = '', redact = true, toggle = false, source = undefined, compact = false, label = 'Text', start = 'rendered'} = $props();
  let view = $state(start);
  const shown = $derived(redact ? redactText(text) : String(text ?? ''));
  const showSource = $derived(source ?? view === 'source');
  const r = $derived(showSource ? null : renderMarkdown(shown));
  const uid = Math.random().toString(36).slice(2, 7);
</script>

<div class="md-wrap" class:compact>
  {#if toggle}
    <div class="seg small" role="group" aria-label="{label} view">
      <button type="button" aria-pressed={!showSource} onclick={() => (view = 'rendered')}>Rendered</button>
      <button type="button" aria-pressed={showSource} onclick={() => (view = 'source')}>Source</button>
    </div>
  {/if}
  {#if showSource}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="md-plain" tabindex="0" aria-label="{label}, Markdown source">{shown}</pre>
  {:else if r.ok}
    <!-- The HTML comes from lib/markdown.js: raw HTML is escaped, links are checked and DOMPurify cleans it. -->
    <div class="md" data-rendered="true">{@html r.html}</div>
  {:else}
    <p class="note warn" role="status" id="mdw-{uid}">Could not render this as Markdown ({r.error}). The original text is shown as plain text.</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="md-plain" tabindex="0" aria-label="{label}, plain text" aria-describedby="mdw-{uid}">{shown}</pre>
  {/if}
</div>
