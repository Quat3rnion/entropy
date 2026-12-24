<script>
  import {onMount} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  // Edit the configuration of one skill or MCP server record (PUT /api/extensions/:id/config {config}). It changes the configuration only: trust, the trust note and the
  // enabled state stay as they are, and the result says so. A configuration that holds a secret-shaped value is never put in the box.
  import EditConflict from './EditConflict.svelte';
  import {conflictError, conflictRows} from '../lib/editConflict.js';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, put, enc, outcomeUnknown} from '../lib/api.js';
  import {redactDeep} from '../lib/format.js';
  import {configDraft, configParse, configProblem, sameJson} from '../lib/settings.js';
  let {rec, onsaved} = $props();
  // After a save without an answer: what the controller has now ('same' as the box, 'other', or 'unread').
  let found = $state('');
  const d0Config = () => $state.snapshot(rec.config);
  const d0 = () => configDraft(rec.config, redactDeep(rec.config));
  let text = $state(d0().text), hidden = $state(d0().hidden), err = $state(''), done = $state(null);
  // The configuration that the text started from. The save replaces all of it, so a newer one is shown first.
  let base = $state.raw(d0Config()), conflict = $state.raw(null);
  const uid = Math.random().toString(36).slice(2, 7);
  const parsed = $derived(configParse(text));
  const hint = $derived(parsed.error ?? configProblem(rec.kind, parsed.value));
  const dirty = $derived(!parsed.error && !sameJson(parsed.value, base));
  const newerRows = config => conflictRows([{field: 'config', value: redactDeep(config), kept: true}], {config: 'Configuration'});
  const useNewer = () => { if (globalThis.confirm(`Discard unsaved changes to configuration of ${rec.name}?`)) reset(); };
  const reset = () => { base = d0Config(); conflict = null; const d = d0(); text = d.text; hidden = d.hidden; err = found = ''; };
  onMount(() => registerDraft({scope: 'view', get label() { return `configuration of ${rec.name}`; }, dirty: () => !!text.trim() && (dirty || !!parsed.error), discard: reset}));
  async function save() {
    if (parsed.error || ui.busy) return; err = found = ''; done = conflict = null; const before = {trusted: rec.trusted, status: rec.status, note: rec.note ?? ''};
    const ok = await submit(async () => {
      const now = (await api(rec.kind === 'mcp' ? '/mcp' : '/skills')).find(x => x.id === rec.id);
      if (!now) throw new Error('This record was removed after you opened it. Your text is not saved.');
      if (!sameJson(now.config, base) && !sameJson(now.config, parsed.value)) {
        base = now.config; conflict = newerRows(now.config); await onsaved?.(now);
        throw conflictError('The configuration changed after you opened it. Your text is not saved; the newer version is shown.');
      }
      const r = await put(`/extensions/${enc(rec.id)}/config`, {config: parsed.value}); base = r.config; done = {same: before.trusted === r.trusted && before.status === r.status && before.note === (r.note ?? '')}; await onsaved?.(r); return r; }, r => `Configuration of ${r.name} saved. Trust and enabled state were not changed.`, rec.name);
    if (ok) { hidden = false; return; }
    err = ui.failure;
    if (outcomeUnknown(err)) await readAgain($state.snapshot(parsed.value));
  }
  // Only a successful read reaches the list: a failed one would remove this editor and its text.
  async function readAgain(sent) {
    try {
      const now = (await api(rec.kind === 'mcp' ? '/mcp' : '/skills')).find(x => x.id === rec.id);
      if (now) await onsaved?.(now);
      if (now && sameJson(sent, now.config)) hidden = false;
      if (now && !sameJson(now.config, base) && !sameJson(sent, now.config)) { conflict = newerRows(now.config); err = ''; }
      if (now) base = now.config;
      found = !now ? 'unread' : sameJson(sent, now.config) ? 'same' : 'other';
    } catch { found = 'unread'; }
  }
</script>

<form class="form cfg-edit" aria-label="Edit configuration of {rec.name}" onsubmit={e => { e.preventDefault(); save(); }} data-config-form>
  <p class="hint xs" data-config-intro><b>Saving changes the configuration only.</b> It does not approve, trust, enable or disable this {rec.kind === 'mcp' ? 'server' : 'skill'}, and it does not change the trust note.</p>
  <label class="field"><span>Configuration (JSON object)</span><textarea rows="7" bind:value={text} spellcheck="false" autocomplete="off" aria-invalid={text && hint ? 'true' : undefined} aria-describedby="cfh-{uid}" data-config-text></textarea></label>
  {#if hidden}<p class="note warn" role="status" data-config-hidden>This configuration holds a value that looks like a secret, so it is not shown and the box starts empty. Saving replaces the whole configuration with what you write. Secrets belong on the controller host, not in a record.</p>{/if}
  <p class="hint xs" id="cfh-{uid}" data-config-hint class:bad-t={text && hint}>{text ? (hint || (dirty ? (outcomeUnknown(err) ? 'Valid.' : 'Valid. Not saved yet.') : 'No change from the saved configuration.')) : (rec.kind === 'mcp' ? 'MCP server: {"command": "program", "args": ["..."]} or {"url": "https://..."}.' : 'Skill: {"instructions": "..."}.')}</p>
  {#if conflict}{#key conflict}<EditConflict what="configuration" save="Save configuration" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
  <div class="cluster"><button class="btn primary small" disabled={ui.busy || !!parsed.error || !dirty}>Save configuration</button><button type="button" class="btn small" disabled={ui.busy || (!dirty && !parsed.error && !hidden)} onclick={reset}>Discard changes</button></div>
  {#if hint && text && dirty}<p class="hint xs" data-config-warn>The controller decides: {hint}</p>{/if}
  {#if done}<p class="note {done.same ? 'ok' : 'warn'}" role="status" data-config-saved>{done.same ? 'Configuration saved. Trust, the trust note and enabled state are unchanged.' : 'Configuration saved, but the controller also reports a different trust or enabled state than before. Check the badges above.'}</p>{/if}
  {#if outcomeUnknown(err) && found === 'same'}<p class="note warn" role="status" data-config-found>The answer did not arrive, but the configuration was read again: it is the text in the box now.</p>
  {:else if outcomeUnknown(err)}<p class="note warn" role="alert" data-config-error><b>Result not known.</b> {err} {#if found === 'other'}The configuration was read again: it is not the text in the box yet. Your text is still in the box.{:else if found}The configuration could not be read again. Your text is still in the box.{/if}</p>
  {:else if err}<p class="note bad" role="alert" data-config-error>The configuration was not saved: {err}</p>{/if}
</form>
