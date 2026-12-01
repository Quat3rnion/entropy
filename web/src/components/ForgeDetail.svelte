<script>
  // One GitLab issue or merge request: its description and comments (GET /api/forge/comments), all untrusted remote text shown as sanitised Markdown.
  import Markdown from './Markdown.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {api} from '../lib/api.js';
  import {relTime, clock} from '../lib/format.js';
  import {ref, kindLabel, stateLabel, stateTone, pipelineTone, pipelineLabel, mergeLabel, forgeQuery, page, safeUrl, UNTRUSTED_NOTE} from '../lib/forge.js';
  let {item, kind, project, gitlab, onclose} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let comments = $state(null), err = $state(''), next = $state(null), loading = $state(false), forKey = '';
  const url = $derived(safeUrl(item?.web_url));
  async function load(append = false) {
    const key = `${kind}|${item.iid}`; loading = true; if (!append) { comments = null; err = ''; next = null; }
    try { const r = page(await api('/forge/comments' + forgeQuery({project, gitlab_project: gitlab, kind, iid: item.iid, page: append ? next : undefined}))); if (forKey !== key) return; comments = append ? [...(comments ?? []), ...r.items] : r.items; next = r.next; }
    catch (e) { if (forKey === key) err = e.message; } finally { if (forKey === key) loading = false; }
  }
  $effect(() => { const key = item ? `${kind}|${item.iid}` : ''; if (key && key !== forKey) { forKey = key; load(); } });
</script>

<section class="panel" aria-labelledby="fd-h-{uid}" data-forge-detail={item.iid}>
  <header><h2 id="fd-h-{uid}"><span class="fr-ref">{ref(kind, item.iid)}</span> <span class="fr-title">{item.title}</span></h2><button class="btn small ghost" onclick={onclose} aria-label="Close the {kindLabel(kind)}">Close</button></header>
  <div class="body">
    <p class="hint xs" data-untrusted>{UNTRUSTED_NOTE}</p>
    <div class="badges"><span class="badge" data-tone={stateTone(item)}><span class="shape" aria-hidden="true"></span>{stateLabel(item)}</span>
      {#if item.draft}<span class="badge" data-tone="warn" data-draft><span class="shape" aria-hidden="true"></span>draft</span>{/if}
      {#if item.has_conflicts}<span class="badge" data-tone="bad" data-conflicts><span class="shape" aria-hidden="true"></span>conflicts</span>{/if}
      {#if kind === 'merge_request'}<span class="badge" data-tone={pipelineTone(item.pipeline_status)} data-pipeline><span class="shape" aria-hidden="true"></span>{pipelineLabel(item.pipeline_status)}</span>{/if}
      {#each item.labels ?? [] as l (l)}<span class="badge plain">{l}</span>{/each}</div>
    <dl class="kv small-kv">
      <dt>Author</dt><dd>{item.author || 'unknown'}</dd>
      {#if item.assignees?.length}<dt>Assignees</dt><dd>{item.assignees.join(', ')}</dd>{/if}
      {#if item.milestone}<dt>Milestone</dt><dd>{item.milestone}</dd>{/if}
      {#if kind === 'merge_request'}<dt>Branches</dt><dd class="fr-branch" data-branches>{item.source_branch} &rarr; {item.target_branch}</dd>{#if item.merge_status}<dt>Merge status</dt><dd>{mergeLabel(item.merge_status)}</dd>{/if}{/if}
      <dt>Updated</dt><dd>{#if item.updated_at}<time datetime={item.updated_at} title={clock(item.updated_at)}>{relTime(item.updated_at, ui.now)}</time>{:else}unknown{/if}</dd>
      {#if url}<dt>In GitLab</dt><dd><a href={url} target="_blank" rel="noopener noreferrer" data-web-url>Open {ref(kind, item.iid)} in GitLab</a></dd>{/if}
    </dl>
    <h3>Description</h3>
    {#if item.description?.trim()}<div data-description><Markdown text={item.description} label="Description of {ref(kind, item.iid)}" toggle compact /></div>{:else}<p class="hint">No description.</p>{/if}
    <h3>Comments {#if comments}<span class="count" data-comment-count>{comments.length}</span>{/if}</h3>
    {#if err}<p class="note bad" role="alert" data-comments-error>Comments could not be read: {err}</p>
    {:else if comments === null}<p class="hint">Loading comments...</p>
    {:else if !comments.length}<p class="hint" data-no-comments>No comments. System notes are left out.</p>
    {:else}
      <ol class="comments" aria-label="Comments, oldest first">
        {#each comments as c (c.id)}
          <li class="comment" data-comment={c.id}><header><b>{c.author || 'unknown'}</b><time class="faint xs" datetime={c.created_at} title={clock(c.created_at)}>{relTime(c.created_at, ui.now)}</time></header><Markdown text={c.body} label="Comment by {c.author}" compact /></li>
        {/each}
      </ol>
      {#if next}<div><button class="btn small" disabled={loading} onclick={() => load(true)} data-more-comments>Load more comments</button></div>{/if}
    {/if}
  </div>
</section>
