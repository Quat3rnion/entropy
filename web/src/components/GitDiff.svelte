<script>
  // A unified diff, one figure per file. Every line is text in a <pre>; the line kind (add, del, hunk, meta, ctx) only picks a colour.
  import {splitPatch} from '../lib/git.js';
  let {patch = '', truncated = false, onhistory} = $props();
  const files = $derived(splitPatch(patch));
  const id = p => 'gd-' + String(p).replace(/[^A-Za-z0-9_-]/g, '_');
</script>

{#if truncated}<p class="note warn" role="status" data-diff-truncated>The patch is longer than 256 KB, so the controller cut it. What follows is not the whole change.</p>{/if}
{#if !files.length}<p class="hint" data-diff-empty>No textual changes. A merge without conflicts, a mode change or a binary file shows no patch lines.</p>
{:else}
  {#each files as f, i (i)}
    <figure class="diff" id={id(f.path)} data-diff-file={f.path}>
      <figcaption><b class="wrap-any">{f.path || 'patch'}</b>{#if onhistory && f.path}<button class="link xs" onclick={() => onhistory(f.path)}>File history</button>{/if}</figcaption>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre class="udiff" tabindex="0" aria-label="Changes to {f.path || 'the commit'}">{#each f.lines as l, n (n)}<span class="dl" data-k={l.k}>{l.t}
</span>{/each}</pre>
    </figure>
  {/each}
{/if}
