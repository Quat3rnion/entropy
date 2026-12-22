<script>
  import {onMount} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  // Edit the configuration of one skill or MCP server record (PUT /api/extensions/:id/config {config}). It changes the configuration only: trust, the trust note and the
  // enabled state stay as they are, and the result says so. A configuration that holds a secret-shaped value is never put in the box.
  import {ui, submit} from '../lib/store.svelte.js';
  import {put, enc} from '../lib/api.js';
  import {redactDeep} from '../lib/format.js';
  import {configDraft, configParse, configProblem, sameJson} from '../lib/settings.js';
  let {rec, onsaved} = $props();
  const d0 = () => configDraft(rec.config, redactDeep(rec.config));
  let text = $state(d0().text), hidden = $state(d0().hidden), err = $state(''), done = $state(null);
  const uid = Math.random().toString(36).slice(2, 7);
  const parsed = $derived(configParse(text));
  const hint = $derived(parsed.error ?? configProblem(rec.kind, parsed.value));
  const dirty = $derived(!parsed.error && !sameJson(parsed.value, rec.config));
  const reset = () => { const d = d0(); text = d.text; hidden = d.hidden; err = ''; };
  onMount(() => registerDraft({scope: 'view', get label() { return `configuration of ${rec.name}`; }, dirty: () => !!text.trim() && (dirty || !!parsed.error), discard: reset}));
  async function save() {
    if (parsed.error || ui.busy) return; err = ''; done = null; const before = {trusted: rec.trusted, status: rec.status, note: rec.note ?? ''};
    const ok = await submit(async () => { const r = await put(`/extensions/${enc(rec.id)}/config`, {config: parsed.value}); done = {same: before.trusted === r.trusted && before.status === r.status && before.note === (r.note ?? '')}; await onsaved?.(r); return r; }, r => `Configuration of ${r.name} saved. Trust and enabled state were not changed.`, rec.name);
    if (!ok) err = ui.failure; else hidden = false;
  }
</script>

<form class="form cfg-edit" aria-label="Edit configuration of {rec.name}" onsubmit={e => { e.preventDefault(); save(); }} data-config-form>
  <p class="hint xs" data-config-intro><b>Saving changes the configuration only.</b> It does not approve, trust, enable or disable this {rec.kind === 'mcp' ? 'server' : 'skill'}, and it does not change the trust note.</p>
  <label class="field"><span>Configuration (JSON object)</span><textarea rows="7" bind:value={text} spellcheck="false" autocomplete="off" aria-invalid={text && hint ? 'true' : undefined} aria-describedby="cfh-{uid}" data-config-text></textarea></label>
  {#if hidden}<p class="note warn" role="status" data-config-hidden>This configuration holds a value that looks like a secret, so it is not shown and the box starts empty. Saving replaces the whole configuration with what you write. Secrets belong on the controller host, not in a record.</p>{/if}
  <p class="hint xs" id="cfh-{uid}" data-config-hint class:bad-t={text && hint}>{text ? (hint || (dirty ? 'Valid. Not saved yet.' : 'No change from the saved configuration.')) : (rec.kind === 'mcp' ? 'MCP server: {"command": "program", "args": ["..."]} or {"url": "https://..."}.' : 'Skill: {"instructions": "..."}.')}</p>
  <div class="cluster"><button class="btn primary small" disabled={ui.busy || !!parsed.error || !dirty}>Save configuration</button><button type="button" class="btn small" disabled={ui.busy || (!dirty && !parsed.error && !hidden)} onclick={reset}>Discard changes</button></div>
  {#if hint && text && dirty}<p class="hint xs" data-config-warn>The controller decides: {hint}</p>{/if}
  {#if done}<p class="note {done.same ? 'ok' : 'warn'}" role="status" data-config-saved>{done.same ? 'Configuration saved. Trust, the trust note and enabled state are unchanged.' : 'Configuration saved, but the controller also reports a different trust or enabled state than before. Check the badges above.'}</p>{/if}
  {#if err}<p class="note bad" role="alert" data-config-error>The configuration was not saved: {err}</p>{/if}
</form>
