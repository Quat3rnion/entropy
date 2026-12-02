<script>
  // A unified diff, one figure per file. Every line is text in a <pre>; the line kind (add, del, hunk, meta, ctx) only picks a colour.
  import {splitPatch} from '../lib/git.js';
  import {reviewFiles, reviewLocation} from '../lib/review.js';
  let {patch = '', truncated = false, onhistory, reviewThread, onanchor, threadsFor} = $props();
  const files = $derived(reviewThread ? reviewFiles(patch) : splitPatch(patch));
  const id = p => 'gd-' + String(p).replace(/[^A-Za-z0-9_-]/g, '_');
</script>

{#if truncated}<p class="note warn" role="status" data-diff-truncated>The patch is longer than 256 KB, so the controller cut it. What follows is not the whole change.</p>{/if}
{#if !files.length}<p class="hint" data-diff-empty>No textual changes. A merge without conflicts, a mode change or a binary file shows no patch lines.</p>
{:else}
  {#each files as f, i (i)}
    <figure class="diff" id={id(f.path)} data-diff-file={f.path}>
      <figcaption><b class="wrap-any">{f.path || 'patch'}</b>{#if onhistory && f.path}<button class="link xs" onclick={() => onhistory(f.path)}>File history</button>{/if}</figcaption>
      {#if reviewThread}
        <div class="review-diff" aria-label="Changes to {f.path || 'the candidate'}">
          {#each f.lines as l, n (n)}
            <div class="review-line dl" data-k={l.k}>
              {#if l.anchor && onanchor}<button type="button" class="link line-number" aria-label="Comment on {reviewLocation(l.anchor)}" onclick={() => onanchor(l.anchor)}>{l.anchor.line}</button>
              {:else}<span class="line-number">{l.anchor?.line ?? ''}</span>{/if}
              <code>{l.t}</code>
            </div>
            {#if l.anchor}{@render reviewThread(l.anchor, threadsFor?.(l.anchor) ?? [])}{/if}
          {/each}
        </div>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <pre class="udiff" tabindex="0" aria-label="Changes to {f.path || 'the commit'}">{#each f.lines as l, n (n)}<span class="dl" data-k={l.k}>{l.t}
</span>{/each}</pre>
      {/if}
    </figure>
  {/each}
{/if}

<style>
  .review-diff {min-width: 0; padding-block: var(--s-1);}
  .review-line {display: grid; grid-template-columns: var(--ctl-sm) minmax(0, 1fr); align-items: baseline; min-width: 0;}
  .review-line code {white-space: pre-wrap; overflow-wrap: anywhere; font-size: var(--fs-xs); background: transparent; padding: 0;}
  .review-line[data-k="add"] {background: var(--diff-add-bg);}
  .review-line[data-k="del"] {background: var(--diff-del-bg);}
  .review-line[data-k="hunk"] {background: var(--info-bg); color: var(--info);}
  .review-line[data-k="meta"] {color: var(--muted);}
  .line-number {text-align: center; font-size: var(--fs-xs); min-height: var(--ctl-sm);}
  span.line-number {color: var(--muted);}
</style>
