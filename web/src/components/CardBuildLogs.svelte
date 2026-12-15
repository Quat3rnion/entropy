<script>
  import Combo from './Combo.svelte';
  import {api, enc} from '../lib/api.js';
  import {redactText} from '../lib/format.js';

  let {cardId} = $props();
  const path = $derived(`/cards/${enc(cardId)}/build-logs`);
  let logs = $state.raw(null), error = $state(''), selected = $state('0');
  const log = $derived(logs?.[Number(selected)]);
  let full = $state(null), loading = $state(false), fullError = $state('');

  async function load() {
    error = '';
    try {
      const rows = await api(path);
      if (!Array.isArray(rows) || rows.some(row => !row?.attempt_id || !row.phase || !row.status
        || typeof row.preview !== 'string' || typeof row.truncated !== 'boolean' || !Number.isFinite(row.bytes))) {
        throw new Error('Invalid build log list.');
      }
      logs = rows;
    } catch (e) { error = e.message; }
  }
  $effect(() => { load(); });

  function select(value) {
    selected = value;
    full = null;
    fullError = '';
  }

  async function toggle() {
    if (full !== null) { full = null; return; }
    loading = true;
    fullError = '';
    try {
      const result = await api(`${path}?attempt=${enc(log.attempt_id)}&phase=${enc(log.phase)}`);
      if (typeof result?.output !== 'string') throw new Error('Invalid build output.');
      full = result.output;
    } catch (e) { fullError = e.message; }
    finally { loading = false; }
  }
</script>

<section class="stack tight" aria-label="Build logs">
  <h3>Build logs</h3>
  {#if error}
    <p class="hint err" role="alert">Build logs unavailable: {redactText(error)}</p>
    <div><button class="btn small" type="button" onclick={load}>Retry</button></div>
  {:else if !logs}
    <p class="hint" role="status">Loading build logs...</p>
  {:else if !logs.length}
    <p class="hint">No build logs recorded.</p>
  {:else}
    {#if logs.length > 1}
      <Combo label="Attempt and phase" value={selected} onchange={select} disabled={loading}
        options={logs.map((row, i) => ({value: String(i), label: `${row.phase} · ${row.attempt_id}`}))} />
    {:else}
      <code class="wrap-any">{log.phase} · {log.attempt_id}</code>
    {/if}
    <div class="cluster">
      <code class="state {log.status}">{log.status}</code>
      <span class="muted small">{log.bytes.toLocaleString()} bytes{log.truncated && full === null ? ' · Preview truncated' : ''}</span>
      {#if log.truncated}
        <button class="btn small" type="button" disabled={loading} aria-expanded={full !== null} onclick={toggle}>
          {loading ? 'Loading output...' : full !== null ? 'Collapse output' : 'Show full output'}
        </button>
      {/if}
    </div>
    {#if fullError}<p class="hint err" role="alert">Full output unavailable: {redactText(fullError)}</p>{/if}
    {#if full ?? log.preview}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (Scroll long output with the keyboard.) -->
      <pre tabindex="0" aria-label="Build output">{redactText(full ?? log.preview)}</pre>
    {:else}
      <p class="hint">No output recorded.</p>
    {/if}
  {/if}
</section>
