<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  // Configuration of one plugin (PUT /api/plugins/:id/config {config}). A plugin that declares manifest.settings gets a typed form: a select for `select`,
  // a masked field for `secret`, with the label, description and default from the manifest. The raw JSON stays as an advanced fallback. The controller
  // validates every save and answers a schema error with diagnostics ({key, code}); they show next to the field they name. A stored secret comes back as
  // "[configured]" and is never shown: an empty secret field keeps it.
  import {onMount, untrack} from 'svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, put, enc} from '../lib/api.js';
  import {configParse, settingsFields, settingsDraft, settingsPayload, settingsProblems, settingsDiagnostics, storedConfig, sendsSecret, SECRET_MASK} from '../lib/catalog.js';
  let {plugin, adminNeed = '', onsaved} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  const fields = $derived(settingsFields(plugin));
  const id = $derived(plugin.manifest.id);
  const start = () => settingsDraft(settingsFields(plugin), plugin.config);
  // The draft starts once from the stored values; a save resets it from the controller's answer.
  let mode = $state(untrack(() => (settingsFields(plugin).length ? 'form' : 'json')));
  let draft = $state(untrack(start)), json = $state(untrack(() => JSON.stringify(plugin.config ?? {}, null, 2)));
  let server = $state({fields: {}, other: []}), err = $state(''), saved = $state(''), conflict = $state.raw(null);
  const problems = $derived(settingsProblems(fields, draft.values, draft.configured));
  const parsed = $derived(configParse(json));
  const shown = key => server.fields[key] || problems[key] || '';
  const blocked = $derived(ui.busy || !!adminNeed || (mode === 'form' ? Object.keys(problems).length > 0 : !!parsed.error));
  // What the form showed before an edit. A change between Settings and JSON alone is not an edit.
  let clean = {}; const mark = config => { clean = {form: JSON.stringify(draft), json, formConfig: config, jsonConfig: config}; }; mark(untrack(() => plugin.config));
  onMount(() => registerDraft({scope: 'view', get label() { return `configuration of ${plugin.manifest.name}`; }, dirty: () => !adminNeed && (mode === 'form' ? JSON.stringify(draft) !== clean.form : json !== clean.json), discard: () => reset(plugin.config)}));

  function reset(config) { conflict = null; draft = settingsDraft(fields, config); json = JSON.stringify(config ?? {}, null, 2); mark(config); }
  // The save sends the whole configuration without a version, so it is compared with the stored one first. A stored secret has no value here.
  const asText = values => Object.fromEntries(Object.entries(values).map(([key, v]) => [key, typeof v === 'string' || v == null || typeof v === 'number' ? String(v ?? '').trim() : v]));
  async function putConfig(config) {
    const typed = mode === 'form', start = typed ? JSON.parse(clean.form).values : {json: configParse(clean.json).value}, mine = typed ? $state.snapshot(draft.values) : {json: config}, plugins = id;
    const after = storedConfig(fields, typed ? clean.formConfig : clean.jsonConfig, config);
    try {
      const done = await saveOver({what: 'configuration', form: mine, original: start, normal: asText, sent: typed ? settingsDraft(fields, after).values : {json: after}, unsure: sendsSecret(fields, config), write: () => put(`/plugins/${enc(plugins)}/config`, {config}), read: async () => {
        const row = (await api('/plugins')).find(p => p.manifest.id === plugins); if (!row) return null;
        const now = settingsDraft(fields, row.config);
        return {form: typed ? now.values : {json: row.config ?? {}}, row, now};
      }});
      return done.result ?? done.stored.row;
    } catch (e) {
      if (e.newer) {
        const {row, form, changes} = e.newer;
        reset(row.config);
        if (typed) draft.values = form; else json = JSON.stringify(form.json, null, 2);
        conflict = conflictRows(changes, {json: 'Configuration', ...Object.fromEntries(fields.map(f => [f.key, f.label]))}, c => (fields.find(f => f.key === c.field)?.kind === 'secret' ? 'changed (not shown)' : undefined));
      }
      throw e;
    }
  }
  const useNewer = () => { const {form, json: text} = clean; if (allowDiscard({label: `configuration of ${plugin.manifest.name}`, dirty: () => true, discard: () => {}})) { draft = JSON.parse(form); json = text; conflict = null; } };
  async function save() {
    if (blocked) return;
    const config = mode === 'form' ? settingsPayload(fields, draft.values, draft.configured) : parsed.value;
    server = {fields: {}, other: []}; err = ''; saved = '';
    let failure = null;
    const ok = await submit(async () => {
      try { const r = await putConfig(config); reset(r?.config ?? config); await onsaved?.(); return r; }
      catch (e) { failure = e; throw e; }
    }, `Configuration of ${plugin.manifest.name} saved.`, plugin.manifest.name);
    if (ok) { saved = 'Saved. The controller accepted the configuration.'; return; }
    const d = settingsDiagnostics(fields, failure);
    if (Object.keys(d.fields).length || d.other.length) { server = d; if (mode === 'json' && Object.keys(d.fields).length) server.other = [...d.other, ...Object.entries(d.fields).map(([k, m]) => `${fields.find(f => f.key === k)?.label ?? k}: ${m}`)]; }
    else err = failure?.conflict ? '' : failure?.detail?.error || ui.failure;
  }
  const setMode = m => { mode = m; server = {fields: {}, other: []}; err = ''; saved = ''; if (m === 'json') { json = JSON.stringify({...(plugin.config ?? {})}, null, 2); clean.json = json; clean.jsonConfig = plugin.config; } };
</script>

<div class="stack tight" data-plugin-settings={id}>
  {#if fields.length}
    <div class="seg mode" role="group" aria-label="Configuration editor"><button type="button" aria-pressed={mode === 'form'} onclick={() => setMode('form')} data-settings-mode="form">Settings</button><button type="button" aria-pressed={mode === 'json'} onclick={() => setMode('json')} data-settings-mode="json">JSON (advanced)</button></div>
  {/if}
  <form class="form" aria-label="Configuration of {plugin.manifest.name}" onsubmit={e => { e.preventDefault(); save(); }}>
    {#if mode === 'form'}
      <p class="hint xs">The plugin declares these settings. The controller checks each value when you save.</p>
      {#each fields as f (f.key)}
        {@const msg = shown(f.key)}{@const fid = `ps-${uid}-${f.key}`}
        <div class="setting" data-setting={f.key} data-kind={f.kind}>
          {#if f.kind === 'boolean'}
            <label class="check"><input type="checkbox" bind:checked={draft.values[f.key]} aria-describedby="{fid}-d {fid}-e"> {f.label}</label>
          {:else}
            <label class="field"><span>{f.label}{#if f.required}{' '}<span class="faint xs">(required)</span>{/if}</span>
            {#if f.kind === 'select'}
              <select bind:value={draft.values[f.key]} aria-invalid={msg ? 'true' : undefined} aria-describedby="{fid}-d {fid}-e">
                <option value="">{f.required ? 'Choose a value' : 'Not set'}</option>
                {#each f.choices ?? [] as c (c)}<option value={c}>{c}</option>{/each}
              </select>
            {:else if f.kind === 'secret'}
              <input type="password" bind:value={draft.values[f.key]} autocomplete="new-password" spellcheck="false" placeholder={draft.configured[f.key] ? 'Stored. Leave empty to keep it.' : 'Not set'} aria-invalid={msg ? 'true' : undefined} aria-describedby="{fid}-d {fid}-e">
            {:else}
              <input type={f.kind === 'number' ? 'number' : 'text'} step={f.kind === 'number' ? 'any' : undefined} bind:value={draft.values[f.key]} autocomplete="off" spellcheck="false" aria-invalid={msg ? 'true' : undefined} aria-describedby="{fid}-d {fid}-e">
            {/if}</label>
          {/if}
          <p class="hint xs" id="{fid}-d">{[f.description, f.kind === 'secret' ? (draft.configured[f.key] ? 'A value is stored. It is not shown.' : 'No value is stored.') : f.default != null && f.default !== '' ? `Default: ${String(f.default)}.` : ''].filter(Boolean).join(' ')}</p>
          {#if msg}<p class="hint xs err" id="{fid}-e" data-setting-error>{msg}</p>{/if}
        </div>
      {/each}
    {:else}
      <label class="field"><span>Configuration (JSON object, read by the plugin as entropy.config)</span><textarea rows="5" bind:value={json} spellcheck="false" aria-invalid={parsed.error ? 'true' : undefined} data-plugin-config></textarea></label>
      {#if fields.length}<p class="hint xs">Advanced. A secret setting shows <code>{SECRET_MASK}</code>: keep that text to keep the stored secret. Set a key to <code>null</code> to remove it.</p>{/if}
      {#if parsed.error}<p class="hint xs err">{parsed.error}</p>{/if}
    {/if}
    {#if conflict}{#key conflict}<EditConflict what="configuration" save="Save configuration" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
    <div class="cluster"><button class="btn small" disabled={blocked}>Save configuration</button>{#if mode === 'form'}<button type="button" class="btn small ghost" disabled={ui.busy} onclick={() => { reset(plugin.config); server = {fields: {}, other: []}; err = ''; }}>Discard changes</button>{/if}</div>
    {#if mode === 'form' && Object.keys(problems).length && !Object.keys(server.fields).length}<p class="hint xs" data-settings-problem>Correct the marked settings to save.</p>{/if}
  </form>
  {#if server.other.length}<div class="note bad" role="alert" data-settings-diagnostics><p>The controller did not save the configuration.</p><ul class="plain">{#each server.other as m (m)}<li class="xs">{m}</li>{/each}</ul></div>
  {:else if Object.keys(server.fields).length}<p class="note bad" role="alert" data-settings-diagnostics>The controller did not save the configuration. Correct the marked settings.</p>{/if}
  {#if err}<p class="note bad" role="alert" data-row-error>{err}</p>{/if}
  {#if saved}<p class="note ok slim" role="status" data-settings-saved>{saved}</p>{/if}
</div>

<style>
  .mode { justify-self: start; }
  .setting { display: grid; gap: var(--s-1); }
  .setting .field { margin: 0; }
  .setting p { margin: 0; }
</style>
