<script>
  import {redactText, relTime, clock} from '../lib/format.js';
  let {map, now = Date.now(), compact = false} = $props();
  let expanded = $state(false);
  const lines = $derived(map.text?.trimEnd().split('\n') ?? []);
  const cut = $derived(compact && !expanded && lines.length > 20);
  const value = n => n ?? 'unknown';
</script>

{#if map.status === 'available'}
  <div class="stack tight" data-repo-map>
    <dl class="kv small-kv">
      <dt>Revision</dt><dd><code class="wrap-any" data-map-revision>{redactText(map.revision)}</code></dd>
      <dt>Size</dt><dd class="wrap-any" data-map-size>{value(map.tokens)} / {value(map.budget)} estimated tokens · {value(map.shown)} of {value(map.indexed)} files · {value(map.definitions)} definitions shown</dd>
      <dt>Indexed</dt><dd data-map-age>{#if map.builtAt}<time datetime={map.builtAt} title={clock(map.builtAt)}>{relTime(map.builtAt, now)}</time>{:else}unknown{/if}</dd>
    </dl>
    {#if map.semanticNote}<p class="note info slim" role="status">{map.semanticNote}</p>{/if}
    {#if map.partial}<p class="note warn slim" role="status">The index reached a scan limit. This map shows part of the checkout.</p>{/if}
    {#if map.text}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre tabindex="0" aria-label="Repository map contents">{redactText(cut ? lines.slice(0, 20).join('\n') : map.text)}</pre>
      {#if cut}<button type="button" class="link xs tc-more" onclick={() => (expanded = true)}>Show all {lines.length} lines</button>{/if}
    {:else}<p class="hint" role="status">{map.indexed === 0 ? 'No indexable repository files.' : 'No repository map entries fit the token budget.'}</p>{/if}
  </div>
{:else}
  <p class="note warn slim" role="status" data-map-unavailable>{redactText(map.reason)}</p>
{/if}
