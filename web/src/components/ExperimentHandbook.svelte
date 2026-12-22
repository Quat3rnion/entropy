<script>
  import {redactText} from '../lib/format.js';
  let {request, snapshot} = $props();
  let query = $state(''), result = $state.raw(null), busy = $state(false), error = $state('');
  async function search(event) {
    event.preventDefault();
    if (!query.trim() || busy) return;
    busy = true; result = null; error = '';
    try { result = await request('handbook',{query,target:'gfx1151',snapshot}); }
    catch (e) { error = e.message; }
    finally { busy = false; }
  }
</script>

<section class="panel" id="handbook">
  <header><h3>Offline handbook · gfx1151</h3></header>
  <div class="body">
    <p class="hint">{snapshot ? `Run snapshot: ${snapshot}` : 'Search the active project snapshot.'}</p>
    <form class="form" onsubmit={search}>
      <label class="field"><span>Handbook search</span><input type="search" bind:value={query} disabled={busy} /></label>
      <div><button class="btn small" disabled={busy || !query.trim()}>{busy ? 'Searching…' : 'Search handbook'}</button></div>
    </form>
    {#if error}<p class="note bad" role="alert">{error}</p>{/if}
    {#if result}
      <p class="hint" role="status">{result.hits.length} results · Snapshot {result.snapshot}</p>
      {#each result.hits as hit}
        <article class="stack tight">
          <h4>{hit.title}</h4><p class="hint">{hit.kind} · {hit.source} · {hit.revision}</p>
          <p class="pre-wrap">{redactText(hit.body)}</p>
        </article>
      {/each}
    {/if}
  </div>
</section>
